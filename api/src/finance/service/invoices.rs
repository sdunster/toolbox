//! Invoices: drafting one, putting lines on it, finalizing it, reading it.
//!
//! A draft's writes are transactions conditioned on the `version` the
//! operation read, so a concurrent change is a `CONFLICT`, never a lost
//! update. A finalized invoice is frozen in its `snapshot`; what happens to
//! it afterwards is in [`super::payments`], [`super::credit_notes`] and
//! [`super::documents`].

use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow};

use super::items::{
    BillableItemInput, ValidBillableItem, new_billable_item, validate_new_billable_item,
};
use super::projects::{check_project_filter, require_project_member};
use super::{
    DEFAULT_PAGE_SIZE, MAX_FIELD_LEN, MAX_PAGE_SIZE, brand_filter, distinct, explicit_number,
    invoice_changed, normalize_field, one, require_finance_instance, require_instance,
    split_list_cursor, visible,
};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::finance::snapshot::InvoiceSnapshot;
use crate::page::{Page, PageRequest, fetch_limit, pagination_args};

/// Most items one invoice may carry — see CLAUDE.md's "Finance" house
/// rule ("Validation limits"): a `TransactWriteItems` call caps out at 100
/// actions, and one item is always taken by the invoice row itself.
pub(super) const MAX_INVOICE_ITEMS: usize = 50;

/// Longest invoice note, in characters — the same bound as a description.
const MAX_INVOICE_NOTES_LEN: usize = finance::MAX_DESCRIPTION_LEN;

/// A draft to create with [`create`]: from the project's unbilled items
/// (`item_ids`), lines entered directly on it (`new_items`), or both.
#[derive(Clone, Debug)]
pub struct CreateInvoiceInput {
    pub item_ids: Vec<String>,
    pub new_items: Vec<BillableItemInput>,
    /// A PO number, printed in place of the project's reference.
    pub reference: Option<String>,
    /// Printed above the payment details.
    pub notes: Option<String>,
}

/// How to finalize a draft with [`finalize`].
#[derive(Clone, Debug)]
pub struct FinalizeInvoiceInput {
    /// `YYYY-MM-DD`; any date.
    pub issue_date: String,
    /// Owner only: exactly this number instead of the next in sequence, for
    /// importing.
    pub number: Option<i32>,
    /// `YYYY-MM-DD`; the client's payment terms after `issue_date` when
    /// omitted.
    pub due_date: Option<String>,
}

/// Which invoices [`list`] returns. `Unpaid`/`Paid` both imply finalized — a
/// draft has no paid status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InvoiceFilter {
    #[default]
    All,
    Draft,
    Unpaid,
    Paid,
    /// Unpaid and past its due date (by today's UTC date).
    Overdue,
}

impl InvoiceFilter {
    fn to_db(self, today: &str) -> db::InvoiceListFilter {
        match self {
            Self::All => db::InvoiceListFilter::All,
            Self::Draft => db::InvoiceListFilter::Draft,
            Self::Unpaid => db::InvoiceListFilter::Unpaid,
            Self::Paid => db::InvoiceListFilter::Paid,
            Self::Overdue => db::InvoiceListFilter::Overdue {
                today: today.to_string(),
            },
        }
    }
}

/// What [`list`] is narrowed to.
#[derive(Clone, Debug, Default)]
pub struct ListInvoicesInput {
    pub project_id: Option<String>,
    pub filter: InvoiceFilter,
    /// Only this brand's (`"default"` for the default brand).
    pub brand_id: Option<String>,
    pub page: PageRequest,
}

/// Create a draft invoice for a project, in one transaction. Authorised
/// through the project. An archived project's existing items can still be
/// invoiced, but it takes no new ones.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    project_id: &str,
    input: CreateInvoiceInput,
) -> Result<db::Invoice> {
    let project = require_project_member(app, *who, project_id).await?;
    let user_id = who.require_user()?.id;
    let (reference, notes) =
        validate_invoice_details(input.reference.as_deref(), input.notes.as_deref())?;
    let ids = validate_new_invoice_item_ids(&input.item_ids, input.new_items.len(), &[])?;
    let new_fields = validate_new_invoice_lines(&project, &input.new_items)?;
    let items = fetch_eligible_items(app, &project.id, &ids).await?;

    let instance = require_instance(app, &project.instance_id).await?;
    check_invoice_total_within_safe_integer(&items, &new_fields, instance.gst_registered)?;

    let new_rows: Vec<db::NewBillableItem<'_>> = new_fields
        .iter()
        .map(|f| new_billable_item(&project, user_id, f))
        .collect();
    let created = app
        .db()
        .create_invoice(&db::NewInvoice {
            instance_id: &project.instance_id,
            project_id: &project.id,
            item_ids: &ids,
            new_items: &new_rows,
            created_by_user_id: user_id,
            brand_id: finance::brand::find(&instance, project.brand_id.as_deref())
                .map(|b| b.id.as_str()),
            reference: reference.as_deref(),
            notes: notes.as_deref(),
        })
        .await?
        .ok_or_else(|| {
            ApiError::conflict(
                "One or more items changed (deleted or put on another invoice) — reload and try again",
            )
        })?;
    Ok(created)
}

/// Replace a draft's own `reference` and `notes`; blank or omitted clears
/// one. Bumps `version`, so a finalize that read the draft before this fails
/// rather than freezing stale details.
pub async fn update_details(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    reference: Option<&str>,
    notes: Option<&str>,
) -> Result<db::Invoice> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    if invoice.status != db::InvoiceStatus::Draft {
        return Err(
            ApiError::conflict("Invoice is finalized — its details can no longer change").into(),
        );
    }
    let (reference, notes) = validate_invoice_details(reference, notes)?;
    let written = app
        .db()
        .update_invoice_details(
            &invoice.id,
            invoice.version,
            reference.as_deref(),
            notes.as_deref(),
        )
        .await?;
    if !written {
        return Err(invoice_changed().into());
    }
    Ok(db::Invoice {
        reference,
        notes,
        version: invoice.version + 1,
        updated_at: crate::clock::now_sec(),
        ..invoice
    })
}

/// Add to a draft invoice — the project's unbilled items, new lines, or
/// both — under the same rules as [`create`].
pub async fn add_items(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    item_ids: &[String],
    new_items: &[BillableItemInput],
) -> Result<db::Invoice> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    let user_id = who.require_user()?.id;
    if invoice.status != db::InvoiceStatus::Draft {
        return Err(ApiError::conflict("Invoice is finalized and can no longer be edited").into());
    }
    let new_ids = validate_new_invoice_item_ids(item_ids, new_items.len(), &invoice.item_ids)?;
    // Only new lines need the project: its archived flag and default rate.
    let project = if new_items.is_empty() {
        None
    } else {
        Some(
            one(app
                .db()
                .get_projects(&[invoice.project_id.as_str()])
                .await?)
            .ok_or_else(|| ApiError::not_found("Project", invoice.project_id.as_str()))?,
        )
    };
    let new_fields = match &project {
        Some(project) => validate_new_invoice_lines(project, new_items)?,
        None => vec![],
    };
    let attached_items = fetch_eligible_items(app, &invoice.project_id, &new_ids).await?;

    let existing_items: Vec<db::BillableItem> = if invoice.item_ids.is_empty() {
        vec![]
    } else {
        app.db()
            .get_billable_items(&invoice.item_ids)
            .await?
            .into_iter()
            .flatten()
            .collect()
    };
    let instance = require_instance(app, &invoice.instance_id).await?;
    let mut all_items = existing_items;
    all_items.extend(attached_items);
    check_invoice_total_within_safe_integer(&all_items, &new_fields, instance.gst_registered)?;

    let new_rows: Vec<db::NewBillableItem<'_>> = match &project {
        Some(project) => new_fields
            .iter()
            .map(|f| new_billable_item(project, user_id, f))
            .collect(),
        None => vec![],
    };
    let created = app
        .db()
        .add_invoice_items(
            &invoice.id,
            &invoice.project_id,
            &new_ids,
            &new_rows,
            invoice.version,
        )
        .await?
        .ok_or_else(invoice_changed)?;
    let mut item_ids_result = invoice.item_ids.clone();
    item_ids_result.extend(new_ids);
    item_ids_result.extend(created.into_iter().map(|item| item.id));
    Ok(db::Invoice {
        item_ids: item_ids_result,
        version: invoice.version + 1,
        updated_at: crate::clock::now_sec(),
        ..invoice
    })
}

/// Remove items from a draft invoice. Removing every one is allowed;
/// finalizing an empty draft is not.
pub async fn remove_items(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    item_ids: &[String],
) -> Result<db::Invoice> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    if invoice.status != db::InvoiceStatus::Draft {
        return Err(ApiError::conflict("Invoice is finalized and can no longer be edited").into());
    }
    let remove_ids = validate_remove_invoice_item_ids(item_ids, &invoice.item_ids)?;
    let committed = app
        .db()
        .remove_invoice_items(&invoice.id, &remove_ids, invoice.version)
        .await?;
    if !committed {
        return Err(invoice_changed().into());
    }
    let item_ids_result: Vec<String> = invoice
        .item_ids
        .iter()
        .filter(|id| !remove_ids.contains(id))
        .cloned()
        .collect();
    Ok(db::Invoice {
        item_ids: item_ids_result,
        version: invoice.version + 1,
        updated_at: crate::clock::now_sec(),
        ..invoice
    })
}

/// Delete a draft invoice, freeing its items to be invoiced again. Returns
/// its id.
pub async fn delete(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
) -> Result<String> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    if invoice.status != db::InvoiceStatus::Draft {
        return Err(ApiError::conflict("Only a draft invoice can be deleted").into());
    }
    let committed = app
        .db()
        .delete_invoice(&invoice.id, &invoice.item_ids, invoice.version)
        .await?;
    if !committed {
        return Err(invoice_changed().into());
    }
    Ok(invoice.id)
}

/// Finalize a draft invoice — CLAUDE.md's "finalize algorithm": re-read its
/// items consistently, read the project, client and instance, allocate the
/// number, build the frozen snapshot, and write it all in one conditional
/// transaction with the number's reservation row, which is what rules out a
/// duplicate. Strictly final.
pub async fn finalize(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    input: FinalizeInvoiceInput,
) -> Result<db::Invoice> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    let user = who.require_user()?;
    let explicit_number = explicit_number(user, &invoice.instance_id, input.number, "an invoice")?;
    if invoice.status != db::InvoiceStatus::Draft {
        return Err(ApiError::conflict("Invoice is already finalized").into());
    }
    if invoice.item_ids.is_empty() {
        return Err(anyhow!("Add at least one item before finalizing"));
    }
    let issue_date = finance::validate_item_date(&input.issue_date).map_err(|e| anyhow!(e))?;

    // Step 2: a consistent BatchGetItem, verifying every item still
    // points back at this invoice — closes the race between this
    // operation's own (consistent) invoice read and a concurrent detach.
    let fetched = app
        .db()
        .get_billable_items_consistent(&invoice.item_ids)
        .await?;
    let mut resolved_items = Vec::with_capacity(invoice.item_ids.len());
    for (id, item) in invoice.item_ids.iter().zip(fetched) {
        let item = item.ok_or_else(|| {
            ApiError::conflict(format!(
                "Billable item {id} is missing — reload and try again"
            ))
        })?;
        if item.invoice_id.as_deref() != Some(invoice.id.as_str()) {
            return Err(invoice_changed().into());
        }
        resolved_items.push(item);
    }

    // Step 3: instance + project + client, requiring business_name.
    let (instance, project, client) = load_invoice_parties(app, &invoice).await?;
    if instance
        .business_name
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return Err(anyhow!("Complete the finance settings first"));
    }

    let due_date = match input.due_date.as_deref() {
        Some(d) => finance::validate_item_date(d).map_err(|e| anyhow!(e))?,
        None => finance::add_days(&issue_date, client.payment_terms_days(&instance))
            .map_err(|e| anyhow!(e))?,
    };
    if due_date < issue_date {
        return Err(anyhow!("The due date can't be before the issue date"));
    }
    let source = finance::snapshot::SnapshotSource {
        instance: &instance,
        client: &client,
        project: &project,
        reference: invoice.reference.as_deref(),
        notes: invoice.notes.as_deref(),
        items: &resolved_items,
    };
    // Before a number is spent on it.
    finance::snapshot::check_discounts(&finance::snapshot::build_snapshot(
        &source, None, None, None,
    ))
    .map_err(|e| anyhow!(e))?;

    // Step 4: allocate the number — the counter's next, or the caller's
    // explicit choice.
    let number = match explicit_number {
        None => {
            let n = app
                .db()
                .increment_invoice_counter(&invoice.instance_id)
                .await?;
            u32::try_from(n).unwrap_or(u32::MAX)
        }
        Some(n) => {
            if app
                .db()
                .invoice_number_used(&invoice.instance_id, n)
                .await?
            {
                return Err(invoice_number_used(n).into());
            }
            // Forward-only, so a no-op for a number at or below the
            // counter; above it, keeps the automatic sequence clear of `n`.
            app.db()
                .set_last_invoice_number(&invoice.instance_id, u64::from(n))
                .await?;
            n
        }
    };

    // Step 5: build the snapshot.
    let snapshot = finance::snapshot::build_snapshot(
        &source,
        Some(number),
        Some(&issue_date),
        Some(&due_date),
    );
    let display_number = snapshot.display_number.clone().unwrap_or_default();
    finance::validate_total_within_safe_integer(snapshot.total_cents).map_err(|e| anyhow!(e))?;
    let snapshot_json = serde_json::to_string(&snapshot)
        .map_err(|e| anyhow!("Failed to serialize invoice snapshot: {e}"))?;
    // Stamped on the row with the snapshot: the brand it was built with.
    let brand_id =
        finance::brand::find(&instance, project.brand_id.as_deref()).map(|b| b.id.clone());

    // Step 6: the conditional write, with the number's reservation. A
    // failure here leaves a counter-allocated `number` unused — a gap,
    // never a duplicate (see `SCHEMA.md`'s "Known issues"); an explicit
    // one is simply still free, so a retry can claim it.
    let committed = app
        .db()
        .finalize_invoice(
            &invoice.instance_id,
            &invoice.id,
            invoice.version,
            &db::FinalizeInvoice {
                number,
                display_number: &display_number,
                issue_date: &issue_date,
                due_date: &due_date,
                snapshot_json: &snapshot_json,
                total_cents: snapshot.total_cents,
                gst_cents: snapshot.gst_cents,
                finalized_by_user_id: user.id,
                brand_id: brand_id.as_deref(),
            },
        )
        .await?;
    if !committed {
        // Either condition can fail; say which, when it's the number.
        if app
            .db()
            .invoice_number_used(&invoice.instance_id, number)
            .await?
        {
            return Err(invoice_number_used(number).into());
        }
        return Err(invoice_changed().into());
    }

    let now = crate::clock::now_sec();
    Ok(db::Invoice {
        status: db::InvoiceStatus::Finalized,
        version: invoice.version + 1,
        list_key: db::issued_list_key(&issue_date, number),
        number: Some(number),
        display_number: Some(display_number),
        issue_date: Some(issue_date),
        due_date: Some(due_date),
        snapshot: Some(snapshot_json),
        total_cents: Some(snapshot.total_cents),
        gst_cents: Some(snapshot.gst_cents),
        finalized_at: Some(now),
        finalized_by_user_id: Some(user.id.to_string()),
        updated_at: now,
        brand_id,
        ..invoice
    })
}

/// One invoice by id: `None` for one that's missing, in an instance the
/// caller isn't a member of, or in an instance that isn't a finance one,
/// alike. Strongly consistent, so an invoice just created is found.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::Invoice>> {
    let user = who.require_user()?;
    let Some(invoice) = app.db().get_invoice_consistent(id).await? else {
        return Ok(None);
    };
    if !user.is_member(&invoice.instance_id) {
        return Ok(None);
    }
    let is_finance = one(app
        .db()
        .get_instances(&[invoice.instance_id.as_str()])
        .await?)
    .is_some_and(|i| i.kind == db::InstanceKind::Finance);
    Ok(is_finance.then_some(invoice))
}

/// Several invoices at once, by id, in one batch read: for showing the ones other
/// rows point at. One that is missing or in an instance the caller isn't a
/// member of is left out.
pub async fn by_ids(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    ids: Vec<&str>,
) -> Result<HashMap<String, db::Invoice>> {
    let user = who.require_user()?;
    let ids = distinct(ids);
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = app.db().get_invoices(&ids).await?;
    Ok(visible(user, rows, |r| (&r.id, &r.instance_id)))
}

/// A finance instance's invoices, or one project's, in list order. A
/// project of another instance is `NOT_FOUND`.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    input: ListInvoicesInput,
) -> Result<Page<db::Invoice>> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let project_id = input.project_id.as_deref();
    check_project_filter(app, &instance, project_id).await?;

    let after = input.page.after.as_deref().map(decode_cursor).transpose()?;
    let has_after = after.is_some();
    let (page_size, _) = pagination_args(input.page.first, None, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE)?;
    let limit = fetch_limit(page_size)?;
    let scope = match project_id {
        Some(p) => db::InvoiceScope::Project(p),
        None => db::InvoiceScope::Instance(instance_id),
    };
    let invoices = app
        .db()
        .list_invoices(
            scope,
            input.filter.to_db(&finance::today_utc()),
            brand_filter(&instance, input.brand_id.as_deref())?,
            db::ListInvoicesPage { after, limit },
        )
        .await?;
    Ok(Page::new(invoices, page_size, has_after, encode_cursor))
}

/// `{list_key}:{id}` — see `db::InvoiceCursor`'s doc comment.
fn encode_cursor(i: &db::Invoice) -> String {
    format!("{}:{}", i.list_key, i.id)
}

fn decode_cursor(cursor: &str) -> Result<db::InvoiceCursor> {
    let (list_key, id) = split_list_cursor(cursor)?;
    Ok(db::InvoiceCursor { list_key, id })
}

/// An invoice's items as they are now — live rows, for a draft and a
/// finalized invoice alike, never the frozen lines. Strongly consistent, so
/// items an operation just attached are there. For an invoice the caller has
/// already been allowed to read.
pub async fn items(
    app: &(impl HasDb + Sync),
    invoice: &db::Invoice,
) -> Result<Vec<db::BillableItem>> {
    if invoice.item_ids.is_empty() {
        return Ok(vec![]);
    }
    let items = app
        .db()
        .get_billable_items_consistent(&invoice.item_ids)
        .await?;
    Ok(items.into_iter().flatten().collect())
}

/// What an invoice prints: the frozen snapshot of a finalized one (a JSON
/// parse, no I/O), or a draft's live one ([`draft_snapshot`]). For an
/// invoice the caller has already been allowed to read.
pub async fn snapshot(app: &(impl HasDb + Sync), invoice: &db::Invoice) -> Result<InvoiceSnapshot> {
    match invoice.status {
        db::InvoiceStatus::Finalized => frozen_snapshot(invoice),
        db::InvoiceStatus::Draft => draft_snapshot(app, invoice).await,
    }
}

/// A finalized invoice's frozen snapshot.
pub(super) fn frozen_snapshot(invoice: &db::Invoice) -> Result<InvoiceSnapshot> {
    let json = invoice
        .snapshot
        .as_deref()
        .ok_or_else(|| anyhow!("Finalized invoice {} is missing its snapshot", invoice.id))?;
    serde_json::from_str(json)
        .map_err(|e| anyhow!("Invoice {} has a corrupt snapshot: {e}", invoice.id))
}

/// A draft invoice's live snapshot (no number, issue or due date), built
/// from its project, instance, client and current items — what the web
/// preview shows and a draft's PDF is rendered from.
pub(super) async fn draft_snapshot(
    app: &(impl HasDb + Sync),
    invoice: &db::Invoice,
) -> Result<InvoiceSnapshot> {
    let (instance, project, client) = load_invoice_parties(app, invoice).await?;
    let items: Vec<db::BillableItem> = if invoice.item_ids.is_empty() {
        vec![]
    } else {
        app.db()
            .get_billable_items(&invoice.item_ids)
            .await?
            .into_iter()
            .flatten()
            .collect()
    };
    Ok(finance::snapshot::build_snapshot(
        &finance::snapshot::SnapshotSource {
            instance: &instance,
            client: &client,
            project: &project,
            reference: invoice.reference.as_deref(),
            notes: invoice.notes.as_deref(),
            items: &items,
        },
        None,
        None,
        None,
    ))
}

/// The instance, project and client an invoice is built from — what a
/// draft's live snapshot and [`finalize`] read.
async fn load_invoice_parties(
    app: &(impl HasDb + Sync),
    invoice: &db::Invoice,
) -> Result<(db::Instance, db::Project, db::Client)> {
    let project = one(app
        .db()
        .get_projects(&[invoice.project_id.as_str()])
        .await?)
    .ok_or_else(|| anyhow!("Project with ID {} missing", invoice.project_id))?;
    let instance = one(app
        .db()
        .get_instances(&[invoice.instance_id.as_str()])
        .await?)
    .ok_or_else(|| anyhow!("Instance with ID {} missing", invoice.instance_id))?;
    let client = one(app.db().get_clients(&[project.client_id.as_str()]).await?)
        .ok_or_else(|| anyhow!("Client with ID {} missing", project.client_id))?;
    Ok((instance, project, client))
}

/// The per-record authorization check every write to an invoice uses — the
/// same shape as [`require_project_member`]: user check before the fetch, then `NOT_FOUND` for a missing invoice and
/// for one in an instance the caller isn't a member of alike. Superusers
/// get no access (they don't pass a membership check). Uses
/// [`db::FinanceStore::get_invoice_consistent`], not the (eventually consistent)
/// batched read — every caller conditions a subsequent write on the
/// `status`/`version` this returns.
pub(super) async fn require_invoice_member(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::Invoice> {
    let user = who.require_user()?;
    let invoice = app.db().get_invoice_consistent(id).await?;
    Ok(user.member_record("Invoice", id, invoice, |r| &r.instance_id)?)
}

/// [`finalize`]'s `CONFLICT` for a number another invoice in the
/// instance already has.
fn invoice_number_used(number: u32) -> ApiError {
    ApiError::conflict(format!(
        "Invoice number {number} is already used in this instance"
    ))
}

/// Validate a set of billable-item ids to add to an invoice
/// ([`create`]/[`add_items`]): no duplicates against each other or `existing` (the invoice's current `item_ids` —
/// empty for [`create`]). `new_count` is how many lines the same call
/// enters directly (`new_items`): together with `ids` there must be at least
/// one, and the invoice's combined total is capped at [`MAX_INVOICE_ITEMS`].
fn validate_new_invoice_item_ids(
    ids: &[String],
    new_count: usize,
    existing: &[String],
) -> Result<Vec<String>> {
    if ids.is_empty() && new_count == 0 {
        return Err(anyhow!(
            "At least one item is required — an existing item id or a new item"
        ));
    }
    if existing.len() + ids.len() + new_count > MAX_INVOICE_ITEMS {
        return Err(anyhow!(
            "An invoice can have at most {MAX_INVOICE_ITEMS} items"
        ));
    }
    let mut seen: HashSet<String> = existing.iter().cloned().collect();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let s = id.clone();
        if !seen.insert(s.clone()) {
            return Err(anyhow!("Item {s} is duplicated"));
        }
        out.push(s);
    }
    Ok(out)
}

/// Validate a set of billable-item ids to remove from an invoice
/// ([`remove_items`]): at least one, no duplicates, and every id must
/// currently be on `current` (the invoice's own `item_ids`) — a clearer
/// error than letting the transaction's own condition fail on an id that
/// was never on this invoice.
fn validate_remove_invoice_item_ids(ids: &[String], current: &[String]) -> Result<Vec<String>> {
    if ids.is_empty() {
        return Err(anyhow!("At least one item id is required"));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let s = id.clone();
        if !seen.insert(s.clone()) {
            return Err(anyhow!("Item {s} is duplicated"));
        }
        if !current.iter().any(|x| x == &s) {
            return Err(anyhow!("Item {s} is not on this invoice"));
        }
        out.push(s);
    }
    Ok(out)
}

/// Fetch and validate a set of billable items being attached to an invoice
/// ([`create`]/[`add_items`]): every id must resolve to a row that
/// belongs to `project_id` and is currently unbilled. `NOT_FOUND` for a
/// missing id (it never existed, or belongs to another instance entirely);
/// `CONFLICT` for one that exists but isn't eligible (wrong project, or
/// already on an invoice) — this is a pre-check for a clear message, not
/// the sole guard: the transaction's own per-item condition re-checks both
/// atomically.
async fn fetch_eligible_items(
    app: &(impl HasDb + Sync),
    project_id: &str,
    ids: &[String],
) -> Result<Vec<db::BillableItem>> {
    let fetched = app.db().get_billable_items(ids).await?;
    let mut items = Vec::with_capacity(ids.len());
    for (id, item) in ids.iter().zip(fetched) {
        let item = item.ok_or_else(|| ApiError::not_found("BillableItem", id))?;
        if item.project_id != project_id {
            return Err(ApiError::conflict(format!(
                "Billable item {id} does not belong to this invoice's project"
            ))
            .into());
        }
        if item.invoice_id.is_some() {
            return Err(
                ApiError::conflict(format!("Billable item {id} is already on an invoice")).into(),
            );
        }
        items.push(item);
    }
    Ok(items)
}

/// Reject a prospective invoice total (subtotal + GST, in cents) that would
/// exceed `Number.MAX_SAFE_INTEGER` — see CLAUDE.md's "Finance" house
/// rule ("Totals overflow") and `finance::validate_total_within_safe_integer`.
/// `items` are the invoice's existing rows, `new_items` the lines entered
/// or edited in the same call.
pub(super) fn check_invoice_total_within_safe_integer(
    items: &[db::BillableItem],
    new_items: &[ValidBillableItem],
    gst_registered: bool,
) -> Result<()> {
    // Charges only: a discount can only bring the total down.
    let subtotal: i64 = items
        .iter()
        .filter(|it| !it.discount)
        .map(db::BillableItem::amount_cents)
        .chain(new_items.iter().filter(|it| !it.discount).map(|it| {
            finance::money::line_amount_cents(it.quantity_hundredths, it.unit_price_cents)
        }))
        .fold(0i64, i64::saturating_add);
    let gst = if gst_registered {
        finance::money::gst_cents(subtotal)
    } else {
        0
    };
    let total = subtotal.saturating_add(gst);
    finance::validate_total_within_safe_integer(total).map_err(|e| anyhow!(e))
}

/// [`validate_new_billable_item`] for each of an invoice's `new_items`,
/// naming the line (1-based) in any error.
fn validate_new_invoice_lines(
    project: &db::Project,
    inputs: &[BillableItemInput],
) -> Result<Vec<ValidBillableItem>> {
    inputs
        .iter()
        .enumerate()
        .map(|(i, input)| {
            validate_new_billable_item(project, input)
                .map_err(|e| anyhow!("New item {}: {e}", i + 1))
        })
        .collect()
}

/// Trim an invoice's own `reference` and `notes`; blank means none.
fn validate_invoice_details(
    reference: Option<&str>,
    notes: Option<&str>,
) -> Result<(Option<String>, Option<String>)> {
    Ok((
        normalize_field(reference, "reference", MAX_FIELD_LEN)?,
        normalize_field(notes, "notes", MAX_INVOICE_NOTES_LEN)?,
    ))
}
