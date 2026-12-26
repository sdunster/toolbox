//! Invoices and credit notes as PDFs: downloading and emailing them. See
//! `finance::service::documents`.

use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, InputObject, Object};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::finance::service::documents;
use crate::graphql::auth::actor;

use super::credit_notes::CreditNote;
use super::invoices::Invoice;

/// `sendInvoice`/`sendCreditNote`'s argument. An empty `to` means the
/// project's client email.
#[derive(InputObject, Clone, Debug, Default)]
pub struct SendDocumentInput {
    #[graphql(default)]
    pub to: Vec<String>,
    #[graphql(default)]
    pub cc: Vec<String>,
    /// An optional covering note, put above the summary in the email.
    pub message: Option<String>,
}

impl From<SendDocumentInput> for documents::SendDocumentInput {
    fn from(i: SendDocumentInput) -> Self {
        Self {
            to: i.to,
            cc: i.cc,
            message: i.message,
        }
    }
}

pub(super) struct DocumentsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    DocumentsMutation<A>
{
    /// **Sends email.** Mail a finalized invoice to the client with its PDF
    /// attached: to `input.to` (default: the project's client email) and
    /// `input.cc`, at most 10 in total, with an optional covering
    /// `message`. Sent from the system sender under the business name, with
    /// `Reply-To` the business email — see `finance::send`. Sending is
    /// this mutation's whole point, so a send failure fails it (nothing is
    /// recorded); on success `sentAt`/`sentTo` are updated. Can be sent
    /// again (a reminder). `CONFLICT` on a draft.
    async fn send_invoice(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        #[graphql(default)] input: SendDocumentInput,
    ) -> Result<Invoice<A>> {
        let invoice = documents::send_invoice(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Download an invoice's PDF: a presigned URL with
    /// `Content-Disposition: attachment; filename="Invoice-{displayNumber}.pdf"`
    /// (`storage::Handler::presign_get_download`, filename sanitised there).
    ///
    /// A draft gets `Invoice-DRAFT.pdf` instead: its live content (what the
    /// preview shows), rendered with "DRAFT" stamped across every page
    /// (`finance::pdf::render_draft_invoice_pdf`) so a copy forwarded to a
    /// client can't pass for an issued invoice. It's rendered afresh on
    /// every call — a draft keeps changing — and stored under
    /// `invoice-drafts/`, which the bucket expires after a day; nothing is
    /// written to the invoice row.
    ///
    /// This is a mutation, not a query, because the *first* call for a
    /// given invoice writes: it renders the frozen `snapshot` (the only input
    /// `finance::pdf::render_invoice_pdf` reads), stores it, and caches the
    /// key on the row (`db::Handler::set_invoice_pdf_key`). Every later call
    /// presigns the cached key. Rendering is deterministic from the snapshot,
    /// so two callers racing the first render each store a correct PDF of
    /// the same invoice — see `finance::pdf`'s doc comment.
    async fn download_invoice_pdf(&self, ctx: &Context<'_>, invoice_id: ID) -> Result<String> {
        documents::download_invoice_pdf(&*self.app, actor(ctx), invoice_id.as_str()).await
    }

    /// Download a credit note's PDF — `downloadInvoicePdf`'s twin: rendered
    /// from the frozen snapshot on first call, cached after.
    async fn download_credit_note_pdf(
        &self,
        ctx: &Context<'_>,
        credit_note_id: ID,
    ) -> Result<String> {
        documents::download_credit_note_pdf(&*self.app, actor(ctx), credit_note_id.as_str()).await
    }

    /// **Sends email.** `sendInvoice` for a credit note: mails it with its
    /// PDF to `input.to` (default: the project's client email) and `cc`.
    async fn send_credit_note(
        &self,
        ctx: &Context<'_>,
        credit_note_id: ID,
        #[graphql(default)] input: SendDocumentInput,
    ) -> Result<CreditNote<A>> {
        let note = documents::send_credit_note(
            &*self.app,
            actor(ctx).writer()?,
            credit_note_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(CreditNote::new(note))
    }
}
