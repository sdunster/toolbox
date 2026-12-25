//! Reports and exports over a finance instance's rows, each read whole for
//! the period. The figures themselves are pure functions in
//! `finance::{report, csv, tax_year}`.

use std::collections::HashMap;

use anyhow::{Result, anyhow};

use super::{brand_filter, require_finance_instance};
use crate::access::Actor;
use crate::app::{HasDb, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::finance;
use crate::finance::csv::{Directory, Export};
use crate::finance::report;
use crate::storage::Handler as _;

/// The longest period a report or export covers, in days — enough for two
/// financial years side by side, small enough to keep one request bounded.
const MAX_REPORT_RANGE_DAYS: i64 = 731;

/// Which period and sales [`gst`] covers.
#[derive(Clone, Debug)]
pub struct GstReportInput {
    /// `YYYY-MM-DD`, inclusive.
    pub from: String,
    pub to: String,
    pub basis: report::Basis,
    /// Only this brand's (`"default"` for the default brand).
    pub brand_id: Option<String>,
}

/// The BAS figures for a period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GstReport {
    pub from: String,
    pub to: String,
    /// Whether the instance is registered for GST *now*.
    pub gst_registered: bool,
    pub currency: String,
    pub summary: report::GstSummary,
}

/// What clients owe, by how overdue it is.
#[derive(Clone, Debug)]
pub struct Receivables {
    /// `YYYY-MM-DD`, the UTC date the buckets are measured from.
    pub as_of: String,
    pub currency: String,
    pub aging: report::Aging,
    /// Every invoice with a balance owing, most overdue first.
    pub invoices: Vec<db::Invoice>,
    /// Outstanding balances per client, largest first, with each one's row.
    pub by_client: Vec<(report::ClientBalance, db::Client)>,
}

/// What [`export`] covers.
#[derive(Clone, Debug)]
pub struct ExportInput {
    pub kind: Export,
    /// `YYYY-MM-DD`, inclusive.
    pub from: String,
    pub to: String,
    /// Only this brand's (`"default"` for the default brand).
    pub brand_id: Option<String>,
}

/// The BAS figures for a period (`finance::report::gst_summary`).
pub async fn gst(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    input: GstReportInput,
) -> Result<GstReport> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let (from, to) = validate_report_range(&input.from, &input.to)?;
    let brand = brand_filter(&instance, input.brand_id.as_deref())?;
    let mut invoices = app
        .db()
        .list_all_finalized_invoices(db::InvoiceScope::Instance(&instance.id))
        .await?;
    let mut credit_notes = app
        .db()
        .list_all_credit_notes(db::CreditNoteScope::Instance(&instance.id))
        .await?;
    let mut expenses = app
        .db()
        .list_expenses_in_range(&instance.id, &from, &to)
        .await?;
    if let Some(brand) = brand {
        invoices.retain(|i| brand.matches(i.brand_id.as_deref()));
        credit_notes.retain(|n| brand.matches(n.brand_id.as_deref()));
        expenses.retain(|e| brand.matches(e.fields.brand_id.as_deref()));
    }
    let summary = report::gst_summary(
        input.basis,
        &from,
        &to,
        &invoices,
        &credit_notes,
        &expenses,
        instance.gst_registered,
    );
    Ok(GstReport {
        from,
        to,
        gst_registered: instance.gst_registered,
        currency: instance.currency_or_default().to_string(),
        summary,
    })
}

/// Aged receivables: every finalized invoice with a balance owing, bucketed
/// by days past due as of today (UTC). `brand_id` narrows it to one brand's.
pub async fn receivables(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    brand_id: Option<&str>,
) -> Result<Receivables> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let brand = brand_filter(&instance, brand_id)?;
    let mut invoices = app
        .db()
        .list_all_finalized_invoices(db::InvoiceScope::Instance(&instance.id))
        .await?;
    if let Some(brand) = brand {
        invoices.retain(|i| brand.matches(i.brand_id.as_deref()));
    }
    let today = finance::today_utc();
    let (aging, outstanding) = report::aging(&invoices, &today);
    let client_of: HashMap<String, String> = app
        .db()
        .list_projects_by_instance(&instance.id)
        .await?
        .into_iter()
        .map(|p| (p.id, p.client_id))
        .collect();
    let clients: HashMap<String, db::Client> = app
        .db()
        .list_clients_by_instance(&instance.id)
        .await?
        .into_iter()
        .map(|c| (c.id.clone(), c))
        .collect();
    let by_client = report::balances_by_client(&outstanding, &client_of, &today)
        .into_iter()
        .filter_map(|b| {
            let client = clients.get(&b.client_id)?.clone();
            Some((b, client))
        })
        .collect();
    Ok(Receivables {
        invoices: outstanding.into_iter().cloned().collect(),
        as_of: today,
        currency: instance.currency_or_default().to_string(),
        aging,
        by_client,
    })
}

/// A CSV of a period's invoices, credit notes, payments or expenses
/// (`finance::csv`), as text.
pub async fn export(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    input: ExportInput,
) -> Result<String> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let (from, to) = validate_report_range(&input.from, &input.to)?;
    let brand = brand_filter(&instance, input.brand_id.as_deref())?;
    let in_brand = |row_brand: Option<&str>| brand.is_none_or(|b| b.matches(row_brand));
    let directory = directory(app, &instance.id).await?;
    Ok(match input.kind {
        Export::Expenses => {
            let mut expenses = app
                .db()
                .list_expenses_in_range(&instance.id, &from, &to)
                .await?;
            expenses.retain(|e| in_brand(e.fields.brand_id.as_deref()));
            finance::csv::expenses(&expenses, &directory, &from, &to, instance.gst_registered)
        }
        kind => {
            let invoices = app
                .db()
                .list_all_finalized_invoices(db::InvoiceScope::Instance(&instance.id))
                .await?;
            let branded: Vec<db::Invoice> = invoices
                .iter()
                .filter(|i| in_brand(i.brand_id.as_deref()))
                .cloned()
                .collect();
            match kind {
                Export::Invoices => finance::csv::invoices(&branded, &directory, &from, &to),
                Export::Payments => finance::csv::payments(&branded, &directory, &from, &to),
                _ => {
                    let mut notes = app
                        .db()
                        .list_all_credit_notes(db::CreditNoteScope::Instance(&instance.id))
                        .await?;
                    notes.retain(|n| in_brand(n.brand_id.as_deref()));
                    let numbers = invoices
                        .iter()
                        .filter_map(|i| Some((i.id.clone(), i.display_number.clone()?)))
                        .collect();
                    finance::csv::credit_notes(&notes, &numbers, &directory, &from, &to)
                }
            }
        }
    })
}

/// A link that downloads the tax-year workbook for a sole trader's
/// accountant (`finance::tax_year`, `finance::workbook`). `financial_year` is
/// the year it starts in. Never filtered by brand — one ABN, one return.
///
/// Takes an [`Actor`], not a `Writer`, like the PDF downloads in
/// [`super::documents`]: all it writes is a rendering of what the caller can
/// already read, made afresh on every call and stored where the bucket
/// expires it after a day, so a read-only connection may call it
/// (`mcp::tool::READ_ONLY_MUTATIONS`).
pub async fn tax_workbook(
    app: &(impl HasDb + HasStorage + Sync),
    who: Actor<'_>,
    instance_id: &str,
    financial_year: i32,
    basis: report::Basis,
) -> Result<String> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let year = finance::tax_year::FinancialYear::new(financial_year).map_err(|e| anyhow!(e))?;
    let invoices = app
        .db()
        .list_all_finalized_invoices(db::InvoiceScope::Instance(&instance.id))
        .await?;
    let credit_notes = app
        .db()
        .list_all_credit_notes(db::CreditNoteScope::Instance(&instance.id))
        .await?;
    let expenses = app
        .db()
        .list_expenses_in_range(&instance.id, &year.from(), &year.to())
        .await?;
    let directory = directory(app, &instance.id).await?;
    let report = finance::tax_year::build(finance::tax_year::Inputs {
        year,
        basis,
        instance: &instance,
        invoices: &invoices,
        credit_notes: &credit_notes,
        expenses: &expenses,
        directory: &directory,
    });
    let bytes = finance::workbook::render(&report)
        .map_err(|e| anyhow!("Failed to build the workbook: {e}"))?;
    let filename = finance::workbook::filename(&report);
    let key = format!("exports/{}/{}/{filename}", instance.id, nanoid::nanoid!());
    app.storage()
        .put_bytes(
            &key,
            &bytes,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        )
        .await?;
    app.storage().presign_get_download(&key, &filename).await
}

/// Every project and client of an instance, for the names an export prints.
async fn directory(app: &(impl HasDb + Sync), instance_id: &str) -> Result<Directory> {
    Ok(Directory {
        projects: app
            .db()
            .list_projects_by_instance(instance_id)
            .await?
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect(),
        clients: app
            .db()
            .list_clients_by_instance(instance_id)
            .await?
            .into_iter()
            .map(|c| (c.id.clone(), c))
            .collect(),
    })
}

/// Validate a report's `from..=to` (`YYYY-MM-DD`, `from ≤ to`, at most
/// [`MAX_REPORT_RANGE_DAYS`] apart).
fn validate_report_range(from: &str, to: &str) -> Result<(String, String)> {
    let from = finance::validate_item_date(from).map_err(|e| anyhow!(e))?;
    let to = finance::validate_item_date(to).map_err(|e| anyhow!(e))?;
    let days = report::days_between(&from, &to);
    if days < 0 {
        return Err(anyhow!("from must be on or before to"));
    }
    if days > MAX_REPORT_RANGE_DAYS {
        return Err(anyhow!("A report can cover at most two years"));
    }
    Ok((from, to))
}
