//! [`db::FinanceStore`] on DynamoDB: clients, projects, billable items, expenses,
//! invoices, credit notes and the document-number counters.

use super::{
    CapKind, Handler, HydrationError, Item, conditional_write_result, hydrate_items,
    map_update_err, new_id, query_all, record_capacity, sdk_err_msg, set_remove_expression,
};
use crate::db;
use anyhow::anyhow;
use aws_sdk_dynamodb::error::SdkError;
use aws_sdk_dynamodb::types::{
    AttributeValue, Delete, Put, ReturnConsumedCapacity, ReturnValue, TransactWriteItem, Update,
};
use std::collections::HashMap;

impl TryInto<db::Client> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Client, Self::Error> {
        Ok(db::Client {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Client missing instance_id"))?,
            fields: db::ClientFields {
                name: self
                    .string_field("name")?
                    .ok_or_else(|| anyhow!("Client missing name"))?,
                abn: self.string_field("abn")?,
                address: self.string_field("address")?,
                email: self.string_field("email")?,
                payment_terms_days: self.i64_field("payment_terms_days")?.map(|d| d as u32),
            },
            archived: self.bool_field("archived")?.unwrap_or(false),
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Client missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Client missing updated_at"))?
                as u64,
        })
    }
}

impl TryInto<db::Project> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Project, Self::Error> {
        Ok(db::Project {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Project missing instance_id"))?,
            client_id: self
                .string_field("client_id")?
                .ok_or_else(|| anyhow!("Project missing client_id"))?,
            name: self
                .string_field("name")?
                .ok_or_else(|| anyhow!("Project missing name"))?,
            reference: self.string_field("reference")?,
            default_unit_price_cents: self.i64_field("default_unit_price_cents")?,
            brand_id: self.string_field("brand_id")?,
            archived: self.bool_field("archived")?.unwrap_or(false),
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Project missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Project missing updated_at"))?
                as u64,
        })
    }
}

impl TryInto<db::BillableItem> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::BillableItem, Self::Error> {
        Ok(db::BillableItem {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("BillableItem missing instance_id"))?,
            project_id: self
                .string_field("project_id")?
                .ok_or_else(|| anyhow!("BillableItem missing project_id"))?,
            date: self
                .string_field("date")?
                .ok_or_else(|| anyhow!("BillableItem missing date"))?,
            description: self
                .string_field("description")?
                .ok_or_else(|| anyhow!("BillableItem missing description"))?,
            quantity_hundredths: self
                .i64_field("quantity_hundredths")?
                .ok_or_else(|| anyhow!("BillableItem missing quantity_hundredths"))?,
            unit_price_cents: self
                .i64_field("unit_price_cents")?
                .ok_or_else(|| anyhow!("BillableItem missing unit_price_cents"))?,
            unit: self.string_field("unit")?,
            discount: match self.string_field("kind")?.as_deref() {
                None => false,
                Some("discount") => true,
                Some(other) => {
                    return Err(anyhow!("BillableItem has unknown kind {other:?}").into());
                }
            },
            invoice_id: self.string_field("invoice_id")?,
            gst_free: self.bool_field("gst_free")?.unwrap_or(false),
            source_expense_id: self.string_field("source_expense_id")?,
            created_by_user_id: self
                .string_field("created_by_user_id")?
                .ok_or_else(|| anyhow!("BillableItem missing created_by_user_id"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("BillableItem missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("BillableItem missing updated_at"))?
                as u64,
        })
    }
}

impl TryInto<db::Expense> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Expense, Self::Error> {
        let raw_category = self
            .string_field("category")?
            .ok_or_else(|| anyhow!("Expense missing category"))?;
        let category = db::ExpenseCategory::parse(&raw_category)
            .ok_or_else(|| anyhow!("Expense has unknown category {raw_category:?}"))?;
        let detail = if category == db::ExpenseCategory::VehicleKm {
            db::ExpenseDetail::VehicleKm {
                distance_tenths_km: self
                    .i64_field("distance_tenths_km")?
                    .ok_or_else(|| anyhow!("Expense missing distance_tenths_km"))?,
                rate_cents_per_km: self
                    .i64_field("rate_cents_per_km")?
                    .ok_or_else(|| anyhow!("Expense missing rate_cents_per_km"))?,
            }
        } else {
            db::ExpenseDetail::Purchase {
                supplier: self
                    .string_field("supplier")?
                    .ok_or_else(|| anyhow!("Expense missing supplier"))?,
                total_cents: self
                    .i64_field("total_cents")?
                    .ok_or_else(|| anyhow!("Expense missing total_cents"))?,
                gst_cents: self.i64_field("gst_cents")?,
                business_use_percent: self.i64_field("business_use_percent")?.map(|p| p as u32),
                gst_not_claimable: self.bool_field("gst_not_claimable")?.unwrap_or(false),
                asset: self.bool_field("asset")?.unwrap_or(false),
            }
        };
        Ok(db::Expense {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Expense missing instance_id"))?,
            fields: db::ExpenseFields {
                project_id: self.string_field("project_id")?,
                date: self
                    .string_field("date")?
                    .ok_or_else(|| anyhow!("Expense missing date"))?,
                category,
                description: self.string_field("description")?,
                detail,
                brand_id: self.string_field("brand_id")?,
            },
            billable_item_id: self.string_field("billable_item_id")?,
            receipts: match self.string_field("receipts")? {
                None => Vec::new(),
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow!("Expense has corrupt receipts: {e}"))?,
            },
            created_by_user_id: self
                .string_field("created_by_user_id")?
                .ok_or_else(|| anyhow!("Expense missing created_by_user_id"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Expense missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Expense missing updated_at"))?
                as u64,
        })
    }
}

/// Every editable `expense` attribute, `Some` to write and `None` to leave
/// absent (`create_expense`) or `REMOVE` (`update_expense`) — the
/// omit-optional-attributes house rule, in one place for both writes.
fn expense_attributes(fields: &db::ExpenseFields) -> Vec<(&'static str, Option<AttributeValue>)> {
    let s = |v: &str| Some(AttributeValue::S(v.to_string()));
    let n = |v: i64| Some(AttributeValue::N(v.to_string()));
    let mut purchase = (None, None, None, None, None, None);
    let mut trip = (None, None);
    match &fields.detail {
        db::ExpenseDetail::Purchase {
            supplier,
            total_cents,
            gst_cents,
            business_use_percent,
            gst_not_claimable,
            asset,
        } => {
            purchase = (
                s(supplier),
                n(*total_cents),
                gst_cents.and_then(n),
                business_use_percent.and_then(|p| n(i64::from(p))),
                gst_not_claimable.then_some(AttributeValue::Bool(true)),
                asset.then_some(AttributeValue::Bool(true)),
            );
        }
        db::ExpenseDetail::VehicleKm {
            distance_tenths_km,
            rate_cents_per_km,
        } => trip = (n(*distance_tenths_km), n(*rate_cents_per_km)),
    }
    let (supplier, total, gst, business_use, not_claimable, asset) = purchase;
    let (distance, rate) = trip;
    vec![
        ("project_id", fields.project_id.as_deref().and_then(s)),
        ("date", s(&fields.date)),
        ("category", s(fields.category.as_str())),
        ("description", fields.description.as_deref().and_then(s)),
        ("supplier", supplier),
        ("total_cents", total),
        ("gst_cents", gst),
        ("business_use_percent", business_use),
        ("gst_not_claimable", not_claimable),
        ("asset", asset),
        ("distance_tenths_km", distance),
        ("rate_cents_per_km", rate),
        ("brand_id", fields.brand_id.as_deref().and_then(s)),
    ]
}

impl TryInto<db::Invoice> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Invoice, Self::Error> {
        let status_str = self
            .string_field("status")?
            .ok_or_else(|| anyhow!("Invoice missing status"))?;
        let status = db::InvoiceStatus::parse(&status_str)
            .ok_or_else(|| anyhow!("Invoice has unrecognized status: {status_str}"))?;
        Ok(db::Invoice {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Invoice missing instance_id"))?,
            project_id: self
                .string_field("project_id")?
                .ok_or_else(|| anyhow!("Invoice missing project_id"))?,
            status,
            version: self
                .i64_field("version")?
                .ok_or_else(|| anyhow!("Invoice missing version"))? as u64,
            item_ids: self.string_set_field("item_ids")?,
            created_by_user_id: self
                .string_field("created_by_user_id")?
                .ok_or_else(|| anyhow!("Invoice missing created_by_user_id"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Invoice missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Invoice missing updated_at"))?
                as u64,
            list_key: self
                .string_field("list_key")?
                .ok_or_else(|| anyhow!("Invoice missing list_key"))?,
            reference: self.string_field("reference")?,
            notes: self.string_field("notes")?,
            number: self.i64_field("number")?.map(|n| n as u32),
            display_number: self.string_field("display_number")?,
            issue_date: self.string_field("issue_date")?,
            snapshot: self.string_field("snapshot")?,
            total_cents: self.i64_field("total_cents")?,
            finalized_at: self.i64_field("finalized_at")?.map(|t| t as u64),
            finalized_by_user_id: self.string_field("finalized_by_user_id")?,
            settled_date: self.string_field("settled_date")?,
            pdf_s3_key: self.string_field("pdf_s3_key")?,
            due_date: self.string_field("due_date")?,
            gst_cents: self.i64_field("gst_cents")?,
            payments: match self.string_field("payments")? {
                None => Vec::new(),
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow!("Invoice has corrupt payments: {e}"))?,
            },
            credited_cents: self.i64_field("credited_cents")?.unwrap_or(0),
            credited_gst_cents: self.i64_field("credited_gst_cents")?.unwrap_or(0),
            sent_at: self.i64_field("sent_at")?.map(|t| t as u64),
            sent_to: self.string_set_field("sent_to")?,
            brand_id: self.string_field("brand_id")?,
        })
    }
}

impl TryInto<db::CreditNote> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::CreditNote, Self::Error> {
        let req_s = |field: &str| -> Result<String, HydrationError> {
            Ok(self
                .string_field(field)?
                .ok_or_else(|| anyhow!("CreditNote missing {field}"))?)
        };
        let req_n = |field: &str| -> Result<i64, HydrationError> {
            Ok(self
                .i64_field(field)?
                .ok_or_else(|| anyhow!("CreditNote missing {field}"))?)
        };
        Ok(db::CreditNote {
            id: self.id()?,
            instance_id: req_s("instance_id")?,
            invoice_id: req_s("invoice_id")?,
            project_id: req_s("project_id")?,
            number: req_n("number")? as u32,
            display_number: req_s("display_number")?,
            issue_date: req_s("issue_date")?,
            list_key: req_s("list_key")?,
            reason: req_s("reason")?,
            snapshot: req_s("snapshot")?,
            subtotal_cents: req_n("subtotal_cents")?,
            gst_cents: req_n("gst_cents")?,
            total_cents: req_n("total_cents")?,
            created_by_user_id: req_s("created_by_user_id")?,
            created_at: req_n("created_at")? as u64,
            pdf_s3_key: self.string_field("pdf_s3_key")?,
            sent_at: self.i64_field("sent_at")?.map(|t| t as u64),
            sent_to: self.string_set_field("sent_to")?,
            brand_id: self.string_field("brand_id")?,
        })
    }
}

/// The GSI, its hash attribute, and the hash value a credit-note listing
/// reads.
fn credit_note_index(scope: db::CreditNoteScope<'_>) -> (&'static str, &'static str, &str) {
    match scope {
        db::CreditNoteScope::Instance(id) => ("instance_id-list_key-index", "instance_id", id),
        db::CreditNoteScope::Invoice(id) => ("invoice_id-list_key-index", "invoice_id", id),
    }
}

/// `billable_item.kind` for a discount line; absent for an ordinary charge.
const BILLABLE_ITEM_KIND_DISCOUNT: &str = "discount";

/// A new `billable_item` row and the record it hydrates to — shared by
/// `create_billable_item` and `rebill_expense`.
/// `Put`s for lines entered directly on a draft invoice
/// (`create_invoice`/`add_invoice_items`): each row is written with
/// `invoice_id` already set, conditioned on `attribute_not_exists(id)` like
/// every other `create_*`. Returns the transaction items and the records.
fn new_invoice_item_puts(
    table_name: &str,
    invoice_id: &str,
    items: &[db::NewBillableItem<'_>],
) -> db::Result<(Vec<TransactWriteItem>, Vec<db::BillableItem>)> {
    let mut puts = Vec::with_capacity(items.len());
    let mut records = Vec::with_capacity(items.len());
    for item in items {
        let (row, record) = billable_item_row(item, None, Some(invoice_id));
        let put = Put::builder()
            .table_name(table_name)
            .set_item(Some(row))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        puts.push(TransactWriteItem::builder().put(put).build());
        records.push(record);
    }
    Ok((puts, records))
}

fn billable_item_row(
    item: &db::NewBillableItem<'_>,
    source_expense_id: Option<&str>,
    invoice_id: Option<&str>,
) -> (HashMap<String, AttributeValue>, db::BillableItem) {
    let id = new_id();
    let now = crate::clock::now_sec();
    let mut row: HashMap<String, AttributeValue> = HashMap::from([
        ("id".to_string(), AttributeValue::S(id.clone())),
        (
            "instance_id".to_string(),
            AttributeValue::S(item.instance_id.to_string()),
        ),
        (
            "project_id".to_string(),
            AttributeValue::S(item.project_id.to_string()),
        ),
        ("date".to_string(), AttributeValue::S(item.date.to_string())),
        (
            "description".to_string(),
            AttributeValue::S(item.description.to_string()),
        ),
        (
            "quantity_hundredths".to_string(),
            AttributeValue::N(item.quantity_hundredths.to_string()),
        ),
        (
            "unit_price_cents".to_string(),
            AttributeValue::N(item.unit_price_cents.to_string()),
        ),
        (
            "created_by_user_id".to_string(),
            AttributeValue::S(item.created_by_user_id.to_string()),
        ),
        ("created_at".to_string(), AttributeValue::N(now.to_string())),
        ("updated_at".to_string(), AttributeValue::N(now.to_string())),
    ]);
    if item.gst_free {
        row.insert("gst_free".to_string(), AttributeValue::Bool(true));
    }
    if let Some(unit) = item.unit {
        row.insert("unit".to_string(), AttributeValue::S(unit.to_string()));
    }
    if item.discount {
        row.insert(
            "kind".to_string(),
            AttributeValue::S(BILLABLE_ITEM_KIND_DISCOUNT.to_string()),
        );
    }
    if let Some(expense_id) = source_expense_id {
        row.insert(
            "source_expense_id".to_string(),
            AttributeValue::S(expense_id.to_string()),
        );
    }
    if let Some(invoice_id) = invoice_id {
        row.insert(
            "invoice_id".to_string(),
            AttributeValue::S(invoice_id.to_string()),
        );
    }
    let record = db::BillableItem {
        id,
        instance_id: item.instance_id.to_string(),
        project_id: item.project_id.to_string(),
        date: item.date.to_string(),
        description: item.description.to_string(),
        quantity_hundredths: item.quantity_hundredths,
        unit_price_cents: item.unit_price_cents,
        unit: item.unit.map(str::to_string),
        discount: item.discount,
        invoice_id: invoice_id.map(str::to_string),
        gst_free: item.gst_free,
        source_expense_id: source_expense_id.map(str::to_string),
        created_by_user_id: item.created_by_user_id.to_string(),
        created_at: now,
        updated_at: now,
    };
    (row, record)
}

/// Every editable `project` attribute as `(name, placeholder, value)` —
/// shared by `create_project` (absent ones are simply not written) and
/// `update_project` (absent ones are `REMOVE`d). `reference` is a reserved
/// word, so it goes by `#ref`.
fn project_attributes(
    f: &db::ProjectFields,
) -> Vec<(&'static str, &'static str, Option<AttributeValue>)> {
    let s = |v: &Option<String>| v.as_ref().map(|v| AttributeValue::S(v.clone()));
    vec![
        ("#n", ":name", Some(AttributeValue::S(f.name.clone()))),
        (
            "client_id",
            ":client_id",
            Some(AttributeValue::S(f.client_id.clone())),
        ),
        ("#ref", ":reference", s(&f.reference)),
        (
            "default_unit_price_cents",
            ":rate",
            f.default_unit_price_cents
                .map(|c| AttributeValue::N(c.to_string())),
        ),
        ("brand_id", ":brand_id", s(&f.brand_id)),
    ]
}

/// Every editable `client` attribute as `(name, placeholder, value)` — the
/// [`project_attributes`] shape, shared by `create_client` and
/// `update_client`.
fn client_attributes(
    f: &db::ClientFields,
) -> Vec<(&'static str, &'static str, Option<AttributeValue>)> {
    let s = |v: &Option<String>| v.as_ref().map(|v| AttributeValue::S(v.clone()));
    vec![
        ("#n", ":name", Some(AttributeValue::S(f.name.clone()))),
        ("abn", ":abn", s(&f.abn)),
        ("address", ":address", s(&f.address)),
        ("email", ":email", s(&f.email)),
        (
            "payment_terms_days",
            ":terms",
            f.payment_terms_days
                .map(|d| AttributeValue::N(d.to_string())),
        ),
    ]
}

/// The `FilterExpression` clause (and its `:brand_id` value, if any) that
/// narrows a listing to one brand — `attribute_not_exists` for the default
/// brand, whose rows carry no `brand_id`.
fn brand_filter_clause(brand: db::BrandFilter<'_>) -> (&'static str, Option<AttributeValue>) {
    match brand {
        db::BrandFilter::Default => ("attribute_not_exists(brand_id)", None),
        db::BrandFilter::Brand(id) => (
            "brand_id = :brand_id",
            Some(AttributeValue::S(id.to_string())),
        ),
    }
}

/// `existing` (if any) and the brand clause (if any), `AND`ed.
fn and_brand_filter(
    existing: Option<&str>,
    brand: Option<db::BrandFilter<'_>>,
) -> (Option<String>, Option<AttributeValue>) {
    let (clause, value) = match brand {
        Some(b) => {
            let (c, v) = brand_filter_clause(b);
            (Some(c), v)
        }
        None => (None, None),
    };
    let expr = match (existing, clause) {
        (Some(e), Some(c)) => Some(format!("({e}) AND {c}")),
        (Some(e), None) => Some(e.to_string()),
        (None, Some(c)) => Some(c.to_string()),
        (None, None) => None,
    };
    (expr, value)
}

impl Handler {
    // ── document-number counters ──────────────────────────────────────────
    //
    // `attr` names one of the instance counter row's `last_*_number`
    // attributes: the last number handed out, allocated by atomic `ADD` and
    // only ever moved forward otherwise (see `SCHEMA.md`'s "Known issues").

    /// `ADD attr 1` on the instance's counter row; the new value.
    async fn increment_counter(&self, instance_id: &str, attr: &str) -> db::Result<u64> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(instance_id.to_string()))
            .update_expression(format!("ADD {attr} :one"))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .return_values(ReturnValue::UpdatedNew)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "increment_counter",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        resp.attributes
            .as_ref()
            .and_then(|a| a.get(attr))
            .and_then(|v| v.as_n().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| db::Error::Infrastructure(format!("counter update missing {attr}")))
    }

    /// The counter's current value, `0` when unset.
    async fn get_counter(&self, instance_id: &str, attr: &str) -> db::Result<u64> {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(instance_id.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("get_counter", resp.consumed_capacity(), CapKind::Read);
        Ok(resp
            .item
            .as_ref()
            .and_then(|item| item.get(attr))
            .and_then(|v| v.as_n().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0))
    }

    /// Set the counter to `new_value`, conditioned on that not moving it
    /// backward. `Ok(false)` when it would.
    async fn raise_counter(
        &self,
        instance_id: &str,
        attr: &str,
        new_value: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(instance_id.to_string()))
            .update_expression(format!("SET {attr} = :new_value"))
            .condition_expression(format!(
                "attribute_not_exists({attr}) OR {attr} <= :new_value"
            ))
            .expression_attribute_values(":new_value", AttributeValue::N(new_value.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("raise_counter", resp)
    }

    /// Whether a `counter` row (a number reservation) exists — a consistent
    /// read, so a reservation made a moment ago is seen.
    async fn counter_row_exists(&self, id: &str) -> db::Result<bool> {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(id.to_string()))
            .consistent_read(true)
            .projection_expression("id")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "counter_row_exists",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        Ok(resp.item.is_some())
    }
}

impl db::FinanceStore for Handler {
    // ── client ────────────────────────────────────────────────────────────

    async fn create_client(
        &self,
        instance_id: &str,
        fields: &db::ClientFields,
    ) -> db::Result<db::Client> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let mut item: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), AttributeValue::S(id.clone())),
            (
                "instance_id".to_string(),
                AttributeValue::S(instance_id.to_string()),
            ),
            ("created_at".to_string(), AttributeValue::N(now.to_string())),
            ("updated_at".to_string(), AttributeValue::N(now.to_string())),
        ]);
        for (name, _, value) in client_attributes(fields) {
            let name = if name == "#n" { "name" } else { name };
            if let Some(v) = value {
                item.insert(name.to_string(), v);
            }
        }
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("client"))
            .set_item(Some(item))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_client", resp.consumed_capacity(), CapKind::Write);
        Ok(db::Client {
            id,
            instance_id: instance_id.to_string(),
            fields: fields.clone(),
            archived: false,
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_clients<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Client>>> {
        self.get_records("client", ids).await
    }

    async fn list_clients_by_instance(&self, instance_id: &str) -> db::Result<Vec<db::Client>> {
        query_all("list_clients_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("client"))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    async fn update_client(
        &self,
        id: &str,
        fields: &db::ClientFields,
        archived: bool,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let mut attrs = client_attributes(fields);
        // Omit-optional-attributes house rule: only ever written `true`.
        attrs.push((
            "archived",
            ":archived",
            archived.then_some(AttributeValue::Bool(true)),
        ));
        let (expr, values) = set_remove_expression(attrs, &["updated_at = :updated_at"]);
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("client"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id)")
            .expression_attribute_names("#n", "name")
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()))
            .update_expression(expr);
        for (placeholder, value) in values {
            req = req.expression_attribute_values(placeholder, value);
        }
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| map_update_err(e, format!("Client {id}")))?;
        record_capacity("update_client", resp.consumed_capacity(), CapKind::Write);
        Ok(())
    }

    // ── project ───────────────────────────────────────────────────────────

    async fn create_project(
        &self,
        instance_id: &str,
        fields: &db::ProjectFields,
    ) -> db::Result<db::Project> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let mut item: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), AttributeValue::S(id.clone())),
            (
                "instance_id".to_string(),
                AttributeValue::S(instance_id.to_string()),
            ),
            ("created_at".to_string(), AttributeValue::N(now.to_string())),
            ("updated_at".to_string(), AttributeValue::N(now.to_string())),
        ]);
        for (name, _, value) in project_attributes(fields) {
            let name = match name {
                "#n" => "name",
                "#ref" => "reference",
                other => other,
            };
            if let Some(v) = value {
                item.insert(name.to_string(), v);
            }
        }
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("project"))
            .set_item(Some(item))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_project", resp.consumed_capacity(), CapKind::Write);
        Ok(db::Project {
            id,
            instance_id: instance_id.to_string(),
            client_id: fields.client_id.clone(),
            name: fields.name.clone(),
            reference: fields.reference.clone(),
            default_unit_price_cents: fields.default_unit_price_cents,
            brand_id: fields.brand_id.clone(),
            archived: false,
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_projects<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Project>>> {
        self.get_records("project", ids).await
    }

    async fn list_projects_by_instance(&self, instance_id: &str) -> db::Result<Vec<db::Project>> {
        query_all("list_projects_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("project"))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    async fn update_project(&self, id: &str, change: db::ProjectUpdateShape<'_>) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::ProjectUpdateShape::Fields { fields, archived } => {
                let now = crate::clock::now_sec();
                let mut attrs = project_attributes(fields);
                // Omit-optional-attributes house rule: only ever written `true`.
                attrs.push((
                    "archived",
                    ":archived",
                    archived.then_some(AttributeValue::Bool(true)),
                ));
                let (expr, values) = set_remove_expression(attrs, &["updated_at = :updated_at"]);
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("project"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .expression_attribute_names("#n", "name")
                    // "reference" is a DynamoDB reserved keyword and cannot
                    // appear literally in an update/condition/projection
                    // expression — aliased via #ref like #n above.
                    .expression_attribute_names("#ref", "reference")
                    .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()))
                    .update_expression(expr);
                for (placeholder, value) in values {
                    req = req.expression_attribute_values(placeholder, value);
                }
                let resp = req
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Project {id}")))?;
                record_capacity("update_project", resp.consumed_capacity(), CapKind::Write);
            }
        }
        Ok(())
    }

    // ── billable_item ─────────────────────────────────────────────────────
    //
    // `date` is a DynamoDB reserved word: every expression that names it
    // aliases it as `#d`. (Raw attribute names in an `Item`/`Key`/
    // `ExclusiveStartKey` map are not expressions and need no alias.)

    async fn create_billable_item(
        &self,
        item: &db::NewBillableItem<'_>,
    ) -> db::Result<db::BillableItem> {
        self.ensure_writable()?;
        let (row, record) = billable_item_row(item, None, None);
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("billable_item"))
            .set_item(Some(row))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "create_billable_item",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(record)
    }

    async fn rebill_expense(
        &self,
        expense_id: &str,
        item: &db::NewBillableItem<'_>,
    ) -> db::Result<Option<db::BillableItem>> {
        self.ensure_writable()?;
        let (row, record) = billable_item_row(item, Some(expense_id), None);
        let put_item = Put::builder()
            .table_name(self.table_name("billable_item"))
            .set_item(Some(row))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let update_expense = Update::builder()
            .table_name(self.table_name("expense"))
            .key("id", AttributeValue::S(expense_id.to_string()))
            .update_expression("SET billable_item_id = :item_id")
            .condition_expression("attribute_exists(id) AND attribute_not_exists(billable_item_id)")
            .expression_attribute_values(":item_id", AttributeValue::S(record.id.clone()))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let committed = self
            .transact_write(
                "rebill_expense",
                vec![
                    TransactWriteItem::builder().put(put_item).build(),
                    TransactWriteItem::builder().update(update_expense).build(),
                ],
            )
            .await?;
        Ok(committed.then_some(record))
    }

    async fn get_billable_items<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::BillableItem>>> {
        self.get_records("billable_item", ids).await
    }

    async fn get_billable_items_consistent<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::BillableItem>>> {
        self.get_records_consistent("billable_item", ids).await
    }

    async fn update_billable_item(
        &self,
        id: &str,
        invoice_id: Option<&str>,
        change: db::BillableItemUpdateShape<'_>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let db::BillableItemUpdateShape::Fields {
            date,
            description,
            quantity_hundredths,
            unit_price_cents,
            unit,
            discount,
            gst_free,
        } = change;
        let now = crate::clock::now_sec();
        // Omit-optional-attributes house rule: `gst_free` is only ever
        // written `true`, `kind` only `discount`, and an absent `unit` is
        // `REMOVE`d. `unit` is a reserved word, aliased `#unit`.
        let optional: [(&str, &str, Option<AttributeValue>); 3] = [
            (
                "gst_free",
                ":gst_free",
                gst_free.then_some(AttributeValue::Bool(true)),
            ),
            (
                "#unit",
                ":unit",
                unit.map(|u| AttributeValue::S(u.to_string())),
            ),
            (
                "kind",
                ":kind",
                discount.then(|| AttributeValue::S(BILLABLE_ITEM_KIND_DISCOUNT.to_string())),
            ),
        ];
        let mut update_expr = "SET #d = :date, description = :description, \
             quantity_hundredths = :qty, unit_price_cents = :price, \
             updated_at = :updated_at"
            .to_string();
        let mut removes: Vec<&str> = Vec::new();
        let mut optional_values: Vec<(&str, AttributeValue)> = Vec::new();
        for (attr, placeholder, value) in optional {
            match value {
                Some(v) => {
                    update_expr.push_str(&format!(", {attr} = {placeholder}"));
                    optional_values.push((placeholder, v));
                }
                None => removes.push(attr),
            }
        }
        if !removes.is_empty() {
            update_expr.push_str(" REMOVE ");
            update_expr.push_str(&removes.join(", "));
        }

        let Some(invoice_id) = invoice_id else {
            // Unbilled item: unchanged from before invoices existed — a
            // plain conditional UpdateItem.
            let resp = self
                .client
                .update_item()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(id.to_string()))
                .update_expression(update_expr.clone())
                .condition_expression("attribute_exists(id) AND attribute_not_exists(invoice_id)")
                .expression_attribute_names("#d", "date")
                .expression_attribute_names("#unit", "unit")
                .expression_attribute_values(":date", AttributeValue::S(date.to_string()))
                .expression_attribute_values(
                    ":description",
                    AttributeValue::S(description.to_string()),
                )
                .expression_attribute_values(
                    ":qty",
                    AttributeValue::N(quantity_hundredths.to_string()),
                )
                .expression_attribute_values(
                    ":price",
                    AttributeValue::N(unit_price_cents.to_string()),
                )
                .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()));
            let resp = optional_values
                .iter()
                .fold(resp, |req, (p, v)| {
                    req.expression_attribute_values(*p, v.clone())
                })
                .return_consumed_capacity(ReturnConsumedCapacity::Total)
                .send()
                .await;
            return match resp {
                Ok(r) => {
                    record_capacity(
                        "update_billable_item",
                        r.consumed_capacity(),
                        CapKind::Write,
                    );
                    Ok(true)
                }
                Err(SdkError::ServiceError(ref se))
                    if se.err().is_conditional_check_failed_exception() =>
                {
                    Ok(false)
                }
                Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
            };
        };

        // The item is on a draft invoice (the caller has already rejected a
        // finalized one) — a TransactWriteItems that also bumps the
        // invoice's `version`, conditioned on it still being a draft. See
        // `db::FinanceStore::update_billable_item`'s doc comment.
        let update_item = Update::builder()
            .table_name(self.table_name("billable_item"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression(update_expr)
            .condition_expression("attribute_exists(id) AND invoice_id = :invoice_id")
            .expression_attribute_names("#d", "date")
            .expression_attribute_names("#unit", "unit")
            .expression_attribute_values(":date", AttributeValue::S(date.to_string()))
            .expression_attribute_values(":description", AttributeValue::S(description.to_string()))
            .expression_attribute_values(":qty", AttributeValue::N(quantity_hundredths.to_string()))
            .expression_attribute_values(":price", AttributeValue::N(unit_price_cents.to_string()))
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":invoice_id", AttributeValue::S(invoice_id.to_string()));
        let update_item = optional_values
            .into_iter()
            .fold(update_item, |req, (p, v)| {
                req.expression_attribute_values(p, v)
            })
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET updated_at = :now ADD #v :one")
            .condition_expression("attribute_exists(id) AND #status = :draft")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        self.transact_write(
            "update_billable_item_on_draft_invoice",
            vec![
                TransactWriteItem::builder().update(update_item).build(),
                TransactWriteItem::builder().update(update_invoice).build(),
            ],
        )
        .await
    }

    async fn delete_billable_item(
        &self,
        id: &str,
        source_expense_id: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        if let Some(expense_id) = source_expense_id {
            // A re-billed expense: free the expense up again in the same
            // transaction, so it can never point at an item that's gone.
            let delete_item = Delete::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(id.to_string()))
                .condition_expression(
                    "attribute_exists(id) AND attribute_not_exists(invoice_id) \
                     AND source_expense_id = :expense_id",
                )
                .expression_attribute_values(
                    ":expense_id",
                    AttributeValue::S(expense_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            let update_expense = Update::builder()
                .table_name(self.table_name("expense"))
                .key("id", AttributeValue::S(expense_id.to_string()))
                .update_expression("REMOVE billable_item_id")
                .condition_expression("billable_item_id = :item_id")
                .expression_attribute_values(":item_id", AttributeValue::S(id.to_string()))
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            return self
                .transact_write(
                    "delete_rebilled_item",
                    vec![
                        TransactWriteItem::builder().delete(delete_item).build(),
                        TransactWriteItem::builder().update(update_expense).build(),
                    ],
                )
                .await;
        }
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("billable_item"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression(
                "attribute_exists(id) AND attribute_not_exists(invoice_id) \
                 AND attribute_not_exists(source_expense_id)",
            )
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(
                    "delete_billable_item",
                    r.consumed_capacity(),
                    CapKind::Write,
                );
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn list_billable_items(
        &self,
        scope: db::BillableItemScope<'_>,
        filter: db::BillableItemFilter,
        page: db::ListBillableItemsPage,
    ) -> db::Result<Vec<db::BillableItem>> {
        let fetch_limit = usize::try_from(page.limit).unwrap_or(0);
        if fetch_limit == 0 {
            return Ok(Vec::new());
        }
        let (index_name, key_attr, key_value) = match scope {
            db::BillableItemScope::Instance(id) => ("instance_id-date-index", "instance_id", id),
            db::BillableItemScope::Project(id) => ("project_id-date-index", "project_id", id),
        };
        let filter_expression = match filter {
            db::BillableItemFilter::All => None,
            db::BillableItemFilter::Unbilled => Some("attribute_not_exists(invoice_id)"),
            db::BillableItemFilter::Billed => Some("attribute_exists(invoice_id)"),
        };

        // ExclusiveStartKey on a GSI must carry the table key (`id`) *and*
        // both index keys (the scope's hash attribute + `date`) — the same
        // rule `list_tickets` documents; the scope supplies the hash value,
        // the cursor supplies the rest.
        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> =
            page.after.map(|c| {
                HashMap::from([
                    ("id".to_string(), AttributeValue::S(c.id)),
                    (
                        key_attr.to_string(),
                        AttributeValue::S(key_value.to_string()),
                    ),
                    ("date".to_string(), AttributeValue::S(c.date)),
                ])
            });

        // `Limit` bounds the rows DynamoDB *examines*, and the filter runs
        // after it — a filtered page can come back short (even empty) while
        // matching rows remain further down the index. Keep going until the
        // page is full or the index is exhausted.
        let mut items: Vec<db::BillableItem> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("billable_item"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .scan_index_forward(false)
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            // Unfiltered, `Limit` is exact. Filtered, a small `Limit` would
            // make a sparse filter walk the partition a page-size at a time,
            // so leave it off and let DynamoDB's 1 MB per-query cap bound
            // each round instead.
            match filter_expression {
                Some(f) => builder = builder.filter_expression(f),
                None => builder = builder.limit(page.limit),
            }
            if let Some(esk) = exclusive_start_key.take() {
                builder = builder.set_exclusive_start_key(Some(esk));
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity(
                "list_billable_items",
                resp.consumed_capacity(),
                CapKind::Read,
            );
            items.extend(hydrate_items::<db::BillableItem>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;
            if items.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }
        // A later round can overshoot; the caller's next cursor is built from
        // the last row actually returned, so dropping the surplus loses
        // nothing.
        items.truncate(fetch_limit);
        Ok(items)
    }

    // ── expense ───────────────────────────────────────────────────────────
    //
    // `date` is a DynamoDB reserved word, aliased `#d` as for `billable_item`.

    async fn create_expense(
        &self,
        instance_id: &str,
        fields: &db::ExpenseFields,
        created_by_user_id: &str,
    ) -> db::Result<db::Expense> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let mut req = self
            .client
            .put_item()
            .table_name(self.table_name("expense"))
            .item("id", AttributeValue::S(id.clone()))
            .item("instance_id", AttributeValue::S(instance_id.to_string()))
            .item(
                "created_by_user_id",
                AttributeValue::S(created_by_user_id.to_string()),
            )
            .item("created_at", AttributeValue::N(now.to_string()))
            .item("updated_at", AttributeValue::N(now.to_string()));
        for (attr, value) in expense_attributes(fields) {
            if let Some(value) = value {
                req = req.item(attr, value);
            }
        }
        let resp = req
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_expense", resp.consumed_capacity(), CapKind::Write);
        Ok(db::Expense {
            id,
            instance_id: instance_id.to_string(),
            fields: fields.clone(),
            billable_item_id: None,
            receipts: Vec::new(),
            created_by_user_id: created_by_user_id.to_string(),
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_expenses<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Expense>>> {
        self.get_records("expense", ids).await
    }

    async fn update_expense(&self, id: &str, fields: &db::ExpenseFields) -> db::Result<bool> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let mut sets = vec!["updated_at = :updated_at".to_string()];
        let mut removes: Vec<&str> = Vec::new();
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("expense"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id)")
            .expression_attribute_names("#d", "date")
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()));
        for (attr, value) in expense_attributes(fields) {
            let name = if attr == "date" { "#d" } else { attr };
            match value {
                Some(value) => {
                    sets.push(format!("{name} = :{attr}"));
                    req = req.expression_attribute_values(format!(":{attr}"), value);
                }
                None => removes.push(name),
            }
        }
        let mut update_expr = format!("SET {}", sets.join(", "));
        if !removes.is_empty() {
            update_expr.push_str(" REMOVE ");
            update_expr.push_str(&removes.join(", "));
        }
        let resp = req
            .update_expression(update_expr)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity("update_expense", r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn delete_expense(&self, id: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("expense"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id) AND attribute_not_exists(billable_item_id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity("delete_expense", r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn set_expense_receipts(
        &self,
        id: &str,
        expected: &[db::ExpenseReceipt],
        receipts: &[db::ExpenseReceipt],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let to_json = |list: &[db::ExpenseReceipt]| -> db::Result<Option<String>> {
            if list.is_empty() {
                return Ok(None);
            }
            serde_json::to_string(list)
                .map(Some)
                .map_err(|e| db::Error::Infrastructure(format!("serializing receipts: {e}")))
        };
        let now = crate::clock::now_sec();
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("expense"))
            .key("id", AttributeValue::S(id.to_string()))
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()));
        // Compared as strings, as in `set_brands`.
        req = match to_json(expected)? {
            Some(old) => req
                .condition_expression("attribute_exists(id) AND receipts = :old")
                .expression_attribute_values(":old", AttributeValue::S(old)),
            None => {
                req.condition_expression("attribute_exists(id) AND attribute_not_exists(receipts)")
            }
        };
        req = match to_json(receipts)? {
            Some(new) => req
                .update_expression("SET receipts = :new, updated_at = :updated_at")
                .expression_attribute_values(":new", AttributeValue::S(new)),
            None => req.update_expression("SET updated_at = :updated_at REMOVE receipts"),
        };
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_expense_receipts", resp)
    }

    async fn list_expenses_in_range(
        &self,
        instance_id: &str,
        from: &str,
        to: &str,
    ) -> db::Result<Vec<db::Expense>> {
        query_all("list_expenses_in_range", || {
            self.client
                .query()
                .table_name(self.table_name("expense"))
                .index_name("instance_id-date-index")
                .key_condition_expression("instance_id = :instance_id AND #d BETWEEN :from AND :to")
                .expression_attribute_names("#d", "date")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
                .expression_attribute_values(":from", AttributeValue::S(from.to_string()))
                .expression_attribute_values(":to", AttributeValue::S(to.to_string()))
        })
        .await
    }

    async fn list_all_expenses_by_project(&self, project_id: &str) -> db::Result<Vec<db::Expense>> {
        query_all("list_all_expenses_by_project", || {
            self.client
                .query()
                .table_name(self.table_name("expense"))
                .index_name("project_id-date-index")
                .key_condition_expression("project_id = :project_id")
                .expression_attribute_values(
                    ":project_id",
                    AttributeValue::S(project_id.to_string()),
                )
        })
        .await
    }

    async fn list_expenses(
        &self,
        scope: db::ExpenseScope<'_>,
        category: Option<db::ExpenseCategory>,
        brand: Option<db::BrandFilter<'_>>,
        page: db::ListExpensesPage,
    ) -> db::Result<Vec<db::Expense>> {
        let fetch_limit = usize::try_from(page.limit).unwrap_or(0);
        if fetch_limit == 0 {
            return Ok(Vec::new());
        }
        let (index_name, key_attr, key_value) = match scope {
            db::ExpenseScope::Instance(id) => ("instance_id-date-index", "instance_id", id),
            db::ExpenseScope::Project(id) => ("project_id-date-index", "project_id", id),
        };
        // Same ExclusiveStartKey shape as `list_billable_items`: table key,
        // GSI hash key (from the scope), GSI sort key (from the cursor).
        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> =
            page.after.map(|c| {
                HashMap::from([
                    ("id".to_string(), AttributeValue::S(c.id)),
                    (
                        key_attr.to_string(),
                        AttributeValue::S(key_value.to_string()),
                    ),
                    ("date".to_string(), AttributeValue::S(c.date)),
                ])
            });

        // `Limit` runs before the filter — keep going until the page is full
        // or the index is exhausted, exactly as `list_billable_items` does.
        let mut expenses: Vec<db::Expense> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("expense"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .scan_index_forward(false)
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            let (filter, brand_value) =
                and_brand_filter(category.map(|_| "category = :category"), brand);
            if let Some(c) = category {
                builder = builder.expression_attribute_values(
                    ":category",
                    AttributeValue::S(c.as_str().to_string()),
                );
            }
            if let Some(v) = brand_value {
                builder = builder.expression_attribute_values(":brand_id", v);
            }
            match filter {
                Some(f) => builder = builder.filter_expression(f),
                None => builder = builder.limit(page.limit),
            }
            if let Some(esk) = exclusive_start_key.take() {
                builder = builder.set_exclusive_start_key(Some(esk));
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity("list_expenses", resp.consumed_capacity(), CapKind::Read);
            expenses.extend(hydrate_items::<db::Expense>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;
            if expenses.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }
        expenses.truncate(fetch_limit);
        Ok(expenses)
    }

    async fn sum_vehicle_km_tenths(
        &self,
        instance_id: &str,
        user_id: &str,
        from: &str,
        to: &str,
    ) -> db::Result<i64> {
        let mut total: i64 = 0;
        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> = None;
        loop {
            let resp = self
                .client
                .query()
                .table_name(self.table_name("expense"))
                .index_name("instance_id-date-index")
                .key_condition_expression("instance_id = :instance_id AND #d BETWEEN :from AND :to")
                .filter_expression("category = :category AND created_by_user_id = :user_id")
                .expression_attribute_names("#d", "date")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
                .expression_attribute_values(":from", AttributeValue::S(from.to_string()))
                .expression_attribute_values(":to", AttributeValue::S(to.to_string()))
                .expression_attribute_values(
                    ":category",
                    AttributeValue::S(db::ExpenseCategory::VehicleKm.as_str().to_string()),
                )
                .expression_attribute_values(":user_id", AttributeValue::S(user_id.to_string()))
                .projection_expression("distance_tenths_km")
                .set_exclusive_start_key(exclusive_start_key.take())
                .return_consumed_capacity(ReturnConsumedCapacity::Total)
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity(
                "sum_vehicle_km_tenths",
                resp.consumed_capacity(),
                CapKind::Read,
            );
            for raw in resp.items.unwrap_or_default() {
                let tenths = Item(raw)
                    .i64_field("distance_tenths_km")
                    .map_err(|e| db::Error::Hydration(e.to_string()))?
                    .unwrap_or(0);
                total = total.saturating_add(tenths);
            }
            exclusive_start_key = resp.last_evaluated_key;
            if exclusive_start_key.is_none() {
                break;
            }
        }
        Ok(total)
    }

    // ── invoice ───────────────────────────────────────────────────────────
    //
    // `status`, `number`, `version`, and `snapshot` are DynamoDB reserved words: every
    // expression that names one aliases it (`#status`, `#num`, `#v`, `#snap`).

    async fn get_invoices<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Invoice>>> {
        self.get_records("invoice", ids).await
    }

    async fn get_invoice_consistent(&self, id: &str) -> db::Result<Option<db::Invoice>> {
        self.get_record_consistent("get_invoice_consistent", "invoice", id)
            .await
    }

    async fn create_invoice(
        &self,
        invoice: &db::NewInvoice<'_>,
    ) -> db::Result<Option<db::Invoice>> {
        self.ensure_writable()?;
        let db::NewInvoice {
            instance_id,
            project_id,
            item_ids,
            new_items,
            created_by_user_id,
            brand_id,
            reference,
            notes,
        } = *invoice;
        let id = new_id();
        let now = crate::clock::now_sec();
        let list_key = db::draft_list_key(now);
        let (new_item_puts, new_records) =
            new_invoice_item_puts(&self.table_name("billable_item"), &id, new_items)?;
        let all_item_ids: Vec<String> = item_ids
            .iter()
            .cloned()
            .chain(new_records.iter().map(|r| r.id.clone()))
            .collect();

        let mut invoice_item: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), AttributeValue::S(id.clone())),
            (
                "instance_id".to_string(),
                AttributeValue::S(instance_id.to_string()),
            ),
            (
                "project_id".to_string(),
                AttributeValue::S(project_id.to_string()),
            ),
            ("status".to_string(), AttributeValue::S("draft".to_string())),
            ("version".to_string(), AttributeValue::N("1".to_string())),
            (
                "created_by_user_id".to_string(),
                AttributeValue::S(created_by_user_id.to_string()),
            ),
            ("created_at".to_string(), AttributeValue::N(now.to_string())),
            ("updated_at".to_string(), AttributeValue::N(now.to_string())),
            ("list_key".to_string(), AttributeValue::S(list_key.clone())),
        ]);
        if !all_item_ids.is_empty() {
            invoice_item.insert(
                "item_ids".to_string(),
                AttributeValue::Ss(all_item_ids.clone()),
            );
        }
        for (attr, value) in [
            ("brand_id", brand_id),
            ("reference", reference),
            ("notes", notes),
        ] {
            if let Some(v) = value {
                invoice_item.insert(attr.to_string(), AttributeValue::S(v.to_string()));
            }
        }
        let put_invoice = Put::builder()
            .table_name(self.table_name("invoice"))
            .set_item(Some(invoice_item))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let mut transact_items = vec![TransactWriteItem::builder().put(put_invoice).build()];
        for item_id in item_ids {
            let update = Update::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(item_id.clone()))
                .update_expression("SET invoice_id = :invoice_id")
                .condition_expression(
                    "attribute_exists(id) AND attribute_not_exists(invoice_id) AND project_id = :project_id",
                )
                .expression_attribute_values(":invoice_id", AttributeValue::S(id.clone()))
                .expression_attribute_values(
                    ":project_id",
                    AttributeValue::S(project_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            transact_items.push(TransactWriteItem::builder().update(update).build());
        }
        transact_items.extend(new_item_puts);

        let committed = self
            .transact_write("create_invoice", transact_items)
            .await?;
        if !committed {
            return Ok(None);
        }
        Ok(Some(db::Invoice {
            id,
            instance_id: instance_id.to_string(),
            project_id: project_id.to_string(),
            status: db::InvoiceStatus::Draft,
            version: 1,
            item_ids: all_item_ids,
            created_by_user_id: created_by_user_id.to_string(),
            created_at: now,
            updated_at: now,
            list_key,
            reference: reference.map(str::to_string),
            notes: notes.map(str::to_string),
            number: None,
            display_number: None,
            issue_date: None,
            snapshot: None,
            total_cents: None,
            finalized_at: None,
            finalized_by_user_id: None,
            settled_date: None,
            pdf_s3_key: None,
            due_date: None,
            gst_cents: None,
            payments: Vec::new(),
            credited_cents: 0,
            credited_gst_cents: 0,
            sent_at: None,
            sent_to: Vec::new(),
            brand_id: brand_id.map(str::to_string),
        }))
    }

    async fn update_invoice_details(
        &self,
        invoice_id: &str,
        expected_version: u64,
        reference: Option<&str>,
        notes: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let (expr, values) = set_remove_expression(
            vec![
                (
                    "#ref",
                    ":reference",
                    reference.map(|v| AttributeValue::S(v.to_string())),
                ),
                (
                    "notes",
                    ":notes",
                    notes.map(|v| AttributeValue::S(v.to_string())),
                ),
            ],
            &["updated_at = :now"],
        );
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression(format!("{expr} ADD #v :one"))
            .condition_expression(
                "attribute_exists(id) AND #status = :draft AND #v = :expected_version",
            )
            .expression_attribute_names("#ref", "reference")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            );
        for (placeholder, value) in values {
            req = req.expression_attribute_values(placeholder, value);
        }
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("update_invoice_details", resp)
    }

    async fn add_invoice_items(
        &self,
        invoice_id: &str,
        project_id: &str,
        item_ids: &[String],
        new_items: &[db::NewBillableItem<'_>],
        expected_version: u64,
    ) -> db::Result<Option<Vec<db::BillableItem>>> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let (new_item_puts, new_records) =
            new_invoice_item_puts(&self.table_name("billable_item"), invoice_id, new_items)?;
        let all_item_ids: Vec<String> = item_ids
            .iter()
            .cloned()
            .chain(new_records.iter().map(|r| r.id.clone()))
            .collect();
        let update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET updated_at = :now ADD item_ids :ids, #v :one")
            .condition_expression("#status = :draft AND #v = :expected_version")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":ids", AttributeValue::Ss(all_item_ids))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let mut transact_items = vec![TransactWriteItem::builder().update(update_invoice).build()];
        for item_id in item_ids {
            let update = Update::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(item_id.clone()))
                .update_expression("SET invoice_id = :invoice_id")
                .condition_expression(
                    "attribute_exists(id) AND attribute_not_exists(invoice_id) AND project_id = :project_id",
                )
                .expression_attribute_values(
                    ":invoice_id",
                    AttributeValue::S(invoice_id.to_string()),
                )
                .expression_attribute_values(
                    ":project_id",
                    AttributeValue::S(project_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            transact_items.push(TransactWriteItem::builder().update(update).build());
        }
        transact_items.extend(new_item_puts);
        let committed = self
            .transact_write("add_invoice_items", transact_items)
            .await?;
        Ok(committed.then_some(new_records))
    }

    async fn remove_invoice_items(
        &self,
        invoice_id: &str,
        item_ids: &[String],
        expected_version: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET updated_at = :now ADD #v :one DELETE item_ids :ids")
            .condition_expression("#status = :draft AND #v = :expected_version")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":ids", AttributeValue::Ss(item_ids.to_vec()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let mut transact_items = vec![TransactWriteItem::builder().update(update_invoice).build()];
        for item_id in item_ids {
            let update = Update::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(item_id.clone()))
                .update_expression("REMOVE invoice_id")
                .condition_expression("attribute_exists(id) AND invoice_id = :invoice_id")
                .expression_attribute_values(
                    ":invoice_id",
                    AttributeValue::S(invoice_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            transact_items.push(TransactWriteItem::builder().update(update).build());
        }
        self.transact_write("remove_invoice_items", transact_items)
            .await
    }

    async fn delete_invoice(
        &self,
        invoice_id: &str,
        item_ids: &[String],
        expected_version: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let delete_invoice = Delete::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .condition_expression("#status = :draft AND #v = :expected_version")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let mut transact_items = vec![TransactWriteItem::builder().delete(delete_invoice).build()];
        for item_id in item_ids {
            let update = Update::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(item_id.clone()))
                .update_expression("REMOVE invoice_id")
                .condition_expression("attribute_exists(id) AND invoice_id = :invoice_id")
                .expression_attribute_values(
                    ":invoice_id",
                    AttributeValue::S(invoice_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            transact_items.push(TransactWriteItem::builder().update(update).build());
        }
        self.transact_write("delete_invoice", transact_items).await
    }

    async fn finalize_invoice(
        &self,
        instance_id: &str,
        invoice_id: &str,
        expected_version: u64,
        f: &db::FinalizeInvoice<'_>,
    ) -> db::Result<bool> {
        let now = crate::clock::now_sec();
        // The brand is stamped again here, from the project as it stands at
        // finalization, so a finalized invoice's brand matches its snapshot.
        let (brand_set, brand_remove) = match f.brand_id {
            Some(_) => (", brand_id = :brand_id", ""),
            None => ("", " REMOVE brand_id"),
        };
        let mut update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression(format!(
                "SET #status = :finalized, #num = :number, display_number = :display_number, \
                 list_key = :list_key, issue_date = :issue_date, \
                 due_date = :due_date, #snap = :snapshot, total_cents = :total_cents, \
                 gst_cents = :gst_cents, finalized_at = :now, \
                 finalized_by_user_id = :finalized_by, updated_at = :now{brand_set} \
                 ADD #v :one{brand_remove}",
            ))
            .condition_expression(
                "attribute_exists(id) AND #status = :draft AND #v = :expected_version",
            )
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#num", "number")
            .expression_attribute_names("#v", "version")
            // `snapshot` is a DynamoDB reserved word too.
            .expression_attribute_names("#snap", "snapshot")
            .expression_attribute_values(":finalized", AttributeValue::S("finalized".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .expression_attribute_values(":number", AttributeValue::N(f.number.to_string()))
            .expression_attribute_values(
                ":display_number",
                AttributeValue::S(f.display_number.to_string()),
            )
            .expression_attribute_values(
                ":list_key",
                AttributeValue::S(db::issued_list_key(f.issue_date, f.number)),
            )
            .expression_attribute_values(":issue_date", AttributeValue::S(f.issue_date.to_string()))
            .expression_attribute_values(":due_date", AttributeValue::S(f.due_date.to_string()))
            .expression_attribute_values(
                ":snapshot",
                AttributeValue::S(f.snapshot_json.to_string()),
            )
            .expression_attribute_values(
                ":total_cents",
                AttributeValue::N(f.total_cents.to_string()),
            )
            .expression_attribute_values(":gst_cents", AttributeValue::N(f.gst_cents.to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(
                ":finalized_by",
                AttributeValue::S(f.finalized_by_user_id.to_string()),
            );
        if let Some(b) = f.brand_id {
            update_invoice = update_invoice
                .expression_attribute_values(":brand_id", AttributeValue::S(b.to_string()));
        }
        let update_invoice = update_invoice
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        // An `Update`, not a `Put`, creating the row: the counter table's IAM
        // grant is `UpdateItem`, and a transaction authorises each item by its
        // own single-item action.
        let reserve_number = Update::builder()
            .table_name(self.table_name("counter"))
            .key(
                "id",
                AttributeValue::S(db::invoice_number_reservation_id(instance_id, f.number)),
            )
            .update_expression("SET invoice_id = :invoice_id, created_at = :now")
            .condition_expression("attribute_not_exists(id)")
            .expression_attribute_values(":invoice_id", AttributeValue::S(invoice_id.to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        self.transact_write(
            "finalize_invoice",
            vec![
                TransactWriteItem::builder().update(update_invoice).build(),
                TransactWriteItem::builder().update(reserve_number).build(),
            ],
        )
        .await
    }

    async fn set_invoice_payments(
        &self,
        invoice_id: &str,
        expected_version: u64,
        payments: &[db::InvoicePayment],
        settled_date: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let payments_json = if payments.is_empty() {
            None
        } else {
            Some(
                serde_json::to_string(payments)
                    .map_err(|e| db::Error::Infrastructure(format!("serializing payments: {e}")))?,
            )
        };
        let (expr, values) = set_remove_expression(
            vec![
                (
                    "payments",
                    ":payments",
                    payments_json.map(AttributeValue::S),
                ),
                (
                    "settled_date",
                    ":settled_date",
                    settled_date.map(|d| AttributeValue::S(d.to_string())),
                ),
            ],
            &["updated_at = :now"],
        );
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression(format!("{expr} ADD #v :one"))
            .condition_expression(
                "attribute_exists(id) AND #status = :finalized AND #v = :expected_version",
            )
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":finalized", AttributeValue::S("finalized".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()));
        for (placeholder, value) in values {
            req = req.expression_attribute_values(placeholder, value);
        }
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_invoice_payments", resp)
    }

    async fn set_invoice_sent(
        &self,
        invoice_id: &str,
        sent_at: u64,
        to: &[String],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET sent_at = :sent_at, sent_to = :sent_to")
            .condition_expression("attribute_exists(id) AND #status = :finalized")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":finalized", AttributeValue::S("finalized".to_string()))
            .expression_attribute_values(":sent_at", AttributeValue::N(sent_at.to_string()))
            .expression_attribute_values(":sent_to", AttributeValue::Ss(to.to_vec()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_invoice_sent", resp)
    }

    async fn list_all_finalized_invoices(
        &self,
        scope: db::InvoiceScope<'_>,
    ) -> db::Result<Vec<db::Invoice>> {
        let (index_name, key_attr, key_value) = match scope {
            db::InvoiceScope::Instance(id) => ("instance_id-list_key-index", "instance_id", id),
            db::InvoiceScope::Project(id) => ("project_id-list_key-index", "project_id", id),
        };
        query_all("list_all_finalized_invoices", || {
            self.client
                .query()
                .table_name(self.table_name("invoice"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .filter_expression("#status = :finalized")
                .expression_attribute_names("#status", "status")
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .expression_attribute_values(
                    ":finalized",
                    AttributeValue::S("finalized".to_string()),
                )
        })
        .await
    }

    async fn set_invoice_pdf_key(&self, invoice_id: &str, key: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET pdf_s3_key = :key")
            .condition_expression("attribute_exists(id) AND #status = :finalized")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":key", AttributeValue::S(key.to_string()))
            .expression_attribute_values(":finalized", AttributeValue::S("finalized".to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity("set_invoice_pdf_key", r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn set_draft_invoice_brand(
        &self,
        invoice_id: &str,
        brand_id: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let mut builder = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .condition_expression("attribute_exists(id) AND #status = :draft")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":now",
                AttributeValue::N(crate::clock::now_sec().to_string()),
            );
        builder = match brand_id {
            Some(b) => builder
                .update_expression("SET brand_id = :brand_id, updated_at = :now")
                .expression_attribute_values(":brand_id", AttributeValue::S(b.to_string())),
            None => builder.update_expression("SET updated_at = :now REMOVE brand_id"),
        };
        let resp = builder
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(
                    "set_draft_invoice_brand",
                    r.consumed_capacity(),
                    CapKind::Write,
                );
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn increment_invoice_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.increment_counter(instance_id, "last_invoice_number")
            .await
    }

    async fn get_invoice_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.get_counter(instance_id, "last_invoice_number").await
    }

    async fn set_last_invoice_number(&self, instance_id: &str, new_value: u64) -> db::Result<bool> {
        self.raise_counter(instance_id, "last_invoice_number", new_value)
            .await
    }

    async fn invoice_number_used(&self, instance_id: &str, number: u32) -> db::Result<bool> {
        self.counter_row_exists(&db::invoice_number_reservation_id(instance_id, number))
            .await
    }

    async fn list_invoices(
        &self,
        scope: db::InvoiceScope<'_>,
        filter: db::InvoiceListFilter,
        brand: Option<db::BrandFilter<'_>>,
        page: db::ListInvoicesPage,
    ) -> db::Result<Vec<db::Invoice>> {
        let fetch_limit = usize::try_from(page.limit).unwrap_or(0);
        if fetch_limit == 0 {
            return Ok(Vec::new());
        }
        let (index_name, key_attr, key_value) = match scope {
            db::InvoiceScope::Instance(id) => ("instance_id-list_key-index", "instance_id", id),
            db::InvoiceScope::Project(id) => ("project_id-list_key-index", "project_id", id),
        };
        let filter_expression = match filter {
            db::InvoiceListFilter::All => None,
            db::InvoiceListFilter::Draft => Some("#status = :status_value"),
            db::InvoiceListFilter::Unpaid => {
                Some("#status = :status_value AND attribute_not_exists(settled_date)")
            }
            db::InvoiceListFilter::Paid => {
                Some("#status = :status_value AND attribute_exists(settled_date)")
            }
            db::InvoiceListFilter::Overdue { .. } => Some(
                "#status = :status_value AND attribute_not_exists(settled_date) \
                 AND due_date < :today",
            ),
        };
        let status_value = match filter {
            db::InvoiceListFilter::All => None,
            db::InvoiceListFilter::Draft => Some("draft"),
            db::InvoiceListFilter::Unpaid
            | db::InvoiceListFilter::Paid
            | db::InvoiceListFilter::Overdue { .. } => Some("finalized"),
        };
        let today = match &filter {
            db::InvoiceListFilter::Overdue { today } => Some(today.clone()),
            _ => None,
        };

        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> =
            page.after.map(|c| {
                HashMap::from([
                    ("id".to_string(), AttributeValue::S(c.id)),
                    (
                        key_attr.to_string(),
                        AttributeValue::S(key_value.to_string()),
                    ),
                    ("list_key".to_string(), AttributeValue::S(c.list_key)),
                ])
            });

        let mut items: Vec<db::Invoice> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("invoice"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .scan_index_forward(false)
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            let (filter, brand_value) = and_brand_filter(filter_expression, brand);
            if let Some(v) = brand_value {
                builder = builder.expression_attribute_values(":brand_id", v);
            }
            match filter {
                Some(f) => {
                    builder = builder.filter_expression(f);
                    if filter_expression.is_some() {
                        builder = builder.expression_attribute_names("#status", "status");
                    }
                    if let Some(v) = status_value {
                        builder = builder.expression_attribute_values(
                            ":status_value",
                            AttributeValue::S(v.to_string()),
                        );
                    }
                    if let Some(today) = &today {
                        builder = builder.expression_attribute_values(
                            ":today",
                            AttributeValue::S(today.clone()),
                        );
                    }
                }
                None => builder = builder.limit(page.limit),
            }
            if let Some(esk) = exclusive_start_key.take() {
                builder = builder.set_exclusive_start_key(Some(esk));
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity("list_invoices", resp.consumed_capacity(), CapKind::Read);
            items.extend(hydrate_items::<db::Invoice>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;
            if items.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }
        items.truncate(fetch_limit);
        Ok(items)
    }

    // ── credit_note ───────────────────────────────────────────────────────

    async fn create_credit_note(
        &self,
        note: &db::CreditNote,
        invoice_expected_version: u64,
        settled_date: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let s = |v: &str| AttributeValue::S(v.to_string());
        let n = |v: i64| AttributeValue::N(v.to_string());
        let mut row: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), s(&note.id)),
            ("instance_id".to_string(), s(&note.instance_id)),
            ("invoice_id".to_string(), s(&note.invoice_id)),
            ("project_id".to_string(), s(&note.project_id)),
            ("number".to_string(), n(i64::from(note.number))),
            ("display_number".to_string(), s(&note.display_number)),
            ("issue_date".to_string(), s(&note.issue_date)),
            ("list_key".to_string(), s(&note.list_key)),
            ("reason".to_string(), s(&note.reason)),
            ("snapshot".to_string(), s(&note.snapshot)),
            ("subtotal_cents".to_string(), n(note.subtotal_cents)),
            ("gst_cents".to_string(), n(note.gst_cents)),
            ("total_cents".to_string(), n(note.total_cents)),
            (
                "created_by_user_id".to_string(),
                s(&note.created_by_user_id),
            ),
            ("created_at".to_string(), n(note.created_at as i64)),
        ]);
        if let Some(b) = &note.brand_id {
            row.insert("brand_id".to_string(), s(b));
        }
        let put_note = Put::builder()
            .table_name(self.table_name("credit_note"))
            .set_item(Some(row))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let mut update_expr = String::from("SET updated_at = :now");
        if settled_date.is_some() {
            update_expr.push_str(", settled_date = :settled_date");
        }
        update_expr.push_str(" ADD credited_cents :total, credited_gst_cents :gst, #v :one");
        let mut update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(note.invoice_id.clone()))
            .update_expression(update_expr)
            .condition_expression(
                "attribute_exists(id) AND #status = :finalized AND #v = :expected_version",
            )
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":finalized", s("finalized"))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(invoice_expected_version.to_string()),
            )
            .expression_attribute_values(":now", n(note.created_at as i64))
            .expression_attribute_values(":total", n(note.total_cents))
            .expression_attribute_values(":gst", n(note.gst_cents))
            .expression_attribute_values(":one", n(1));
        if let Some(d) = settled_date {
            update_invoice = update_invoice.expression_attribute_values(":settled_date", s(d));
        }
        let update_invoice = update_invoice
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        // An `Update` creating the row, as `finalize_invoice` reserves its
        // number.
        let reserve_number = Update::builder()
            .table_name(self.table_name("counter"))
            .key(
                "id",
                s(&db::credit_note_number_reservation_id(
                    &note.instance_id,
                    note.number,
                )),
            )
            .update_expression("SET credit_note_id = :credit_note_id, created_at = :now")
            .condition_expression("attribute_not_exists(id)")
            .expression_attribute_values(":credit_note_id", s(&note.id))
            .expression_attribute_values(":now", n(note.created_at as i64))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        self.transact_write(
            "create_credit_note",
            vec![
                TransactWriteItem::builder().put(put_note).build(),
                TransactWriteItem::builder().update(update_invoice).build(),
                TransactWriteItem::builder().update(reserve_number).build(),
            ],
        )
        .await
    }

    async fn get_credit_notes<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::CreditNote>>> {
        self.get_records("credit_note", ids).await
    }

    async fn get_credit_note_consistent(&self, id: &str) -> db::Result<Option<db::CreditNote>> {
        self.get_record_consistent("get_credit_note_consistent", "credit_note", id)
            .await
    }

    async fn list_credit_notes(
        &self,
        scope: db::CreditNoteScope<'_>,
        brand: Option<db::BrandFilter<'_>>,
        page: db::ListCreditNotesPage,
    ) -> db::Result<Vec<db::CreditNote>> {
        let fetch_limit = usize::try_from(page.limit).unwrap_or(0);
        if fetch_limit == 0 {
            return Ok(Vec::new());
        }
        let (index_name, key_attr, key_value) = credit_note_index(scope);
        let mut exclusive_start_key = page.after.map(|c| {
            HashMap::from([
                ("id".to_string(), AttributeValue::S(c.id)),
                (
                    key_attr.to_string(),
                    AttributeValue::S(key_value.to_string()),
                ),
                ("list_key".to_string(), AttributeValue::S(c.list_key)),
            ])
        });
        // With a brand filter, `Limit` runs before it — keep going until the
        // page is full or the index is exhausted, as `list_invoices` does.
        let mut notes: Vec<db::CreditNote> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("credit_note"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .scan_index_forward(false)
                .set_exclusive_start_key(exclusive_start_key.take())
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            match brand {
                Some(b) => {
                    let (clause, value) = brand_filter_clause(b);
                    builder = builder.filter_expression(clause);
                    if let Some(v) = value {
                        builder = builder.expression_attribute_values(":brand_id", v);
                    }
                }
                None => builder = builder.limit(page.limit),
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity("list_credit_notes", resp.consumed_capacity(), CapKind::Read);
            notes.extend(hydrate_items::<db::CreditNote>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;
            if notes.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }
        notes.truncate(fetch_limit);
        Ok(notes)
    }

    async fn list_all_credit_notes(
        &self,
        scope: db::CreditNoteScope<'_>,
    ) -> db::Result<Vec<db::CreditNote>> {
        let (index_name, key_attr, key_value) = credit_note_index(scope);
        query_all("list_all_credit_notes", || {
            self.client
                .query()
                .table_name(self.table_name("credit_note"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
        })
        .await
    }

    async fn increment_credit_note_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.increment_counter(instance_id, "last_credit_note_number")
            .await
    }

    async fn get_credit_note_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.get_counter(instance_id, "last_credit_note_number")
            .await
    }

    async fn set_last_credit_note_number(
        &self,
        instance_id: &str,
        new_value: u64,
    ) -> db::Result<bool> {
        self.raise_counter(instance_id, "last_credit_note_number", new_value)
            .await
    }

    async fn credit_note_number_used(&self, instance_id: &str, number: u32) -> db::Result<bool> {
        self.counter_row_exists(&db::credit_note_number_reservation_id(instance_id, number))
            .await
    }

    async fn set_credit_note_pdf_key(&self, id: &str, key: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("credit_note"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression("SET pdf_s3_key = :key")
            .condition_expression("attribute_exists(id)")
            .expression_attribute_values(":key", AttributeValue::S(key.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_credit_note_pdf_key", resp)
    }

    async fn set_credit_note_sent(
        &self,
        id: &str,
        sent_at: u64,
        to: &[String],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("credit_note"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression("SET sent_at = :sent_at, sent_to = :sent_to")
            .condition_expression("attribute_exists(id)")
            .expression_attribute_values(":sent_at", AttributeValue::N(sent_at.to_string()))
            .expression_attribute_values(":sent_to", AttributeValue::Ss(to.to_vec()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_credit_note_sent", resp)
    }

    // ── brand ─────────────────────────────────────────────────────────────

    async fn set_brands(
        &self,
        instance_id: &str,
        previous: &[db::Brand],
        brands: &[db::Brand],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let to_json = |list: &[db::Brand]| -> db::Result<Option<String>> {
            if list.is_empty() {
                return Ok(None);
            }
            serde_json::to_string(list)
                .map(Some)
                .map_err(|e| db::Error::Infrastructure(format!("serializing brands: {e}")))
        };
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("instance"))
            .key("id", AttributeValue::S(instance_id.to_string()));
        // Compared as strings, as in `set_broadcast_senders`.
        req = match to_json(previous)? {
            Some(old) => req
                .condition_expression("attribute_exists(id) AND brands = :old")
                .expression_attribute_values(":old", AttributeValue::S(old)),
            None => {
                req.condition_expression("attribute_exists(id) AND attribute_not_exists(brands)")
            }
        };
        req = match to_json(brands)? {
            Some(new) => req
                .update_expression("SET brands = :new")
                .expression_attribute_values(":new", AttributeValue::S(new)),
            None => req.update_expression("REMOVE brands"),
        };
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_brands", resp)
    }
}
