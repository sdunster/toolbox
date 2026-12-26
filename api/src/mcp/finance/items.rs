//! Billable items: a project's charges and discounts.

use std::collections::HashMap;

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::finance::money;
use crate::finance::service::items::{self, BillableItemInput, ListBillableItemsInput};
use crate::finance::service::{invoices, projects};
use crate::mcp::args::{Choice, Decimal, Flat, OrDefault, Paging, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, listing, listing_schema, split_page, wrap};

use super::linked::required;
use super::{ById, deleted_schema};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_billable_items",
            "List billable items",
            "List billable items (work to be invoiced) in a FINANCE instance, \
             newest first, optionally for one project. `filter`: UNBILLED (not on any \
             invoice yet — what you can put on a new invoice), BILLED (on a draft or \
             finalized invoice) or ALL. Each item's `status` is UNBILLED, DRAFT or INVOICED. \
             Results are paged: pass `endCursor` as `after` for the next page.",
            list_items,
        )
        .returns(|| listing_schema("items", item_schema())),
        Tool::write(
            "create_billable_item",
            "Create billable item",
            "Record a unit of billable work against a project (it stays UNBILLED \
             until put on an invoice), or a fixed-amount DISCOUNT to put on an invoice with \
             it. The amount is computed for you: quantity x unit price, rounded half-up to \
             the cent (negative for a discount). Refused for an archived project.",
            create_item,
        )
        .returns(|| wrap("item", item_schema())),
        Tool::write(
            "update_billable_item",
            "Update billable item",
            "Replace a billable item's kind, date, description, quantity, unit, \
             unit price and GST-free flag (a full replace: an omitted gstFree becomes false, \
             an omitted unit is cleared, an omitted kind is CHARGE; an omitted \
             unitPriceCents keeps the current price). Refused if the item is on a FINALIZED \
             invoice; an item on a draft invoice can still be edited and the draft updates.",
            update_item,
        )
        .returns(|| wrap("item", item_schema()))
        .idempotent(true),
        Tool::write(
            "delete_billable_item",
            "Delete billable item",
            "Permanently delete a billable item. Refused if it is on any invoice, \
             draft or finalized — remove it from the draft first. Deleting an item made by \
             rebill_expense frees that expense to be re-billed.",
            delete_item,
        )
        .returns(deleted_schema)
        .destructive(true)
        .idempotent(true),
    ]
}

/// An ordinary charge, or a fixed-amount discount.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ItemKind {
    #[default]
    Charge,
    Discount,
}

choices! {
    ItemKind { Charge => "CHARGE", Discount => "DISCOUNT" }
    db::BillableItemFilter { All => "ALL", Unbilled => "UNBILLED", Billed => "BILLED" }
}

tool_args! {
    struct ListItems {
        instance_id: String,
        project_id: Option<String>,
        filter: OrDefault<db::BillableItemFilter>,
        paging: Flat<Paging>,
    }

    /// What an item says: `create_billable_item`'s and
    /// `update_billable_item`'s, and a line entered directly on an invoice.
    pub struct ItemFields {
        date: String = "YYYY-MM-DD.",
        description: String = "Multi-line; lines starting `* ` or `- ` print as bullets.",
        quantity: Decimal = "Decimal, at most 2 decimal places, > 0 and <= 1,000,000. e.g. \"1.5\".",
        unit_price_cents: Option<i64> = "GST-exclusive price in cents, 0 to 1,000,000,000. Optional for a CHARGE: a new item takes its project's defaultUnitPriceCents; an update keeps the current price. For a DISCOUNT, the amount it takes off (required, above 0).",
        gst_free: bool = "No GST on this line even when the business is GST-registered. On a DISCOUNT: it comes off the GST-free lines rather than the taxable ones.",
        unit: Option<String> = "What the quantity counts, printed after it: e.g. \"hrs\", \"ea\". Optional; not on a DISCOUNT.",
        kind: OrDefault<ItemKind> = "DISCOUNT is a fixed amount taken off the invoice: quantity must be \"1\" and unitPriceCents is the amount off. It prints and counts as a negative line.",
    }

    struct CreateItem {
        project_id: String,
        item: Flat<ItemFields>,
    }

    struct UpdateItem {
        id: String,
        item: Flat<ItemFields>,
    }
}

impl From<ItemFields> for BillableItemInput {
    fn from(i: ItemFields) -> Self {
        Self {
            date: i.date,
            description: i.description,
            quantity: i.quantity.0,
            unit_price_cents: i.unit_price_cents,
            gst_free: i.gst_free,
            unit: i.unit,
            discount: i.kind.0 == ItemKind::Discount,
        }
    }
}

async fn list_items(app: &impl ToolApp, who: Actor<'_>, args: ListItems) -> Result<Value> {
    let input = ListBillableItemsInput {
        project_id: args.project_id,
        filter: args.filter.0,
        page: args.paging.0.into(),
    };
    let (rows, end) = split_page(items::list(app, who, &args.instance_id, input).await?);
    Ok(listing("items", views(app, who, &rows, None).await?, end))
}

async fn create_item(app: &impl ToolApp, who: Writer<'_>, args: CreateItem) -> Result<Value> {
    let item = items::create(app, who, &args.project_id, args.item.0.into()).await?;
    one(app, *who, item, None).await
}

async fn update_item(app: &impl ToolApp, who: Writer<'_>, args: UpdateItem) -> Result<Value> {
    let (item, invoice) = items::update(app, who, &args.id, args.item.0.into()).await?;
    one(app, *who, item, invoice.as_ref()).await
}

async fn delete_item(app: &impl ToolApp, who: Writer<'_>, args: ById) -> Result<Value> {
    Ok(json!({ "deletedId": items::delete(app, who, &args.id).await? }))
}

/// One item, as every tool that returns one does.
pub async fn one(
    app: &impl ToolApp,
    who: Actor<'_>,
    item: db::BillableItem,
    invoice: Option<&db::Invoice>,
) -> Result<Value> {
    let rows = [item];
    let item = views(app, who, &rows, invoice).await?.pop();
    Ok(json!({ "item": item }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemView<'a> {
    id: &'a str,
    kind: String,
    date: &'a str,
    description: &'a str,
    quantity: String,
    unit: Option<&'a str>,
    unit_price_cents: i64,
    amount_cents: i64,
    gst_free: bool,
    status: &'static str,
    /// Left out where the invoice it is shown on names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<ProjectName>,
}

#[derive(Serialize)]
struct ProjectName {
    id: String,
    name: String,
}

impl<'a> ItemView<'a> {
    /// `statuses` as [`invoice_statuses`] gives them.
    pub fn new(item: &'a db::BillableItem, statuses: &InvoiceStatuses) -> Self {
        let kind = if item.discount {
            ItemKind::Discount
        } else {
            ItemKind::Charge
        };
        Self {
            id: &item.id,
            kind: kind.name(),
            date: &item.date,
            description: &item.description,
            quantity: money::format_quantity(item.quantity_hundredths),
            unit: item.unit.as_deref(),
            unit_price_cents: item.unit_price_cents,
            amount_cents: item.amount_cents(),
            gst_free: item.gst_free,
            status: status(item, statuses),
            project: None,
        }
    }
}

/// Items, each with its project. `invoice` is one just written that they may
/// be on, so it isn't read again.
async fn views<'a>(
    app: &impl ToolApp,
    who: Actor<'_>,
    rows: &'a [db::BillableItem],
    invoice: Option<&db::Invoice>,
) -> Result<Vec<ItemView<'a>>> {
    let project_ids = rows.iter().map(|i| i.project_id.as_str()).collect();
    let projects = projects::by_ids(app, who, project_ids).await?;
    let statuses = invoice_statuses(app, who, rows, invoice).await?;
    rows.iter()
        .map(|item| {
            let project = required(&projects, "Project", &item.project_id)?;
            let mut view = ItemView::new(item, &statuses);
            view.project = Some(ProjectName {
                id: project.id.clone(),
                name: project.name.clone(),
            });
            Ok(view)
        })
        .collect()
}

/// The status of the invoices some items are on, by invoice id.
pub type InvoiceStatuses = HashMap<String, db::InvoiceStatus>;

/// `known` is an invoice already in hand. It is used rather than read again:
/// a batch read is eventually consistent, and may not have a write this same
/// call just made.
pub async fn invoice_statuses(
    app: &impl ToolApp,
    who: Actor<'_>,
    items: &[db::BillableItem],
    known: Option<&db::Invoice>,
) -> Result<InvoiceStatuses> {
    let ids = items
        .iter()
        .filter_map(|i| i.invoice_id.as_deref())
        .filter(|id| known.is_none_or(|k| k.id != *id))
        .collect();
    let read = invoices::by_ids(app, who, ids).await?;
    Ok(read
        .values()
        .chain(known)
        .map(|i| (i.id.clone(), i.status))
        .collect())
}

/// Where an item stands: on no invoice, on a draft, or invoiced.
pub fn status(item: &db::BillableItem, statuses: &InvoiceStatuses) -> &'static str {
    match &item.invoice_id {
        None => "UNBILLED",
        Some(id) => match statuses.get(id) {
            Some(db::InvoiceStatus::Draft) => "DRAFT",
            Some(db::InvoiceStatus::Finalized) | None => "INVOICED",
        },
    }
}

pub fn item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "date": { "type": "string", "description": "YYYY-MM-DD." },
            "description": { "type": "string" },
            "kind": { "type": "string", "enum": ["CHARGE", "DISCOUNT"] },
            "quantity": { "type": "string", "description": "Decimal string, e.g. \"1.5\"." },
            "unit": { "type": ["string", "null"], "description": "What the quantity counts, e.g. \"hrs\"." },
            "unitPriceCents": { "type": "integer", "description": "GST-exclusive, in cents; for a DISCOUNT, the amount it takes off." },
            "amountCents": { "type": "integer", "description": "round-half-up(quantity x unit price), in cents; negative for a DISCOUNT." },
            "gstFree": { "type": "boolean", "description": "No GST on this line." },
            "status": { "type": "string", "enum": ["UNBILLED", "DRAFT", "INVOICED"] },
            "project": { "type": "object", "properties": { "id": { "type": "string" }, "name": { "type": "string" } } },
        },
    })
}
