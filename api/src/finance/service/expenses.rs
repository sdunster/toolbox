//! Expenses: what the business spends, the receipts behind it, and passing a
//! cost on to a client.

use anyhow::{Result, anyhow};

use super::projects::check_project_filter;
use super::{
    DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, brand_filter, encode_date_cursor, instance_gst_registered,
    one, require_finance_instance, split_date_cursor,
};
use crate::access::{Actor, Writer};
use crate::app::{HasDb, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::finance::vehicle;
use crate::inbound::attachments::sanitize_filename;
use crate::page::{Page, PageRequest, fetch_limit, pagination_args};
use crate::storage::Handler as _;

/// Largest receipt [`attach_receipt`] accepts.
const MAX_RECEIPT_BYTES: u64 = 20 * 1024 * 1024;

/// An expense as a caller gives it. Which fields apply depends on
/// `category`: see `finance::expense::validate_expense_input`.
#[derive(Clone, Debug)]
pub struct ExpenseInput {
    pub project_id: Option<String>,
    /// The brand it counts toward; `None` or `"default"` for the default
    /// brand.
    pub brand_id: Option<String>,
    /// `YYYY-MM-DD`.
    pub date: String,
    pub category: db::ExpenseCategory,
    pub description: Option<String>,
    pub supplier: Option<String>,
    /// What was paid, GST-inclusive cents.
    pub amount_cents: Option<i64>,
    /// The GST in `amount_cents`; `None` for a GST-free purchase.
    pub gst_cents: Option<i64>,
    /// `1..=100`; `None` means 100.
    pub business_use_percent: Option<i32>,
    pub gst_not_claimable: bool,
    pub asset: bool,
    /// A trip's distance, a decimal with at most 1 dp.
    pub distance_km: Option<String>,
}

/// How to re-bill an expense with [`rebill`].
#[derive(Clone, Debug, Default)]
pub struct RebillInput {
    /// A decimal with at most 2 dp, `0..=1000`; omitted, none.
    pub markup_percent: Option<String>,
    /// Omitted or blank, the expense's category, supplier and description.
    pub description: Option<String>,
    /// No GST on the new line.
    pub gst_free: bool,
}

/// What [`list`] is narrowed to.
#[derive(Clone, Debug, Default)]
pub struct ListExpensesInput {
    pub project_id: Option<String>,
    pub category: Option<db::ExpenseCategory>,
    /// Only this brand's (`"default"` for the default brand).
    pub brand_id: Option<String>,
    pub page: PageRequest,
}

/// Where to PUT a receipt's file, and the key to give [`attach_receipt`]
/// once it's there.
#[derive(Clone, Debug)]
pub struct ReceiptUpload {
    pub key: String,
    pub upload_url: String,
}

/// One person's cents-per-km trips in a financial year.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VehicleKmSummary {
    /// The calendar year the financial year starts in.
    pub financial_year: i32,
    pub distance_tenths_km: i64,
    /// The year's ATO rate; `None` when the built-in table has none yet.
    pub rate_cents_per_km: Option<i64>,
}

/// Record an expense in a finance instance, optionally against one of its
/// projects. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: ExpenseInput,
) -> Result<db::Expense> {
    let user_id = who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let fields = validate_expense(app, &instance, &input, None).await?;
    Ok(app
        .db()
        .create_expense(&instance.id, &fields, user_id)
        .await?)
}

/// Full-replace an expense, its category and project included. A trip's rate
/// is looked up again from its (possibly new) date.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: ExpenseInput,
) -> Result<db::Expense> {
    let expense = require_expense_member(app, *who, id).await?;
    let instance = one(app
        .db()
        .get_instances(&[expense.instance_id.as_str()])
        .await?)
    .ok_or_else(|| ApiError::not_found("Expense", id))?;
    let fields = validate_expense(app, &instance, &input, Some(&expense.fields)).await?;
    if !app.db().update_expense(&expense.id, &fields).await? {
        return Err(ApiError::not_found("Expense", id).into());
    }
    Ok(db::Expense {
        fields,
        updated_at: crate::clock::now_sec(),
        ..expense
    })
}

/// Delete an expense, returning its id. `CONFLICT` while it is re-billed:
/// its billable item has to go first.
pub async fn delete(app: &(impl HasDb + Sync), who: Writer<'_>, id: &str) -> Result<String> {
    let expense = require_expense_member(app, *who, id).await?;
    if expense.billable_item_id.is_some() {
        return Err(ApiError::conflict(
            "Expense has been re-billed — delete its billable item first",
        )
        .into());
    }
    if !app.db().delete_expense(&expense.id).await? {
        return Err(expense_changed_or_rebilled().into());
    }
    Ok(expense.id)
}

/// One expense by id: `None` for one that's missing and one in an instance
/// the caller isn't a member of, alike. Only a finance instance has expenses,
/// so membership is the whole check.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::Expense>> {
    let user = who.require_user()?;
    let expense = one(app.db().get_expenses(&[id]).await?);
    Ok(expense.filter(|e| user.is_member(&e.instance_id)))
}

/// A finance instance's expenses, or one project's, newest date first. A
/// project of another instance is `NOT_FOUND`.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    input: ListExpensesInput,
) -> Result<Page<db::Expense>> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let project_id = input.project_id.as_deref();
    check_project_filter(app, &instance, project_id).await?;

    let after = input.page.after.as_deref().map(decode_cursor).transpose()?;
    let has_after = after.is_some();
    let (page_size, _) = pagination_args(input.page.first, None, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE)?;
    let limit = fetch_limit(page_size)?;
    let scope = match project_id {
        Some(p) => db::ExpenseScope::Project(p),
        None => db::ExpenseScope::Instance(&instance.id),
    };
    let expenses = app
        .db()
        .list_expenses(
            scope,
            input.category,
            brand_filter(&instance, input.brand_id.as_deref())?,
            db::ListExpensesPage { after, limit },
        )
        .await?;
    Ok(Page::new(expenses, page_size, has_after, |e| {
        encode_date_cursor(&e.fields.date, &e.id)
    }))
}

fn decode_cursor(cursor: &str) -> Result<db::ExpenseCursor> {
    let (date, id) = split_date_cursor(cursor)?;
    Ok(db::ExpenseCursor { date, id })
}

/// The caller's own trips in one financial year (`financial_year` is the
/// year it starts in; the current one, by UTC date, when omitted). Only ever
/// the caller's, since the ATO's cap is per person.
pub async fn vehicle_km_summary(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    financial_year: Option<i32>,
) -> Result<VehicleKmSummary> {
    let user_id = who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let financial_year = match financial_year {
        Some(y) if (2000..=9998).contains(&y) => y,
        Some(_) => return Err(anyhow!("financialYear is out of range")),
        None => {
            let today = chrono::DateTime::from_timestamp(crate::clock::now_sec() as i64, 0)
                .ok_or_else(|| anyhow!("System clock is out of range"))?
                .date_naive();
            vehicle::financial_year_of(today)
        }
    };
    let (from, to) = vehicle::financial_year_bounds(financial_year);
    let distance_tenths_km = app
        .db()
        .sum_vehicle_km_tenths(&instance.id, user_id, &from, &to)
        .await?;
    Ok(VehicleKmSummary {
        financial_year,
        distance_tenths_km,
        rate_cents_per_km: vehicle::rate_for_financial_year(financial_year).ok(),
    })
}

/// Re-bill an expense to its project's client: a new unbilled item for what
/// it cost the business plus a markup, dated like the expense and linked to
/// it both ways in one transaction, so it can't be billed twice.
pub async fn rebill(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    expense_id: &str,
    input: RebillInput,
) -> Result<db::BillableItem> {
    let expense = require_expense_member(app, *who, expense_id).await?;
    let user_id = who.require_user()?.id;
    if expense.billable_item_id.is_some() {
        return Err(ApiError::conflict("Expense has already been re-billed").into());
    }
    let project_id = expense
        .fields
        .project_id
        .as_deref()
        .ok_or_else(|| anyhow!("Put the expense on a project before re-billing it"))?;
    let project = one(app.db().get_projects(&[project_id]).await?)
        .ok_or_else(|| ApiError::not_found("Project", project_id))?;
    if project.archived {
        return Err(anyhow!(
            "Project is archived — un-archive it to add billable items"
        ));
    }
    let markup = finance::parse_markup_basis_points(input.markup_percent.as_deref().unwrap_or(""))
        .map_err(|e| anyhow!(e))?;
    let registered = instance_gst_registered(app, &expense.instance_id).await?;
    let unit_price_cents = finance::rebill_unit_price_cents(expense.cost_cents(registered), markup);
    finance::validate_unit_price_cents(unit_price_cents).map_err(|e| anyhow!(e))?;
    let description = match input
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        Some(d) => d.to_string(),
        None => rebill_description(&expense),
    };
    let description = finance::validate_description(&description).map_err(|e| anyhow!(e))?;
    let created = app
        .db()
        .rebill_expense(
            &expense.id,
            &db::NewBillableItem {
                instance_id: &expense.instance_id,
                project_id: &project.id,
                date: &expense.fields.date,
                description: &description,
                quantity_hundredths: 100,
                unit_price_cents,
                unit: None,
                discount: false,
                gst_free: input.gst_free,
                created_by_user_id: user_id,
            },
        )
        .await?
        .ok_or_else(expense_changed_or_rebilled)?;
    Ok(created)
}

/// A presigned PUT for an expense's receipt, at a key of its own under
/// [`receipt_key_prefix`].
pub async fn create_receipt_upload(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    expense_id: &str,
    filename: &str,
    content_type: &str,
) -> Result<ReceiptUpload> {
    let expense = require_expense_member(app, *who, expense_id).await?;
    let safe_name = sanitize_filename(Some(filename), 0);
    let key = format!(
        "{}{}/{safe_name}",
        receipt_key_prefix(&expense),
        crate::dynamodb::new_id()
    );
    let upload_url = app.storage().presign_put(&key, content_type).await?;
    Ok(ReceiptUpload { key, upload_url })
}

/// Attach an uploaded receipt (a key from [`create_receipt_upload`] for this
/// same expense) after any earlier ones. Refused for another expense's key, a
/// file that isn't there, one over 20 MB, or one already attached.
pub async fn attach_receipt(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    expense_id: &str,
    key: String,
    content_type: &str,
) -> Result<db::Expense> {
    let expense = require_expense_member(app, *who, expense_id).await?;
    let prefix = receipt_key_prefix(&expense);
    let filename = key
        .strip_prefix(&prefix)
        .and_then(|rest| rest.split_once('/'))
        .map(|(_, name)| name)
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .ok_or_else(|| ApiError::forbidden("That upload doesn't belong to this expense"))?
        .to_string();
    let size = app
        .storage()
        .object_size(&key)
        .await
        .map_err(|_| anyhow!("The receipt hasn't finished uploading"))?;
    if size > MAX_RECEIPT_BYTES {
        return Err(anyhow!("A receipt can be at most 20 MB"));
    }
    let content_type = match content_type.trim() {
        "" => "application/octet-stream".to_string(),
        t => t.chars().take(100).collect(),
    };
    if expense.receipts.len() >= db::MAX_EXPENSE_RECEIPTS {
        return Err(anyhow!(
            "An expense can have at most {} receipts",
            db::MAX_EXPENSE_RECEIPTS
        ));
    }
    if expense.receipts.iter().any(|r| r.s3_key == key) {
        return Err(ApiError::conflict("That receipt is already attached").into());
    }
    let mut receipts = expense.receipts.clone();
    receipts.push(db::ExpenseReceipt {
        id: crate::dynamodb::new_id(),
        s3_key: key,
        filename,
        content_type,
        size,
        uploaded_at: crate::clock::now_sec(),
    });
    save_receipts(app, expense, receipts).await
}

/// Detach one of an expense's receipts. The file stays in storage, like every
/// receipt: it may back a tax claim.
pub async fn remove_receipt(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    expense_id: &str,
    receipt_id: &str,
) -> Result<db::Expense> {
    let expense = require_expense_member(app, *who, expense_id).await?;
    if !expense.receipts.iter().any(|r| r.id == receipt_id) {
        return Err(ApiError::not_found("Receipt", receipt_id).into());
    }
    let receipts = expense
        .receipts
        .iter()
        .filter(|r| r.id != receipt_id)
        .cloned()
        .collect();
    save_receipts(app, expense, receipts).await
}

/// A link that downloads one of an expense's receipts; `NOT_FOUND` when it
/// has no such receipt.
pub async fn download_receipt(
    app: &(impl HasDb + HasStorage + Sync),
    who: Actor<'_>,
    expense_id: &str,
    receipt_id: &str,
) -> Result<String> {
    let expense = require_expense_member(app, who, expense_id).await?;
    let receipt = expense
        .receipts
        .iter()
        .find(|r| r.id == receipt_id)
        .ok_or_else(|| ApiError::not_found("Receipt", receipt_id))?;
    app.storage()
        .presign_get_download(&receipt.s3_key, &receipt.filename)
        .await
}

/// The per-record authorization of an operation on one expense, like
/// [`super::projects::require_project_member`]: `NOT_FOUND` for a missing
/// expense and for one in an instance the caller isn't a member of alike.
/// Superusers get no access.
async fn require_expense_member(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::Expense> {
    let user = who.require_user()?;
    let expense = one(app.db().get_expenses(&[id]).await?);
    Ok(user.member_record("Expense", id, expense, |r| &r.instance_id)?)
}

/// Validate an [`ExpenseInput`] for `instance`. Its project must be in the
/// same instance (`NOT_FOUND` otherwise, like a list's project filter), and
/// an archived project takes no new expenses — unless `current` (the expense
/// before this update) is on that same project, so editing an expense on a
/// since-archived job still works. The same goes for an archived brand.
async fn validate_expense(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    input: &ExpenseInput,
    current: Option<&db::ExpenseFields>,
) -> Result<db::ExpenseFields> {
    let current_project_id = current.and_then(|c| c.project_id.as_deref());
    let brand_id = finance::brand::validate_choice(
        instance,
        input.brand_id.as_deref(),
        current.and_then(|c| c.brand_id.as_deref()),
    )
    .map_err(|e| anyhow!(e))?;
    if let Some(project_id) = input.project_id.as_deref() {
        let project = one(app.db().get_projects(&[project_id]).await?)
            .filter(|p| p.instance_id == instance.id)
            .ok_or_else(|| ApiError::not_found("Project", project_id))?;
        if project.archived && current_project_id != Some(project.id.as_str()) {
            return Err(anyhow!(
                "Project is archived — un-archive it to add expenses"
            ));
        }
    }
    finance::expense::validate_expense_input(finance::expense::ExpenseInput {
        project_id: input.project_id.clone(),
        brand_id,
        date: &input.date,
        category: Some(input.category),
        description: input.description.as_deref(),
        supplier: input.supplier.as_deref(),
        amount_cents: input.amount_cents,
        gst_cents: input.gst_cents,
        business_use_percent: input.business_use_percent,
        gst_not_claimable: input.gst_not_claimable,
        asset: input.asset,
        distance_km: input.distance_km.as_deref(),
    })
    .map_err(|e| anyhow!(e))
}

/// The `CONFLICT` of a write conditioned on an expense existing and not being
/// re-billed.
fn expense_changed_or_rebilled() -> ApiError {
    ApiError::conflict("Expense changed (deleted or re-billed) — reload and try again")
}

/// What a re-billed expense's line says by default: the category and
/// supplier (or a trip's distance), then its own description.
fn rebill_description(expense: &db::Expense) -> String {
    let head = match &expense.fields.detail {
        db::ExpenseDetail::Purchase { supplier, .. } => {
            format!("{}: {supplier}", expense.fields.category.label())
        }
        db::ExpenseDetail::VehicleKm {
            distance_tenths_km, ..
        } => format!(
            "Vehicle travel: {} km",
            vehicle::format_distance_km(*distance_tenths_km)
        ),
    };
    match expense.fields.description.as_deref() {
        Some(d) if !d.is_empty() => format!("{head}\n{d}"),
        _ => head,
    }
}

/// `receipts/{instance_id}/{expense_id}/` — every receipt key for an
/// expense starts with this, which is what [`attach_receipt`] checks.
fn receipt_key_prefix(expense: &db::Expense) -> String {
    format!("receipts/{}/{}/", expense.instance_id, expense.id)
}

/// Write an expense's new receipt list, conditioned on the list it was read
/// with, and return the updated expense. `CONFLICT` if it changed meanwhile.
async fn save_receipts(
    app: &(impl HasDb + Sync),
    expense: db::Expense,
    receipts: Vec<db::ExpenseReceipt>,
) -> Result<db::Expense> {
    if !app
        .db()
        .set_expense_receipts(&expense.id, &expense.receipts, &receipts)
        .await?
    {
        return Err(ApiError::conflict(
            "Expense changed (deleted or edited) — reload and try again",
        )
        .into());
    }
    Ok(db::Expense {
        receipts,
        updated_at: crate::clock::now_sec(),
        ..expense
    })
}
