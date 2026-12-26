//! Expenses: what the business spends, their receipts, and re-billing them.
//!
//! **Receipts** take two tools around an upload the agent makes itself:
//! `create_expense_receipt_upload` returns a short-lived presigned PUT (the
//! same one the web app uses), the agent PUTs the file there with the
//! `Content-Type` it named, and `attach_expense_receipt` attaches the key. The
//! tools accept only [`ReceiptType`]s (checked again on attach); the service
//! checks the upload exists, is at most 20 MB, and belongs to that expense.
//! Detaching and downloading stay in the web app.

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::finance::service::expenses::{self, ExpenseInput, ListExpensesInput, RebillInput};
use crate::finance::service::{items, projects};
use crate::finance::vehicle;
use crate::mcp::args::{Choice, Decimal, Flat, Paging, choice_args, tool_args};
use crate::mcp::typed::{Tool, ToolApp, listing, listing_schema, split_page, wrap};

use super::items::{InvoiceStatuses, invoice_statuses, item_schema, status};
use super::linked::{BrandRef, brand_ref, instance_of};
use super::{BRAND_FILTER, ById, deleted_schema};

/// How long `create_expense_receipt_upload`'s URL lasts.
const UPLOAD_EXPIRY_SECS: u64 = crate::storage::PRESIGN_EXPIRY.as_secs();

const WRITE_DESCRIPTION: &str = "Record an expense in a FINANCE instance, \
     optionally against one of its projects. Two shapes, chosen by `category`: a PURCHASE \
     (every category except VEHICLE_KM) needs `supplier` and `amountCents` (GST-inclusive — \
     what was paid) plus optional `gstCents` (the GST included; omit for a GST-free \
     purchase), `businessUsePercent` (1-100, default 100: the share that was for the \
     business — the GST report counts only that share) and `gstNotClaimable` (GST was paid \
     but can't be claimed back: entertainment, or bought before GST registration); a \
     VEHICLE_KM trip needs `distanceKm` and a `description` of its business \
     purpose, and must not have supplier/amount/GST/business use — its amount is distance x the ATO \
     cents-per-km rate for the trip date's financial year, looked up for you. A car claimed \
     by cents per km can't also claim its fuel (VEHICLE_FUEL). Each category reports under one \
     line of the ATO business schedule (`taxLabel`): MATERIALS is cost of sales (stock and \
     materials that go into what's sold), SUBCONTRACTORS contractors, LEASE/RENT/INTEREST/\
     REPAIRS_MAINTENANCE their own lines, VEHICLE_FUEL/VEHICLE_KM motor vehicle, and the \
     rest all other expenses. Expenses are never \
     invoiced; one on a project can be passed on to the client with `rebill_expense`. \
     Sends no email.";

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_expenses",
            "List expenses",
            "List expenses (money the business spent, and cents-per-km vehicle \
             trips) in a FINANCE instance, newest first, optionally for one project and/or \
             one `category`. Results are paged: pass `endCursor` as `after` for the next page.",
            list_expenses,
        )
        .returns(|| listing_schema("expenses", expense_schema())),
        Tool::write(
            "create_expense",
            "Create expense",
            WRITE_DESCRIPTION,
            create_expense,
        )
        .returns(|| wrap("expense", expense_schema())),
        Tool::write(
            "update_expense",
            "Update expense",
            format!(
                "Replace an expense (a full replace: pass every field it should keep — an \
                 omitted projectId, gstCents or description is cleared, and an omitted brandId \
                 means the default brand). {WRITE_DESCRIPTION}"
            ),
            update_expense,
        )
        .returns(|| wrap("expense", expense_schema()))
        .idempotent(true),
        Tool::write(
            "delete_expense",
            "Delete expense",
            "Permanently delete an expense. Refused while it is re-billed (delete \
             its billable item first).",
            delete_expense,
        )
        .returns(deleted_schema)
        .destructive(true)
        .idempotent(true),
        Tool::write(
            "create_expense_receipt_upload",
            "Start a receipt upload",
            format!(
                "Step 1 of attaching a receipt file to an expense in a FINANCE instance. \
                 Returns `uploadUrl`, a presigned URL that EXPIRES IN {} MINUTES, and the \
                 `key` to pass to attach_expense_receipt. Upload the file yourself with an \
                 HTTP PUT to `uploadUrl`: the raw file bytes as the body and a `Content-Type` \
                 header exactly equal to the `contentType` you gave here (the URL is signed \
                 for it, so a different header is rejected). Then call attach_expense_receipt \
                 (step 2) — an upload isn't on the expense until it's attached. `contentType` \
                 must be one of the listed types, and is checked again on attach; the file must \
                 be at most 20 MB, and an expense holds at most {} receipts. If the URL has \
                 expired, call this again for a new one. Sends no email.",
                UPLOAD_EXPIRY_SECS / 60,
                db::MAX_EXPENSE_RECEIPTS
            ),
            create_receipt_upload,
        )
        .returns(receipt_upload_schema)
        .open_world(false),
        Tool::write(
            "attach_expense_receipt",
            "Attach an uploaded receipt",
            "Step 2 of attaching a receipt: after PUTting the file to the \
             `uploadUrl` from create_expense_receipt_upload, attach it to the expense with \
             the returned `key` and the same `contentType`. Adds it to the expense's \
             receipts (it doesn't replace earlier ones). Refused if the file \
             hasn't been uploaded (or the URL expired before it was), is over 20 MB, its \
             `contentType` isn't one of the listed types, the key came from a different \
             expense, or it's already attached. Removing a receipt is done in the web app. \
             Sends no email.",
            attach_receipt,
        )
        .returns(|| wrap("expense", expense_schema())),
        Tool::read(
            "get_vehicle_km_summary",
            "Vehicle km this financial year",
            "Your own cents-per-km vehicle trips (VEHICLE_KM expenses) in an \
             FINANCE instance for one Australian financial year, against the ATO cap of \
             5,000 business km per car. `financialYear` is the year it starts in (2026 = \
             1 July 2026 to 30 June 2027); defaults to the current one. Informational: \
             nothing stops a trip past the cap.",
            vehicle_km_summary,
        )
        .returns(|| wrap("summary", km_summary_schema())),
    ]
}

pub fn rebill_tool<A: ToolApp>() -> Tool<A> {
    Tool::write(
        "rebill_expense",
        "Re-bill expense to client",
        "Pass an expense on to its project's client: creates an UNBILLED \
             billable item for the expense's cost (ex GST when the business claims the GST back; \
             the full amount when it isn't registered for GST) plus `markupPercent` (default \
             0), dated like the expense and linked to it so it can't be billed twice. \
             `description` defaults to the category and supplier. Refused for an expense \
             with no project or one already re-billed. Sends no email.",
        rebill_expense,
    )
    .returns(|| wrap("item", item_schema()))
}

impl Choice for db::ExpenseCategory {
    const ALL: &'static [Self] = &db::ExpenseCategory::ALL;
    fn name(self) -> String {
        self.as_str().to_ascii_uppercase()
    }
}

/// A file type a receipt may be: what the web app's file picker offers
/// (`image/*,application/pdf`), narrowed to formats a receipt realistically
/// comes in.
#[derive(Clone, Copy, Debug)]
struct ReceiptType(&'static str);

impl Choice for ReceiptType {
    const ALL: &'static [Self] = &[
        Self("application/pdf"),
        Self("image/jpeg"),
        Self("image/png"),
        Self("image/heic"),
        Self("image/webp"),
        Self("image/gif"),
    ];
    fn name(self) -> String {
        self.0.to_string()
    }
    fn refusal(_: &str, given: &str) -> String {
        format!(
            "A receipt must be one of {} (got \"{given}\")",
            Self::names().join(", ")
        )
    }
}

choice_args!(db::ExpenseCategory, ReceiptType);

tool_args! {
    struct ListExpenses {
        instance_id: String,
        project_id: Option<String>,
        category: Option<db::ExpenseCategory>,
        brand_id: Option<String> = BRAND_FILTER,
        paging: Flat<Paging>,
    }

    struct ExpenseFields {
        project_id: Option<String> = "Optional — omit for an expense not tied to a project.",
        brand_id: Option<String> = "The brand it counts toward (from list_brands); omit for the default brand. Usually its project's brand.",
        date: String = "YYYY-MM-DD.",
        category: db::ExpenseCategory,
        description: Option<String> = "Optional for a purchase; the business purpose of a VEHICLE_KM trip (required there).",
        supplier: Option<String> = "Purchases only (required there).",
        amount_cents: Option<i64> = "Purchases only: GST-inclusive cents paid, 1 to 1,000,000,000.",
        gst_cents: Option<i64> = "Purchases only: GST included in amountCents (usually amount / 11). Omit if GST-free.",
        business_use_percent: Option<i32> = "Purchases only: the share that was for the business; default 100." => { "minimum": 1, "maximum": 100 },
        gst_not_claimable: bool = "Purchases only: GST was paid but can't be claimed back (entertainment, or bought before GST registration).",
        asset: bool = "Purchases only: a depreciating asset — something durable (laptop, tool, desk; typically over $300), not a running cost. Kept out of expense totals and listed for the accountant to write off or depreciate; a G10 capital purchase on the BAS.",
        distance_km: Option<Decimal> = "VEHICLE_KM only: km, at most 1 decimal place, up to 5000. e.g. \"12.5\".",
    }

    struct CreateExpense, missing: ["date/category", "instanceId"] {
        instance_id: String,
        expense: Flat<ExpenseFields>,
    }

    struct UpdateExpense, missing: ["date/category", "id"] {
        id: String,
        expense: Flat<ExpenseFields>,
    }

    struct CreateReceiptUpload, missing: ["expenseId", "contentType", "filename"] {
        expense_id: String,
        filename: String = "The file's name, e.g. \"2026-10-27_jb-hifi.pdf\". Unsafe characters are replaced.",
        content_type: ReceiptType,
    }

    struct AttachReceipt, missing: ["expenseId", "contentType", "key"] {
        expense_id: String,
        key: String = "From create_expense_receipt_upload.",
        content_type: ReceiptType,
    }

    struct VehicleKm {
        instance_id: String,
        financial_year: Option<i32>,
    }

    struct Rebill {
        expense_id: String,
        markup_percent: Option<Decimal> = "e.g. \"10\" or \"12.5\"; 0-1000.",
        description: Option<String>,
        gst_free: bool,
    }
}

impl From<ExpenseFields> for ExpenseInput {
    fn from(e: ExpenseFields) -> Self {
        Self {
            project_id: e.project_id,
            brand_id: e.brand_id,
            date: e.date,
            category: e.category,
            description: e.description,
            supplier: e.supplier,
            amount_cents: e.amount_cents,
            gst_cents: e.gst_cents,
            business_use_percent: e.business_use_percent,
            gst_not_claimable: e.gst_not_claimable,
            asset: e.asset,
            distance_km: e.distance_km.map(|d| d.0),
        }
    }
}

async fn list_expenses(app: &impl ToolApp, who: Actor<'_>, args: ListExpenses) -> Result<Value> {
    let input = ListExpensesInput {
        project_id: args.project_id,
        category: args.category,
        brand_id: args.brand_id,
        page: args.paging.0.into(),
    };
    let (rows, end) = split_page(expenses::list(app, who, &args.instance_id, input).await?);
    Ok(listing("expenses", views(app, who, &rows).await?, end))
}

async fn create_expense(app: &impl ToolApp, who: Writer<'_>, args: CreateExpense) -> Result<Value> {
    let input = args.expense.0.into();
    let expense = expenses::create(app, who, &args.instance_id, input).await?;
    one(app, *who, expense).await
}

async fn update_expense(app: &impl ToolApp, who: Writer<'_>, args: UpdateExpense) -> Result<Value> {
    let expense = expenses::update(app, who, &args.id, args.expense.0.into()).await?;
    one(app, *who, expense).await
}

async fn delete_expense(app: &impl ToolApp, who: Writer<'_>, args: ById) -> Result<Value> {
    Ok(json!({ "deletedId": expenses::delete(app, who, &args.id).await? }))
}

async fn create_receipt_upload(
    app: &impl ToolApp,
    who: Writer<'_>,
    args: CreateReceiptUpload,
) -> Result<Value> {
    let ReceiptType(content_type) = args.content_type;
    let upload =
        expenses::create_receipt_upload(app, who, &args.expense_id, &args.filename, content_type)
            .await?;
    Ok(json!({
        "key": upload.key,
        "uploadUrl": upload.upload_url,
        "method": "PUT",
        "headers": { "Content-Type": content_type },
        "expiresInSeconds": UPLOAD_EXPIRY_SECS,
    }))
}

async fn attach_receipt(app: &impl ToolApp, who: Writer<'_>, args: AttachReceipt) -> Result<Value> {
    let ReceiptType(content_type) = args.content_type;
    let expense =
        expenses::attach_receipt(app, who, &args.expense_id, args.key, content_type).await?;
    one(app, *who, expense).await
}

async fn vehicle_km_summary(app: &impl ToolApp, who: Actor<'_>, args: VehicleKm) -> Result<Value> {
    let summary =
        expenses::vehicle_km_summary(app, who, &args.instance_id, args.financial_year).await?;
    Ok(json!({ "summary": {
        "financialYear": summary.financial_year,
        "financialYearLabel": vehicle::format_financial_year(summary.financial_year),
        "totalKm": vehicle::format_distance_km(summary.distance_tenths_km),
        "capKm": vehicle::ANNUAL_CAP_KM,
        "rateCentsPerKm": summary.rate_cents_per_km,
    } }))
}

async fn rebill_expense(app: &impl ToolApp, who: Writer<'_>, args: Rebill) -> Result<Value> {
    let input = RebillInput {
        markup_percent: args.markup_percent.map(|m| m.0),
        description: args.description,
        gst_free: args.gst_free,
    };
    let item = expenses::rebill(app, who, &args.expense_id, input).await?;
    super::items::one(app, *who, item, None).await
}

async fn one(app: &impl ToolApp, who: Actor<'_>, expense: db::Expense) -> Result<Value> {
    let rows = [expense];
    let expense = views(app, who, &rows).await?.pop();
    Ok(json!({ "expense": expense }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExpenseView<'a> {
    id: &'a str,
    date: &'a str,
    category: String,
    description: Option<&'a str>,
    /// `None` for a trip, like the other purchase figures.
    supplier: Option<&'a str>,
    amount_cents: i64,
    gst_cents: Option<i64>,
    business_use_percent: i32,
    gst_not_claimable: bool,
    asset: bool,
    claimable_gst_cents: i64,
    tax_label: String,
    deductible_cents: i64,
    /// `None` for a purchase, like the rate.
    distance_km: Option<String>,
    rate_cents_per_km: Option<i64>,
    project: Option<Value>,
    brand: BrandRef,
    rebilled_item: Option<Value>,
    receipts: Vec<ReceiptView<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReceiptView<'a> {
    id: &'a str,
    filename: &'a str,
    content_type: &'a str,
    size: u64,
    uploaded_at: u64,
}

async fn views<'a>(
    app: &impl ToolApp,
    who: Actor<'_>,
    rows: &'a [db::Expense],
) -> Result<Vec<ExpenseView<'a>>> {
    let Some(first) = rows.first() else {
        return Ok(vec![]);
    };
    let instance = instance_of(app, who, &first.instance_id).await?;
    let project_ids = rows
        .iter()
        .filter_map(|e| e.fields.project_id.as_deref())
        .collect();
    let projects = projects::by_ids(app, who, project_ids).await?;
    let item_ids = rows
        .iter()
        .filter_map(|e| e.billable_item_id.as_deref())
        .collect();
    let items = items::by_ids(app, who, item_ids).await?;
    let rebilled: Vec<db::BillableItem> = items.values().cloned().collect();
    let statuses: InvoiceStatuses = invoice_statuses(app, who, &rebilled, None).await?;

    Ok(rows
        .iter()
        .map(|expense| {
            let project = expense.fields.project_id.as_ref();
            let item = expense.billable_item_id.as_ref();
            ExpenseView::new(
                expense,
                &instance,
                project
                    .and_then(|id| projects.get(id))
                    .map(|p| json!({ "id": p.id, "name": p.name })),
                item.and_then(|id| items.get(id))
                    .map(|i| json!({ "id": i.id, "status": status(i, &statuses) })),
            )
        })
        .collect())
}

impl<'a> ExpenseView<'a> {
    fn new(
        expense: &'a db::Expense,
        instance: &db::Instance,
        project: Option<Value>,
        rebilled_item: Option<Value>,
    ) -> Self {
        let fields = &expense.fields;
        let (supplier, gst_cents, gst_not_claimable) = match &fields.detail {
            db::ExpenseDetail::Purchase {
                supplier,
                gst_cents,
                gst_not_claimable,
                ..
            } => (Some(supplier.as_str()), *gst_cents, *gst_not_claimable),
            db::ExpenseDetail::VehicleKm { .. } => (None, None, false),
        };
        let (distance_km, rate_cents_per_km) = match &fields.detail {
            db::ExpenseDetail::VehicleKm {
                distance_tenths_km,
                rate_cents_per_km,
                ..
            } => (
                Some(vehicle::format_distance_km(*distance_tenths_km)),
                Some(*rate_cents_per_km),
            ),
            db::ExpenseDetail::Purchase { .. } => (None, None),
        };
        Self {
            id: &expense.id,
            date: &fields.date,
            category: fields.category.name(),
            description: fields.description.as_deref(),
            supplier,
            amount_cents: expense.total_cents(),
            gst_cents,
            business_use_percent: expense.business_use_percent() as i32,
            gst_not_claimable,
            asset: expense.is_asset(),
            claimable_gst_cents: expense.claimable_gst_cents(instance.gst_registered),
            tax_label: fields.category.tax_label().as_str().to_ascii_uppercase(),
            deductible_cents: expense.deductible_cents(instance.gst_registered),
            distance_km,
            rate_cents_per_km,
            project,
            brand: brand_ref(instance, fields.brand_id.as_deref()),
            rebilled_item,
            receipts: expense
                .receipts
                .iter()
                .map(|r| ReceiptView {
                    id: &r.id,
                    filename: &r.filename,
                    content_type: &r.content_type,
                    size: r.size,
                    uploaded_at: r.uploaded_at,
                })
                .collect(),
        }
    }
}

fn expense_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "date": { "type": "string", "description": "YYYY-MM-DD." },
            "category": { "type": "string", "enum": db::ExpenseCategory::names() },
            "description": { "type": ["string", "null"] },
            "supplier": { "type": ["string", "null"], "description": "Null for a vehicle trip." },
            "amountCents": { "type": "integer", "description": "GST-inclusive cents paid; for a trip, distance x rate." },
            "gstCents": { "type": ["integer", "null"], "description": "GST included in amountCents; null when GST-free or a trip." },
            "businessUsePercent": { "type": "integer", "description": "The share that was for the business, 1-100." },
            "gstNotClaimable": { "type": "boolean" },
            "asset": { "type": "boolean", "description": "A depreciating asset, listed apart from expenses." },
            "claimableGstCents": { "type": "integer", "description": "The GST the GST report claims for it." },
            "taxLabel": { "type": "string", "description": "The ATO business-schedule line it's reported under." },
            "deductibleCents": { "type": "integer", "description": "The business share less GST claimed back; for an asset, its cost for the accountant to depreciate." },
            "distanceKm": { "type": ["string", "null"], "description": "A trip's km, e.g. \"12.5\"; null for a purchase." },
            "rateCentsPerKm": { "type": ["integer", "null"], "description": "The ATO rate the trip was claimed at." },
            "project": { "type": ["object", "null"], "properties": { "id": { "type": "string" }, "name": { "type": "string" } } },
            "brand": { "type": "object", "description": "The brand it counts toward." },
            "rebilledItem": { "type": ["object", "null"], "description": "The billable item rebill_expense made from it." },
            "receipts": { "type": "array", "description": "Uploaded receipt files (id, filename, contentType, size, uploadedAt)." },
        },
    })
}

fn receipt_upload_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "key": { "type": "string", "description": "Pass to attach_expense_receipt." },
            "uploadUrl": { "type": "string", "description": "PUT the file here." },
            "method": { "type": "string" },
            "headers": { "type": "object", "description": "Headers the PUT must send." },
            "expiresInSeconds": { "type": "integer" },
        },
    })
}

fn km_summary_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "financialYear": { "type": "integer" },
            "financialYearLabel": { "type": "string", "description": "e.g. \"2026–27\"." },
            "totalKm": { "type": "string" },
            "capKm": { "type": "integer" },
            "rateCentsPerKm": { "type": ["integer", "null"] },
        },
    })
}
