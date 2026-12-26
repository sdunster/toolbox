//! Billable items. See `finance::service::items`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::connection::{Connection, EmptyFields};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, Enum, ID, InputObject, Object};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::finance::money;
use crate::finance::service::items;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::DatabaseLoader;
use crate::graphql::pagination::connection;
use crate::page::PageRequest;

use super::expenses::Expense;
use super::invoices::Invoice;
use super::loaders::{InvoiceId, ProjectId};
use super::projects::Project;

/// Where a billable item stands relative to finance. Every item is
/// `UNBILLED` until invoices exist (the next PR of the finance stack); from
/// then on, an item on a draft invoice is `DRAFT` and one on a finalized
/// invoice is `INVOICED`. Defined in full now so the web client's handling
/// doesn't have to change shape when the other two start appearing.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum BillableItemStatusType {
    Unbilled,
    Draft,
    Invoiced,
}

/// `billableItems`' filter. `BILLED` means "on any invoice, draft or
/// finalized" — `attribute_exists(invoice_id)`.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum BillableItemFilterType {
    All,
    Unbilled,
    Billed,
}

impl From<BillableItemFilterType> for db::BillableItemFilter {
    fn from(f: BillableItemFilterType) -> Self {
        match f {
            BillableItemFilterType::All => Self::All,
            BillableItemFilterType::Unbilled => Self::Unbilled,
            BillableItemFilterType::Billed => Self::Billed,
        }
    }
}

/// `createBillableItem`/`updateBillableItem`'s argument — the same full set
/// of editable fields for both (update is a full replace).
///
/// - `date`: `YYYY-MM-DD`, a real calendar day.
/// - `description`: trimmed, non-empty, ≤ 2000 chars, multi-line allowed.
/// - `quantity`: a decimal **string** with at most 2 dp, `0 < q ≤ 1,000,000`
///   (`"2"`, `"1.5"`, `"0.25"`) — a string so no client float ever gets
///   near it; the server is the one parser (`finance::money::parse_quantity`).
/// - `unitPriceCents`: integer cents, GST-exclusive, `0 ≤ p ≤ 1,000,000,000`.
///   Optional: omitted, a new item takes its project's
///   `defaultUnitPriceCents` (an error if the project has none), and an
///   update keeps the item's current price.
/// - `gstFree`: no GST on this line even when the instance is
///   GST-registered (e.g. a re-billed GST-free cost). Defaults to `false`.
/// - `unit`: what the quantity counts (`hrs`, `ea`), ≤ 20 chars, printed
///   after it. Blank means none.
/// - `kind`: `CHARGE` (the default) or `DISCOUNT` — a fixed amount taken
///   off the invoice: `quantity` must be `"1"`, `unitPriceCents` (required,
///   above zero) is the amount off, and `unit` is refused. It reduces the
///   GST-bearing subtotal unless `gstFree`.
#[derive(InputObject, Clone, Debug)]
pub struct BillableItemInput {
    pub date: String,
    pub description: String,
    pub quantity: String,
    pub unit_price_cents: Option<i64>,
    #[graphql(default)]
    pub gst_free: bool,
    pub unit: Option<String>,
    #[graphql(default)]
    pub kind: BillableItemKindType,
}

impl From<BillableItemInput> for items::BillableItemInput {
    fn from(i: BillableItemInput) -> Self {
        Self {
            date: i.date,
            description: i.description,
            quantity: i.quantity,
            unit_price_cents: i.unit_price_cents,
            gst_free: i.gst_free,
            unit: i.unit,
            discount: i.kind == BillableItemKindType::Discount,
        }
    }
}

/// `BillableItem.kind`: an ordinary charge, or a fixed-amount discount.
#[derive(Enum, Copy, Clone, Debug, Default, Eq, PartialEq)]
#[graphql(name = "BillableItemKind")]
pub enum BillableItemKindType {
    #[default]
    Charge,
    Discount,
}

/// A `billable_item` row, exposed over GraphQL to its finance instance's
/// members. See `db::BillableItem`.
#[derive(Debug, PartialEq)]
pub struct BillableItem<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::BillableItem,
    /// Set when this item was resolved *through* an invoice that's already
    /// been loaded (currently only [`Invoice::items`] and mutations that
    /// already hold the invoice they just wrote) — `status`/`invoice` use it
    /// directly, once it's confirmed to actually be this item's invoice,
    /// instead of visiting `Loader<InvoiceId>`. That loader batches an
    /// eventually consistent `get_invoices`, so right after a same-request
    /// write it can serve a replica that hasn't caught up yet; the parent
    /// invoice here is whatever this resolution just wrote or strongly-read,
    /// so it's never stale.
    parent_invoice: Option<db::Invoice>,
}

impl<A: App + HasDb + Send + Sync> BillableItem<A> {
    pub fn new(rec: db::BillableItem) -> Self {
        Self {
            _marker: PhantomData,
            rec,
            parent_invoice: None,
        }
    }

    /// Same as [`Self::new`], but with `parent` — an invoice already known
    /// (not necessarily loaded via the dataloader) — on hand for
    /// `status`/`invoice` to use directly. Only actually used when
    /// `rec.invoice_id` matches `parent.id`; otherwise those fields fall
    /// back to the loader exactly as [`Self::new`] would.
    pub fn with_parent_invoice(rec: db::BillableItem, parent: db::Invoice) -> Self {
        Self {
            _marker: PhantomData,
            rec,
            parent_invoice: Some(parent),
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for BillableItem<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
            parent_invoice: self.parent_invoice.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> BillableItem<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    /// Dataloaded — a page of items resolves this once per node.
    async fn project(&self, ctx: &Context<'_>) -> Result<Project<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(ProjectId(ID(self.rec.project_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
            .map(Project::new)
            .ok_or_else(|| anyhow!("Project with ID {} missing", self.rec.project_id))
    }
    /// `YYYY-MM-DD`.
    async fn date(&self) -> &str {
        &self.rec.date
    }
    /// Multi-line; lines starting `* ` or `- ` render as bullets on the
    /// invoice.
    async fn description(&self) -> &str {
        &self.rec.description
    }
    /// The quantity as its shortest decimal string (`"2"`, `"1.5"`,
    /// `"0.25"`) — the same form `BillableItemInput.quantity` accepts, so an
    /// edit form can round-trip it unchanged.
    async fn quantity(&self) -> String {
        money::format_quantity(self.rec.quantity_hundredths)
    }
    /// GST-exclusive, in cents. For a discount, the (positive) amount it
    /// takes off — the same value `BillableItemInput.unitPriceCents` took.
    async fn unit_price_cents(&self) -> i64 {
        self.rec.unit_price_cents
    }
    /// What the quantity counts (`hrs`); `null` when unset.
    async fn unit(&self) -> Option<&str> {
        self.rec.unit.as_deref()
    }
    async fn kind(&self) -> BillableItemKindType {
        if self.rec.discount {
            BillableItemKindType::Discount
        } else {
            BillableItemKindType::Charge
        }
    }
    /// round-half-up(quantity × unit price), in cents, negative for a
    /// discount — computed here, never stored, so it can't drift from the
    /// two values it's derived from. Can exceed 2^31 at the validation
    /// bounds (up to 10^15); it is serialized as a JSON number, which a JS
    /// client holds exactly (it's under 2^53).
    async fn amount_cents(&self) -> i64 {
        self.rec.amount_cents()
    }
    /// No GST is charged on this line.
    async fn gst_free(&self) -> bool {
        self.rec.gst_free
    }
    /// The expense this item re-bills, when `rebillExpense` made it.
    async fn source_expense(&self, ctx: &Context<'_>) -> Result<Option<Expense<A>>> {
        let Some(expense_id) = &self.rec.source_expense_id else {
            return Ok(None);
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_expenses(&[expense_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .map(Expense::new))
    }
    /// `UNBILLED` when not on an invoice; otherwise `DRAFT`/`INVOICED`
    /// according to that invoice's own status, dataloaded — a page of items
    /// resolves this once per node, same as [`Self::project`]. Falls back to
    /// `INVOICED` if the invoice row is somehow missing (data-integrity
    /// problem, not a normal outcome) — the conservative reading, since an
    /// `invoice_id` being set at all means this item is *not* plainly
    /// unbilled.
    async fn status(&self, ctx: &Context<'_>) -> Result<BillableItemStatusType> {
        let Some(invoice_id) = &self.rec.invoice_id else {
            return Ok(BillableItemStatusType::Unbilled);
        };
        if let Some(parent) = &self.parent_invoice
            && &parent.id == invoice_id
        {
            return Ok(match parent.status {
                db::InvoiceStatus::Draft => BillableItemStatusType::Draft,
                db::InvoiceStatus::Finalized => BillableItemStatusType::Invoiced,
            });
        }
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let invoice = loader
            .load_one(InvoiceId(ID(invoice_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load invoice via DataLoader: {}", e))?;
        Ok(match invoice.map(|i| i.status) {
            Some(db::InvoiceStatus::Draft) => BillableItemStatusType::Draft,
            Some(db::InvoiceStatus::Finalized) | None => BillableItemStatusType::Invoiced,
        })
    }
    /// The invoice this item is on, or `null` if unbilled. Dataloaded, same
    /// batching as [`Self::status`] — except when a known parent invoice
    /// already names it, per `parent_invoice`'s doc comment.
    async fn invoice(&self, ctx: &Context<'_>) -> Result<Option<Invoice<A>>> {
        let Some(invoice_id) = &self.rec.invoice_id else {
            return Ok(None);
        };
        if let Some(parent) = &self.parent_invoice
            && &parent.id == invoice_id
        {
            return Ok(Some(Invoice::new(parent.clone())));
        }
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let invoice = loader
            .load_one(InvoiceId(ID(invoice_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load invoice via DataLoader: {}", e))?;
        Ok(invoice.map(Invoice::new))
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

pub(super) struct ItemsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> ItemsQuery<A> {
    /// Billable items in a finance instance — every project's, or one
    /// project's when `projectId` is given — as a Relay connection, newest
    /// `date` first (see `db::Handler::list_billable_items`). Forward-only
    /// (`first`/`after`). Member of `instanceId`; a support instance is
    /// rejected with a plain validation error (like `projects`), and a
    /// `projectId` that doesn't exist or belongs to another instance is
    /// `NOT_FOUND` either way. Superusers get nothing — they don't pass
    /// `Member`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn billable_items(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        project_id: Option<ID>,
        #[graphql(default_with = "BillableItemFilterType::All")] filter: BillableItemFilterType,
        first: Option<i32>,
        after: Option<String>,
    ) -> Result<Connection<String, BillableItem<A>, EmptyFields, EmptyFields>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let page = items::list(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            items::ListBillableItemsInput {
                project_id: project_id.map(|id| id.0),
                filter: filter.into(),
                page: PageRequest { first, after },
            },
        )
        .await?;
        Ok(connection(page, BillableItem::new))
    }
}

pub(super) struct ItemsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> ItemsMutation<A> {
    /// Record a billable item against a project. Any member of the project's
    /// (finance) instance — authorised through the project, like
    /// `updateProject`: `NOT_FOUND` for a missing project and a non-member
    /// alike, and a superuser without a membership is a non-member. An
    /// archived project takes no new items (un-archive it first). See
    /// `BillableItemInput` for the validation rules.
    async fn create_billable_item(
        &self,
        ctx: &Context<'_>,
        project_id: ID,
        input: BillableItemInput,
    ) -> Result<BillableItem<A>> {
        let row = items::create(
            &*self.app,
            actor(ctx).writer()?,
            project_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(BillableItem::new(row))
    }

    /// Full-replace a billable item's date/description/quantity/unit price.
    /// Id-only, authorised like `updateProject` (`NOT_FOUND` for missing or
    /// not yours). An unbilled item is a plain conditional update, unchanged
    /// from before invoices existed. An item on a *draft* invoice stays
    /// editable — the write also bumps that invoice's `version` in the same
    /// transaction (`db::Handler::update_billable_item`), conditioned on it
    /// still being a draft. An item on a *finalized* invoice is refused —
    /// checked up front here for a clear message, and again atomically in
    /// the write's condition, so a concurrent finalize is never silently
    /// edited around.
    async fn update_billable_item(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: BillableItemInput,
    ) -> Result<BillableItem<A>> {
        let (item, invoice) =
            items::update(&*self.app, actor(ctx).writer()?, id.as_str(), input.into()).await?;
        Ok(match invoice {
            // Its known parent invoice — see `BillableItem`'s
            // `parent_invoice` doc comment.
            Some(invoice) => BillableItem::with_parent_invoice(item, invoice),
            None => BillableItem::new(item),
        })
    }

    /// Delete a billable item, returning its id (for the client's store).
    /// Unbilled only, regardless of the item's invoice's own status — see
    /// CLAUDE.md's "Finance" house rule. Deleting an item `rebillExpense`
    /// made frees its expense to be re-billed again (same transaction).
    async fn delete_billable_item(&self, ctx: &Context<'_>, id: ID) -> Result<ID> {
        let id = items::delete(&*self.app, actor(ctx).writer()?, id.as_str()).await?;
        Ok(ID(id))
    }
}
