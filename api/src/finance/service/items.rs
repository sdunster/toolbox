//! What a valid billable item is — shared by the item operations and by the
//! lines entered directly on a draft invoice.

use anyhow::{Result, anyhow};

use crate::db;
use crate::finance;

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
