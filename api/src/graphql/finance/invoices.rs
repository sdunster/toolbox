//! Invoices, from draft to finalized. See `finance::service::invoices`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::connection::{Connection, EmptyFields};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, Enum, ID, Object, SimpleObject};
use tokio::sync::OnceCell;

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::finance::report;
use crate::finance::service::{credit_notes, invoices, items};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::DatabaseLoader;
use crate::graphql::pagination::connection;
use crate::page::PageRequest;
use crate::{db, finance};

use super::credit_notes::CreditNote;
use super::items::{BillableItem, BillableItemInput};
use super::loaders::ProjectId;
use super::payments::InvoicePaymentInfo;
use super::projects::Project;
use super::settings::{Brand, load_brand};

/// `invoice.status`, over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum InvoiceStatusType {
    Draft,
    Finalized,
}

impl From<db::InvoiceStatus> for InvoiceStatusType {
    fn from(s: db::InvoiceStatus) -> Self {
        match s {
            db::InvoiceStatus::Draft => Self::Draft,
            db::InvoiceStatus::Finalized => Self::Finalized,
        }
    }
}

/// `invoices`' filter. `UNPAID`/`PAID` both imply finalized — a draft has no
/// paid status.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum InvoiceFilterType {
    All,
    Draft,
    Unpaid,
    Paid,
    /// Unpaid and past its due date (by today's UTC date).
    Overdue,
}

impl From<InvoiceFilterType> for invoices::InvoiceFilter {
    fn from(f: InvoiceFilterType) -> Self {
        match f {
            InvoiceFilterType::All => Self::All,
            InvoiceFilterType::Draft => Self::Draft,
            InvoiceFilterType::Unpaid => Self::Unpaid,
            InvoiceFilterType::Paid => Self::Paid,
            InvoiceFilterType::Overdue => Self::Overdue,
        }
    }
}

/// The printed "Invoice to" block — from the project's client, per
/// `finance::snapshot::InvoiceSnapshotBillTo`.
#[derive(SimpleObject, Clone, Debug)]
pub struct InvoiceBillToInfo {
    pub name: String,
    pub abn: Option<String>,
    pub address: Option<String>,
}

impl From<finance::snapshot::InvoiceSnapshotBillTo> for InvoiceBillToInfo {
    fn from(b: finance::snapshot::InvoiceSnapshotBillTo) -> Self {
        Self {
            name: b.name,
            abn: b.abn,
            address: b.address,
        }
    }
}

/// The printed seller block — from the instance's business settings, per
/// `finance::snapshot::InvoiceSnapshotSeller`.
#[derive(SimpleObject, Clone, Debug)]
pub struct InvoiceSellerInfo {
    pub name: Option<String>,
    /// The legal name, when the invoice went out under a brand with a
    /// different name — printed "{legalName} trading as {name}".
    pub legal_name: Option<String>,
    pub abn: Option<String>,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
}

impl From<finance::snapshot::InvoiceSnapshotSeller> for InvoiceSellerInfo {
    fn from(s: finance::snapshot::InvoiceSnapshotSeller) -> Self {
        Self {
            name: s.name,
            legal_name: s.legal_name,
            abn: s.abn,
            address: s.address,
            phone: s.phone,
            email: s.email,
        }
    }
}

/// One printed line — per `finance::snapshot::InvoiceSnapshotLine`.
#[derive(SimpleObject, Clone, Debug)]
pub struct InvoiceLineInfo {
    pub date: String,
    pub description: String,
    pub quantity: String,
    /// Negative on a discount line.
    pub unit_price_cents: i64,
    /// Negative on a discount line.
    pub amount_cents: i64,
    /// What the quantity counts (`hrs`), printed after it.
    pub unit: Option<String>,
    /// A fixed-amount discount: printed with its amount only.
    pub discount: bool,
    /// No GST on this line.
    pub gst_free: bool,
}

impl From<finance::snapshot::InvoiceSnapshotLine> for InvoiceLineInfo {
    fn from(l: finance::snapshot::InvoiceSnapshotLine) -> Self {
        Self {
            date: l.date,
            description: l.description,
            quantity: l.quantity,
            unit_price_cents: l.unit_price_cents,
            amount_cents: l.amount_cents,
            unit: l.unit,
            discount: l.discount,
            gst_free: l.gst_free,
        }
    }
}

/// An `invoice` row, exposed over GraphQL to its finance instance's
/// members. Every printable field (`title`, `billTo`, `seller`, `lines`,
/// the totals, `currency`, `gstRegistered`, `paymentDetails`) reads from the
/// frozen `snapshot` when [`db::Invoice::status`] is `Finalized`, or builds
/// one live (`finance::snapshot::build_snapshot`, `number: None`) when
/// it's a `Draft` — see [`Self::effective`].
#[derive(Debug, PartialEq)]
pub struct Invoice<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Invoice,
    /// What it prints, once a field has asked — see [`Self::effective`].
    printed: OnceCell<finance::snapshot::InvoiceSnapshot>,
}

impl<A: App + HasDb + Send + Sync> Invoice<A> {
    pub fn new(rec: db::Invoice) -> Self {
        Self {
            _marker: PhantomData,
            rec,
            printed: OnceCell::new(),
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Invoice<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
            printed: self.printed.clone(),
        }
    }
}

impl<A: App + HasDb + Send + Sync + 'static> Invoice<A> {
    /// This invoice's printable content: the frozen snapshot for a
    /// finalized invoice (a JSON parse, no I/O), or a live
    /// `finance::snapshot::build_snapshot` for a draft (fetches the
    /// project, instance, client and current items). Built once for the
    /// object and shared by the content-bearing fields below, which resolve
    /// together: a draft's preview asks for a dozen of them.
    async fn effective(&self, ctx: &Context<'_>) -> Result<&finance::snapshot::InvoiceSnapshot> {
        let app = ctx.data_unchecked::<Arc<A>>();
        self.printed
            .get_or_try_init(|| invoices::snapshot(&**app, &self.rec))
            .await
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Invoice<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn status(&self) -> InvoiceStatusType {
        self.rec.status.into()
    }
    async fn number(&self) -> Option<i32> {
        self.rec.number.map(|n| n as i32)
    }
    /// The number as printed, in the instance's number format when it was
    /// finalized (`"INV-0042"`); `null` for a draft.
    async fn display_number(&self) -> Option<&str> {
        self.rec.display_number.as_deref()
    }
    /// `YYYY-MM-DD`; `null` for a draft.
    async fn issue_date(&self) -> Option<&str> {
        self.rec.issue_date.as_deref()
    }
    /// `YYYY-MM-DD`: when the invoice was settled — paid in full, or
    /// paid and credited down to nothing. `null` while anything is owed.
    /// Never printed on the invoice.
    async fn paid_date(&self) -> Option<&str> {
        self.rec.settled_date.as_deref()
    }
    /// `YYYY-MM-DD`; `null` for a draft. Frozen at finalization.
    async fn due_date(&self) -> Option<&str> {
        self.rec.due_date.as_deref()
    }
    /// The brand it goes out under: its project's current brand while a
    /// draft, fixed at finalization.
    async fn brand(&self, ctx: &Context<'_>) -> Result<Brand> {
        let brand_id = match self.rec.status {
            db::InvoiceStatus::Finalized => self.rec.brand_id.clone(),
            db::InvoiceStatus::Draft => {
                let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
                loader
                    .load_one(ProjectId(ID(self.rec.project_id.clone())))
                    .await
                    .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
                    .and_then(|p| p.brand_id)
            }
        };
        load_brand::<A>(ctx, &self.rec.instance_id, brand_id.as_deref()).await
    }
    /// Unpaid and past its due date, by today's UTC date.
    async fn overdue(&self) -> bool {
        self.rec.is_overdue(&finance::today_utc())
    }
    /// Whole days past due (by today's UTC date) while unpaid; `null` when
    /// it isn't overdue.
    async fn days_overdue(&self) -> Option<i32> {
        let today = finance::today_utc();
        if !self.rec.is_overdue(&today) {
            return None;
        }
        let due = self.rec.due_date.as_deref()?;
        Some(report::days_between(due, &today) as i32)
    }
    /// Payments recorded against it, oldest first.
    async fn payments(&self) -> Vec<InvoicePaymentInfo> {
        let mut payments: Vec<InvoicePaymentInfo> = self
            .rec
            .payments
            .iter()
            .map(InvoicePaymentInfo::from)
            .collect();
        payments.sort_by(|a, b| a.date.cmp(&b.date));
        payments
    }
    async fn paid_cents(&self) -> i64 {
        self.rec.paid_cents()
    }
    /// Sum of its credit notes, GST-inclusive.
    async fn credited_cents(&self) -> i64 {
        self.rec.credited_cents
    }
    /// Total − credited − paid. Negative when overpaid. `0` for a draft.
    async fn balance_cents(&self) -> i64 {
        self.rec.balance_cents()
    }
    /// Credit notes issued against it, newest (highest number) first.
    async fn credit_notes(&self, ctx: &Context<'_>) -> Result<Vec<CreditNote<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let notes = credit_notes::of_invoice(&**app, &self.rec).await?;
        Ok(notes.into_iter().map(CreditNote::new).collect())
    }
    /// When `sendInvoice` last mailed it (Unix seconds); `null` if never.
    async fn sent_at(&self) -> Option<i64> {
        self.rec.sent_at.map(|t| t as i64)
    }
    /// Who it was last mailed to.
    async fn sent_to(&self) -> &[String] {
        &self.rec.sent_to
    }
    /// Dataloaded — see `TicketMessage::author`'s doc comment.
    async fn project(&self, ctx: &Context<'_>) -> Result<Project<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(ProjectId(ID(self.rec.project_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
            .map(Project::new)
            .ok_or_else(|| anyhow!("Project with ID {} missing", self.rec.project_id))
    }
    /// This invoice's current items — live rows fetched by `item_ids`, for
    /// both a draft and a finalized invoice (never from the snapshot, which
    /// carries frozen `InvoiceLine`s, not `BillableItem`s). A strongly
    /// consistent `BatchGetItem` (`get_billable_items_consistent`), not the
    /// (eventually consistent) `get_billable_items` — a mutation that just
    /// attached these items (`createInvoice`/`addInvoiceItems`) returns this
    /// field in the same response, and each item is handed this invoice as
    /// its known parent, so `status`/`invoice` resolve from it directly
    /// rather than the (also eventually consistent) dataloader path.
    async fn items(&self, ctx: &Context<'_>) -> Result<Vec<BillableItem<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let items = invoices::items(&**app, &self.rec).await?;
        Ok(items
            .into_iter()
            .map(|item| BillableItem::with_parent_invoice(item, self.rec.clone()))
            .collect())
    }
    /// "Tax Invoice" or "Invoice" — see [`Self::effective`].
    async fn title(&self, ctx: &Context<'_>) -> Result<String> {
        Ok(self.effective(ctx).await?.title.clone())
    }
    async fn bill_to(&self, ctx: &Context<'_>) -> Result<InvoiceBillToInfo> {
        Ok(self.effective(ctx).await?.bill_to.clone().into())
    }
    /// The reference printed: the invoice's own, else its project's.
    async fn reference(&self, ctx: &Context<'_>) -> Result<Option<String>> {
        Ok(self.effective(ctx).await?.reference.clone())
    }
    /// The invoice's own reference (a PO number) as set on the draft —
    /// `null` when it prints its project's. Editable only on a draft
    /// (`updateInvoiceDetails`).
    async fn own_reference(&self) -> Option<&str> {
        self.rec.reference.as_deref()
    }
    /// Free text printed above the payment details. Editable only on a
    /// draft.
    async fn notes(&self) -> Option<&str> {
        self.rec.notes.as_deref()
    }
    /// Why this draft can't be finalized as it stands — its discounts
    /// outweigh its charges — or `null`. Always `null` once finalized.
    async fn totals_problem(&self, ctx: &Context<'_>) -> Result<Option<String>> {
        if self.rec.status == db::InvoiceStatus::Finalized {
            return Ok(None);
        }
        Ok(finance::snapshot::check_discounts(self.effective(ctx).await?).err())
    }
    async fn seller(&self, ctx: &Context<'_>) -> Result<InvoiceSellerInfo> {
        Ok(self.effective(ctx).await?.seller.clone().into())
    }
    async fn lines(&self, ctx: &Context<'_>) -> Result<Vec<InvoiceLineInfo>> {
        Ok(self
            .effective(ctx)
            .await?
            .lines
            .iter()
            .cloned()
            .map(InvoiceLineInfo::from)
            .collect())
    }
    async fn subtotal_cents(&self, ctx: &Context<'_>) -> Result<i64> {
        Ok(self.effective(ctx).await?.subtotal_cents)
    }
    async fn gst_cents(&self, ctx: &Context<'_>) -> Result<i64> {
        Ok(self.effective(ctx).await?.gst_cents)
    }
    async fn total_cents(&self, ctx: &Context<'_>) -> Result<i64> {
        Ok(self.effective(ctx).await?.total_cents)
    }
    async fn currency(&self, ctx: &Context<'_>) -> Result<String> {
        Ok(self.effective(ctx).await?.currency.clone())
    }
    async fn gst_registered(&self, ctx: &Context<'_>) -> Result<bool> {
        Ok(self.effective(ctx).await?.gst_registered)
    }
    async fn payment_details(&self, ctx: &Context<'_>) -> Result<Option<String>> {
        Ok(self.effective(ctx).await?.payment_details.clone())
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn finalized_at(&self) -> Option<i64> {
        self.rec.finalized_at.map(|t| t as i64)
    }
}

pub(super) struct InvoicesQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> InvoicesQuery<A> {
    /// Invoices in a finance instance — every project's, or one
    /// project's when `projectId` is given — as a Relay connection, newest
    /// `createdAt` first (see `db::Handler::list_invoices`). Same posture as
    /// [`Self::billable_items`]: member of `instanceId`, support instance
    /// rejected with a plain validation error, `projectId` from another
    /// instance is `NOT_FOUND`, superusers get nothing.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    #[allow(clippy::too_many_arguments)]
    async fn invoices(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        project_id: Option<ID>,
        #[graphql(default_with = "InvoiceFilterType::All")] filter: InvoiceFilterType,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
        first: Option<i32>,
        after: Option<String>,
    ) -> Result<Connection<String, Invoice<A>, EmptyFields, EmptyFields>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let page = invoices::list(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            invoices::ListInvoicesInput {
                project_id: project_id.map(|id| id.0),
                filter: filter.into(),
                brand_id: brand_id.map(|id| id.0),
                page: PageRequest { first, after },
            },
        )
        .await?;
        Ok(connection(page, Invoice::new))
    }

    /// Fetch a single invoice by id. Reachable only by a member of its
    /// (finance) instance — missing, wrong instance, and belonging to a
    /// support instance are all reported identically — `null` — mirroring
    /// [`Self::project`]'s no-probing posture. A strongly consistent
    /// `GetItem` (`get_invoice_consistent`), not the dataloader path: the web
    /// app navigates straight here right after `createInvoice`/
    /// `finalizeInvoice`, so an eventually consistent read could still show
    /// "not found" for an invoice this same request just created.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn invoice(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Invoice<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let invoice = invoices::get(&**app, actor(ctx), id.as_str()).await?;
        Ok(invoice.map(Invoice::new))
    }
}

pub(super) struct InvoicesMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> InvoicesMutation<A> {
    /// Create a draft invoice for a project, in one transaction
    /// (`db::Handler::create_invoice`), from the project's unbilled items
    /// (`itemIds`), lines entered directly on it (`newItems`), or both.
    /// Authorised through the project like `createBillableItem` —
    /// `NOT_FOUND` for a missing project or a non-member alike; an archived
    /// project is allowed for `itemIds` alone (you may be finance final
    /// work on a job you've since archived) but takes no `newItems`, like
    /// `createBillableItem`. Every id in `itemIds` must belong to this
    /// project and be currently unbilled (`CONFLICT`/`NOT_FOUND`
    /// otherwise), no duplicates. Each of `newItems` is validated exactly as
    /// `createBillableItem` validates its input (an omitted price takes the
    /// project's default rate) and is created already on this draft — it
    /// never sits in the project's unbilled pool. 1–50 items in all
    /// (`MAX_INVOICE_ITEMS`). `reference` (a PO number, printed in place of
    /// the project's) and `notes` are optional — see `updateInvoiceDetails`.
    #[allow(clippy::too_many_arguments)]
    async fn create_invoice(
        &self,
        ctx: &Context<'_>,
        project_id: ID,
        #[graphql(default)] item_ids: Vec<ID>,
        #[graphql(default)] new_items: Vec<BillableItemInput>,
        reference: Option<String>,
        notes: Option<String>,
    ) -> Result<Invoice<A>> {
        let created = invoices::create(
            &*self.app,
            actor(ctx).writer()?,
            project_id.as_str(),
            invoices::CreateInvoiceInput {
                item_ids: item_ids.into_iter().map(|id| id.0).collect(),
                new_items: new_items.into_iter().map(Into::into).collect(),
                reference,
                notes,
            },
        )
        .await?;
        Ok(Invoice::new(created))
    }

    /// Set a draft's own `reference` (a PO number, printed in place of its
    /// project's) and `notes` (printed above the payment details) — a full
    /// replace: blank or omitted clears one. `CONFLICT` once finalized, or
    /// if it changed concurrently; bumps `version`, so a finalize that read
    /// the draft before this fails rather than freezing stale details.
    async fn update_invoice_details(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        reference: Option<String>,
        notes: Option<String>,
    ) -> Result<Invoice<A>> {
        let invoice = invoices::update_details(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            reference.as_deref(),
            notes.as_deref(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Add to a draft invoice — the project's unbilled items (`itemIds`),
    /// lines entered directly on it (`newItems`), or both — in one
    /// transaction (`db::Handler::add_invoice_items`) that also bumps the
    /// invoice's `version`. `NOT_FOUND`/`CONFLICT` and the `newItems` rules
    /// (validated like `createBillableItem`, refused for an archived
    /// project) are `createInvoice`'s; `CONFLICT` if the invoice is already
    /// finalized, or changed concurrently (a stale `version`).
    async fn add_invoice_items(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        #[graphql(default)] item_ids: Vec<ID>,
        #[graphql(default)] new_items: Vec<BillableItemInput>,
    ) -> Result<Invoice<A>> {
        let item_ids: Vec<String> = item_ids.into_iter().map(|id| id.0).collect();
        let new_items: Vec<items::BillableItemInput> =
            new_items.into_iter().map(Into::into).collect();
        let invoice = invoices::add_items(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            &item_ids,
            &new_items,
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Remove items from a draft invoice, in one transaction
    /// (`db::Handler::remove_invoice_items`) that also bumps the invoice's
    /// `version`. Removing every item (an empty draft) is allowed —
    /// finalizing one is not. `CONFLICT` if the invoice is finalized, an id
    /// isn't currently on it, or the invoice changed concurrently.
    async fn remove_invoice_items(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        item_ids: Vec<ID>,
    ) -> Result<Invoice<A>> {
        let item_ids: Vec<String> = item_ids.into_iter().map(|id| id.0).collect();
        let invoice = invoices::remove_items(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            &item_ids,
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Delete a draft invoice, returning its id. Draft only — a `Delete` on
    /// the invoice plus `REMOVE invoice_id` on each of its items, in one
    /// transaction (`db::Handler::delete_invoice`) conditioned on the
    /// `version` this resolver just read.
    async fn delete_invoice(&self, ctx: &Context<'_>, invoice_id: ID) -> Result<ID> {
        let id = invoices::delete(&*self.app, actor(ctx).writer()?, invoice_id.as_str()).await?;
        Ok(ID(id))
    }

    /// Finalize a draft invoice — CLAUDE.md's "finalize algorithm", steps
    /// 1–6: re-read the items this resolver's `require_invoice_member`
    /// fetch named (consistently, so this sees each item's just-attached
    /// `invoice_id`), read the project and instance (requiring
    /// `businessName` to be set), allocate the next number from the
    /// per-instance counter, build the frozen snapshot, and write it all in
    /// one conditional transaction with the number's reservation row
    /// (`db::Handler::finalize_invoice`). Strictly final — no void, no
    /// un-finalize; only `setInvoicePaid` may touch a finalized invoice
    /// afterward. `CONFLICT` if the draft changed concurrently (a stale
    /// `version`, checked both up front — via the consistent items read —
    /// and in the final write's own condition).
    ///
    /// `issueDate` may be any valid date, past or future — backdating is how
    /// an existing invoice is imported as it was issued. `number`, when given,
    /// replaces step 4's counter allocation with exactly that number — for
    /// importing an invoice under its original number. Owner-only, like
    /// `setNextInvoiceNumber`, since it can move the same counter. Any number
    /// no invoice in the instance already has is accepted, lower than the
    /// counter or not; a used one is `CONFLICT`, and the invoice stays a
    /// draft. A number above the counter moves the counter up to it first,
    /// so automatic numbering never runs into it. The guarantee against a
    /// duplicate is the number's reservation row, written in the same
    /// transaction as the finalize (`db::Handler::finalize_invoice`).
    ///
    /// `dueDate` (`YYYY-MM-DD`, on or after `issueDate`) defaults to
    /// `issueDate` + the project's payment terms (else the instance's, else
    /// 14 days); it is frozen onto the row and printed on the invoice.
    async fn finalize_invoice(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        issue_date: String,
        number: Option<i32>,
        due_date: Option<String>,
    ) -> Result<Invoice<A>> {
        let invoice = invoices::finalize(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            invoices::FinalizeInvoiceInput {
                issue_date,
                number,
                due_date,
            },
        )
        .await?;
        Ok(Invoice::new(invoice))
    }
}
