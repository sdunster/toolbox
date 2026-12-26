//! Credit notes. See `finance::service::credit_notes`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::connection::{Connection, EmptyFields};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, ID, InputObject, Object};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db::prelude::*;
use crate::finance::service::credit_notes;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::DatabaseLoader;
use crate::graphql::pagination::connection;
use crate::page::PageRequest;
use crate::{db, finance};

use super::invoices::{Invoice, InvoiceBillToInfo, InvoiceLineInfo, InvoiceSellerInfo};
use super::loaders::ProjectId;
use super::projects::Project;
use super::settings::{Brand, load_brand};

/// One line of a credit note: a GST-exclusive amount being credited.
#[derive(InputObject, Clone, Debug)]
pub struct CreditNoteLineInput {
    pub description: String,
    /// GST-exclusive cents, > 0.
    pub amount_cents: i64,
    #[graphql(default)]
    pub gst_free: bool,
}

/// `issueCreditNote`'s argument. Omit `lines` to credit the whole invoice
/// (only allowed when nothing has been credited against it yet).
#[derive(InputObject, Clone, Debug)]
pub struct CreditNoteInput {
    /// `YYYY-MM-DD`; on or after the invoice's issue date.
    pub issue_date: String,
    /// Why — printed on the credit note. Required.
    pub reason: String,
    pub lines: Option<Vec<CreditNoteLineInput>>,
    /// Owner only: take exactly this number instead of the next in
    /// sequence — any number no credit note in the instance has, as
    /// `finalizeInvoice(number:)` does for an invoice. For importing.
    pub number: Option<i32>,
}

impl From<CreditNoteInput> for credit_notes::CreditNoteInput {
    fn from(i: CreditNoteInput) -> Self {
        Self {
            issue_date: i.issue_date,
            reason: i.reason,
            lines: i.lines.map(|lines| {
                lines
                    .into_iter()
                    .map(|l| credit_notes::CreditNoteLineInput {
                        description: l.description,
                        amount_cents: l.amount_cents,
                        gst_free: l.gst_free,
                    })
                    .collect()
            }),
            number: i.number,
        }
    }
}

/// A `credit_note` row, exposed to its finance instance's members. Every
/// printable field reads the frozen snapshot.
#[derive(Debug, PartialEq)]
pub struct CreditNote<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::CreditNote,
}

impl<A: App + HasDb + Send + Sync> CreditNote<A> {
    pub fn new(rec: db::CreditNote) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }

    fn snapshot(&self) -> Result<finance::snapshot::InvoiceSnapshot> {
        credit_notes::snapshot(&self.rec)
    }
}

impl<A: App + HasDb + Send + Sync> Clone for CreditNote<A> {
    fn clone(&self) -> Self {
        Self::new(self.rec.clone())
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> CreditNote<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn number(&self) -> i32 {
        self.rec.number as i32
    }
    /// The number as printed (`CN-001`), in the instance's number format
    /// when it was issued.
    async fn display_number(&self) -> &str {
        &self.rec.display_number
    }
    /// `YYYY-MM-DD`.
    async fn issue_date(&self) -> &str {
        &self.rec.issue_date
    }
    async fn reason(&self) -> &str {
        &self.rec.reason
    }
    /// The invoice this credit note adjusts. A strongly consistent read,
    /// not the dataloader: `issueCreditNote` returns this field in the same
    /// response that just changed the invoice's balance.
    async fn invoice(&self, ctx: &Context<'_>) -> Result<Invoice<A>> {
        let app = ctx.data_unchecked::<std::sync::Arc<A>>();
        app.db()
            .get_invoice_consistent(&self.rec.invoice_id)
            .await?
            .map(Invoice::new)
            .ok_or_else(|| anyhow!("Invoice with ID {} missing", self.rec.invoice_id))
    }
    async fn project(&self, ctx: &Context<'_>) -> Result<Project<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(ProjectId(ID(self.rec.project_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
            .map(Project::new)
            .ok_or_else(|| anyhow!("Project with ID {} missing", self.rec.project_id))
    }
    /// The brand it was issued under — its invoice's.
    async fn brand(&self, ctx: &Context<'_>) -> Result<Brand> {
        load_brand::<A>(ctx, &self.rec.instance_id, self.rec.brand_id.as_deref()).await
    }
    /// "Adjustment Note" or "Credit Note".
    async fn title(&self) -> Result<String> {
        Ok(self.snapshot()?.title)
    }
    async fn bill_to(&self) -> Result<InvoiceBillToInfo> {
        Ok(self.snapshot()?.bill_to.into())
    }
    async fn seller(&self) -> Result<InvoiceSellerInfo> {
        Ok(self.snapshot()?.seller.into())
    }
    async fn lines(&self) -> Result<Vec<InvoiceLineInfo>> {
        Ok(self
            .snapshot()?
            .lines
            .into_iter()
            .map(InvoiceLineInfo::from)
            .collect())
    }
    async fn subtotal_cents(&self) -> i64 {
        self.rec.subtotal_cents
    }
    async fn gst_cents(&self) -> i64 {
        self.rec.gst_cents
    }
    /// GST-inclusive — what this takes off the invoice's balance.
    async fn total_cents(&self) -> i64 {
        self.rec.total_cents
    }
    async fn currency(&self) -> Result<String> {
        Ok(self.snapshot()?.currency)
    }
    async fn gst_registered(&self) -> Result<bool> {
        Ok(self.snapshot()?.gst_registered)
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    /// When `sendCreditNote` last mailed it; `null` if never.
    async fn sent_at(&self) -> Option<i64> {
        self.rec.sent_at.map(|t| t as i64)
    }
    async fn sent_to(&self) -> &[String] {
        &self.rec.sent_to
    }
}

pub(super) struct CreditNotesQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> CreditNotesQuery<A> {
    /// Credit notes in a finance instance — all of them, or one
    /// invoice's when `invoiceId` is given — as a Relay connection, newest
    /// first. Same posture as [`Self::invoices`].
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn credit_notes(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        invoice_id: Option<ID>,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
        first: Option<i32>,
        after: Option<String>,
    ) -> Result<Connection<String, CreditNote<A>, EmptyFields, EmptyFields>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let page = credit_notes::list(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            credit_notes::ListCreditNotesInput {
                invoice_id: invoice_id.map(|id| id.0),
                brand_id: brand_id.map(|id| id.0),
                page: PageRequest { first, after },
            },
        )
        .await?;
        Ok(connection(page, CreditNote::new))
    }

    /// One credit note by id — `null` for missing, not-yours and a support
    /// instance alike, like [`Self::invoice`].
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn credit_note(&self, ctx: &Context<'_>, id: ID) -> Result<Option<CreditNote<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let note = credit_notes::get(&**app, actor(ctx), id.as_str()).await?;
        Ok(note.map(CreditNote::new))
    }
}

pub(super) struct CreditNotesMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    CreditNotesMutation<A>
{
    /// **Irreversible.** Issue a credit note (an adjustment note, when the
    /// invoice was a tax invoice) against a finalized invoice: numbered from
    /// its own `CN-` sequence, frozen at once, and never editable or
    /// deletable — the correction for a finalized invoice, which itself can
    /// never change. `input.lines` are GST-exclusive amounts to credit;
    /// omit them to credit the whole invoice (only while nothing has been
    /// credited against it). The credit note's total (with GST, at the
    /// invoice's own GST registration) can't exceed what's left
    /// uncredited. The invoice's balance drops by that total, and if that
    /// settles it, it becomes PAID as of the credit note's date. Any member;
    /// sends no email (see `sendCreditNote`). `CONFLICT` on a draft or a
    /// concurrent change.
    async fn issue_credit_note(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        input: CreditNoteInput,
    ) -> Result<CreditNote<A>> {
        let note = credit_notes::issue(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(CreditNote::new(note))
    }
}
