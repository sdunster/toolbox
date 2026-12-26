//! Billable items: a project's charges and discounts, on an invoice or not
//! yet. What makes one valid is shared with the lines entered directly on a
//! draft invoice ([`super::invoices`]).

use std::collections::HashMap;

use anyhow::{Result, anyhow};

use super::invoices::{self, check_invoice_total_within_safe_integer};
use super::projects::{check_project_filter, require_project_member};
use super::{
    DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, distinct, encode_date_cursor, instance_gst_registered, one,
    require_finance_instance, split_date_cursor, visible,
};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::page::{Page, PageRequest, fetch_limit, pagination_args};

/// A billable item as a caller gives it, before validation.
#[derive(Clone, Debug)]
pub struct BillableItemInput {
    /// `YYYY-MM-DD`.
    pub date: String,
    pub description: String,
    /// A decimal with at most 2 dp (`"1.5"`); `"1"` for a discount.
    pub quantity: String,
    /// GST-exclusive cents. Omitted, a new charge takes its project's
    /// default rate. For a discount, the amount off.
    pub unit_price_cents: Option<i64>,
    pub gst_free: bool,
    /// What the quantity counts (`hrs`).
    pub unit: Option<String>,
    /// A fixed-amount discount rather than a charge.
    pub discount: bool,
}

/// A [`BillableItemInput`] after validation — canonical date, trimmed
/// description, quantity in hundredths.
pub struct ValidBillableItem {
    pub date: String,
    pub description: String,
    pub quantity_hundredths: i64,
    pub unit_price_cents: i64,
    pub unit: Option<String>,
    pub discount: bool,
    pub gst_free: bool,
}

/// What [`list`] is narrowed to.
#[derive(Clone, Debug)]
pub struct ListBillableItemsInput {
    pub project_id: Option<String>,
    pub filter: db::BillableItemFilter,
    pub page: PageRequest,
}

/// Record a billable item against a project. Authorised through the project;
/// an archived one takes no new items.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    project_id: &str,
    input: BillableItemInput,
) -> Result<db::BillableItem> {
    let project = require_project_member(app, *who, project_id).await?;
    let user_id = who.require_user()?.id;
    let fields = validate_new_billable_item(&project, &input)?;
    Ok(app
        .db()
        .create_billable_item(&new_billable_item(&project, user_id, &fields))
        .await?)
}

/// Full-replace a billable item; an omitted price keeps its current one.
/// An item on a draft invoice stays editable — the write also bumps that
/// invoice's `version`, conditioned on it still being a draft. One on a
/// finalized invoice is refused, here for a clear message and again in the
/// write's condition.
///
/// Returns the draft invoice it is on too, as strongly read before the
/// write, so a caller needn't read it again.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: BillableItemInput,
) -> Result<(db::BillableItem, Option<db::Invoice>)> {
    let item = require_billable_item_member(app, *who, id).await?;
    let invoice = if let Some(invoice_id) = &item.invoice_id {
        let invoice = app
            .db()
            .get_invoice_consistent(invoice_id)
            .await?
            .ok_or_else(|| {
                ApiError::conflict("Billable item's invoice is missing — reload and try again")
            })?;
        if invoice.status != db::InvoiceStatus::Draft {
            return Err(ApiError::conflict(
                "Billable item is on a finalized invoice and can no longer be edited",
            )
            .into());
        }
        Some(invoice)
    } else {
        None
    };
    let fields = validate_billable_item_input(
        &input,
        input.unit_price_cents.unwrap_or(item.unit_price_cents),
    )?;
    if fields.discount && item.source_expense_id.is_some() {
        return Err(anyhow!("A re-billed expense can't be made a discount"));
    }
    if let Some(invoice) = &invoice {
        let mut others = invoices::items(app, invoice).await?;
        others.retain(|other| other.id != item.id);
        let registered = instance_gst_registered(app, &item.instance_id).await?;
        check_invoice_total_within_safe_integer(
            &others,
            std::slice::from_ref(&fields),
            registered,
        )?;
    }
    let written = app
        .db()
        .update_billable_item(
            &item.id,
            item.invoice_id.as_deref(),
            db::BillableItemUpdateShape::Fields {
                date: &fields.date,
                description: &fields.description,
                quantity_hundredths: fields.quantity_hundredths,
                unit_price_cents: fields.unit_price_cents,
                unit: fields.unit.as_deref(),
                discount: fields.discount,
                gst_free: fields.gst_free,
            },
        )
        .await?;
    if !written {
        // Covers both write shapes' condition failures — the item was
        // deleted, attached to an invoice (unbilled path), or its
        // invoice was finalized concurrently (draft-item path) — so
        // this can't claim a specific cause it hasn't actually checked.
        return Err(ApiError::conflict(
            "Billable item changed concurrently — reload and try again",
        )
        .into());
    }
    let updated = db::BillableItem {
        date: fields.date,
        description: fields.description,
        quantity_hundredths: fields.quantity_hundredths,
        unit_price_cents: fields.unit_price_cents,
        unit: fields.unit,
        discount: fields.discount,
        gst_free: fields.gst_free,
        updated_at: crate::clock::now_sec(),
        ..item
    };
    Ok((updated, invoice))
}

/// Delete an unbilled item, returning its id. Refused while it is on any
/// invoice, a draft included. One that re-bills an expense frees it to be
/// re-billed again, in the same transaction.
pub async fn delete(app: &(impl HasDb + Sync), who: Writer<'_>, id: &str) -> Result<String> {
    let item = require_billable_item_member(app, *who, id).await?;
    if item.invoice_id.is_some() {
        return Err(ApiError::conflict("Billable item is already on an invoice").into());
    }
    if !app
        .db()
        .delete_billable_item(&item.id, item.source_expense_id.as_deref())
        .await?
    {
        return Err(ApiError::conflict(
            "Billable item changed (deleted or put on an invoice) — reload and try again",
        )
        .into());
    }
    Ok(item.id)
}

/// Several billable items at once, by id, in one batch read: for showing the ones other
/// rows point at. One that is missing or in an instance the caller isn't a
/// member of is left out.
pub async fn by_ids(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    ids: Vec<&str>,
) -> Result<HashMap<String, db::BillableItem>> {
    let user = who.require_user()?;
    let ids = distinct(ids);
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = app.db().get_billable_items(&ids).await?;
    Ok(visible(user, rows, |r| (&r.id, &r.instance_id)))
}

/// A finance instance's billable items, or one project's, newest date first.
/// A project of another instance is `NOT_FOUND`.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    input: ListBillableItemsInput,
) -> Result<Page<db::BillableItem>> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let project_id = input.project_id.as_deref();
    check_project_filter(app, &instance, project_id).await?;

    let after = input.page.after.as_deref().map(decode_cursor).transpose()?;
    let has_after = after.is_some();
    let (page_size, _) = pagination_args(input.page.first, None, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE)?;
    let limit = fetch_limit(page_size)?;
    let scope = match project_id {
        Some(p) => db::BillableItemScope::Project(p),
        None => db::BillableItemScope::Instance(&instance.id),
    };
    let items = app
        .db()
        .list_billable_items(
            scope,
            input.filter,
            db::ListBillableItemsPage { after, limit },
        )
        .await?;
    Ok(Page::new(items, page_size, has_after, |i| {
        encode_date_cursor(&i.date, &i.id)
    }))
}

fn decode_cursor(cursor: &str) -> Result<db::BillableItemCursor> {
    let (date, id) = split_date_cursor(cursor)?;
    Ok(db::BillableItemCursor { date, id })
}

/// The per-record authorization of an operation on one item, like
/// [`require_project_member`]: `NOT_FOUND` for a missing item and for one in
/// an instance the caller isn't a member of alike. Superusers get no access.
async fn require_billable_item_member(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::BillableItem> {
    let user = who.require_user()?;
    let item = one(app.db().get_billable_items(&[id]).await?);
    Ok(user.member_record("BillableItem", id, item, |r| &r.instance_id)?)
}

/// `unit_price_cents` is the price the caller resolved — the input's own,
/// else the project's default (create) or the item's current one (update).
/// A discount takes quantity `"1"`, a price above zero (the amount off) and
/// no unit.
pub fn validate_billable_item_input(
    input: &BillableItemInput,
    unit_price_cents: i64,
) -> Result<ValidBillableItem> {
    let discount = input.discount;
    let quantity_hundredths =
        finance::money::parse_quantity(&input.quantity).map_err(|e| anyhow!(e))?;
    let unit = finance::validate_unit(input.unit.as_deref()).map_err(|e| anyhow!(e))?;
    let unit_price_cents =
        finance::validate_unit_price_cents(unit_price_cents).map_err(|e| anyhow!(e))?;
    if discount {
        if quantity_hundredths != 100 {
            return Err(anyhow!("A discount's quantity is always 1"));
        }
        if unit.is_some() {
            return Err(anyhow!("A discount has no unit"));
        }
        if unit_price_cents == 0 {
            return Err(anyhow!("A discount must take something off"));
        }
    }
    Ok(ValidBillableItem {
        date: finance::validate_item_date(&input.date).map_err(|e| anyhow!(e))?,
        description: finance::validate_description(&input.description).map_err(|e| anyhow!(e))?,
        quantity_hundredths,
        unit_price_cents,
        unit,
        discount,
        gst_free: input.gst_free,
    })
}

/// Validate a *new* billable item on `project` — `createBillableItem`'s
/// rules, shared with the lines `createInvoice`/`addInvoiceItems` enter
/// directly on a draft (`newItems`), so an item is the same whichever way
/// it was entered: an archived project takes none, and an omitted
/// `unitPriceCents` on a charge falls back to the project's default rate.
pub fn validate_new_billable_item(
    project: &db::Project,
    input: &BillableItemInput,
) -> Result<ValidBillableItem> {
    if project.archived {
        return Err(anyhow!(
            "Project is archived — un-archive it to add billable items"
        ));
    }
    // A discount names its own amount; the project's rate is for charges.
    let default_price = if input.discount {
        None
    } else {
        project.default_unit_price_cents
    };
    let unit_price_cents = input.unit_price_cents.or(default_price).ok_or_else(|| {
        if input.discount {
            anyhow!("Give the discount's amount")
        } else {
            anyhow!("Unit price is required — this project has no default rate")
        }
    })?;
    validate_billable_item_input(input, unit_price_cents)
}

/// The row to write for a validated new item on `project`.
pub fn new_billable_item<'a>(
    project: &'a db::Project,
    user_id: &'a str,
    fields: &'a ValidBillableItem,
) -> db::NewBillableItem<'a> {
    db::NewBillableItem {
        instance_id: &project.instance_id,
        project_id: &project.id,
        date: &fields.date,
        description: &fields.description,
        quantity_hundredths: fields.quantity_hundredths,
        unit_price_cents: fields.unit_price_cents,
        unit: fields.unit.as_deref(),
        discount: fields.discount,
        gst_free: fields.gst_free,
        created_by_user_id: user_id,
    }
}
