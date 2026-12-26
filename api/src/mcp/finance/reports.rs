//! The GST and receivables reports, the CSV exports and the tax-year workbook.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::Actor;
use crate::finance;
use crate::finance::csv::Export;
use crate::finance::report::Basis;
use crate::finance::service::reports::{self, ExportInput, GstReportInput};
use crate::mcp::args::{Choice, OrDefault, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::invoices::days_overdue;
use super::linked::Projects;
use super::{BRAND_FILTER, url_schema};

pub fn tax_workbook_tool<A: ToolApp>() -> Tool<A> {
    Tool::read(
        "get_tax_workbook_url",
        "Get tax-year workbook link",
        "Get a time-limited download link for a FINANCE instance's tax-year \
             workbook (.xlsx) for its accountant: one Australian financial year \
             (`financialYear` is the year it starts in — 2025 is 1 July 2025 to 30 June 2026), \
             with a Summary of income, cost of sales and expenses by the lines of the ATO's \
             Business and professional items schedule, and sheets itemising sales, payments, \
             credit notes, debtors at 30 June, expenses, assets and vehicle km. `basis` (default \
             CASH) decides whether income counts when paid or when invoiced. Covers the whole \
             business (every brand). A guide for the accountant, not tax advice. \
             The link is a presigned URL: hand it to the user, don't try to fetch it.",
        tax_workbook,
    )
    .returns(url_schema)
}

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "get_gst_report",
            "GST / BAS report",
            "The BAS figures for a FINANCE instance over `from`..`to` \
             (YYYY-MM-DD, at most two years): G1 total sales and 1A GST on sales (from \
             finalized invoices and credit notes by issue date for ACCRUAL, or from payments \
             received for CASH, with GST apportioned per payment), G11 non-capital purchases (the \
             business share of each purchase; vehicle trips aren't purchases), G10 capital \
             purchases (expenses marked as assets) and 1B GST on \
             purchases (only the claimable part) from expenses by date. Figures are in cents. Informational — check \
             with an accountant before lodging.",
            gst_report,
        )
        .returns(|| wrap("report", json!({ "type": "object" }))),
        Tool::read(
            "get_receivables",
            "Aged receivables",
            "What clients owe a FINANCE instance: the outstanding total, \
             bucketed by days past due (current, 1-30, 31-60, 61-90, over 90), the total per \
             client, and every invoice with a balance, most overdue first.",
            receivables,
        )
        .returns(|| wrap("receivables", json!({ "type": "object" }))),
        Tool::read(
            "export_csv",
            "Export CSV",
            "A CSV export for an accountant over `from`..`to` (YYYY-MM-DD, at \
             most two years): INVOICES (by issue date), CREDIT_NOTES, PAYMENTS (by payment \
             date) or EXPENSES (by date). Returns the CSV text.",
            export_csv,
        )
        .returns(|| wrap("csv", json!({ "type": "string" }))),
    ]
}

choices! {
    Basis { Cash => "CASH", Accrual => "ACCRUAL" }
    Export {
        Invoices => "INVOICES",
        CreditNotes => "CREDIT_NOTES",
        Payments => "PAYMENTS",
        Expenses => "EXPENSES",
    }
}

tool_args! {
    struct TaxWorkbook {
        instance_id: String,
        financial_year: i32 = "The calendar year the financial year starts in, e.g. 2025 for FY 2025-26.",
        basis: OrDefault<Basis>,
    }

    struct GstReport {
        instance_id: String,
        from: String,
        to: String,
        basis: Basis,
        brand_id: Option<String> = BRAND_FILTER,
    }

    struct Receivables {
        instance_id: String,
        brand_id: Option<String> = BRAND_FILTER,
    }

    struct ExportCsv {
        instance_id: String,
        kind: Export,
        from: String,
        to: String,
        brand_id: Option<String> = BRAND_FILTER,
    }
}

async fn tax_workbook(app: &impl ToolApp, who: Actor<'_>, args: TaxWorkbook) -> Result<Value> {
    let (year, basis) = (args.financial_year, args.basis.0);
    let url = reports::tax_workbook(app, who, &args.instance_id, year, basis).await?;
    Ok(json!({ "url": url }))
}

async fn gst_report(app: &impl ToolApp, who: Actor<'_>, args: GstReport) -> Result<Value> {
    let input = GstReportInput {
        from: args.from,
        to: args.to,
        basis: args.basis,
        brand_id: args.brand_id,
    };
    let report = reports::gst(app, who, &args.instance_id, input).await?;
    let figures = &report.summary;
    Ok(json!({ "report": {
        "from": report.from,
        "to": report.to,
        "basis": args.basis.name(),
        "gstRegistered": report.gst_registered,
        "currency": report.currency,
        "salesCents": figures.sales_cents,
        "gstOnSalesCents": figures.gst_on_sales_cents,
        "purchasesCents": figures.purchases_cents,
        "capitalPurchasesCents": figures.capital_purchases_cents,
        "gstOnPurchasesCents": figures.gst_on_purchases_cents,
        "netGstCents": figures.net_gst_cents(),
        "invoiceCount": figures.invoice_count,
        "creditNoteCount": figures.credit_note_count,
        "paymentCount": figures.payment_count,
        "expenseCount": figures.expense_count,
    } }))
}

async fn receivables(app: &impl ToolApp, who: Actor<'_>, args: Receivables) -> Result<Value> {
    let brand_id = args.brand_id.as_deref();
    let report = reports::receivables(app, who, &args.instance_id, brand_id).await?;
    let project_ids = report.invoices.iter().map(|i| i.project_id.as_str());
    let projects = Projects::with_clients(app, who, project_ids.collect()).await?;
    let today = finance::today_utc();

    let invoices = report
        .invoices
        .iter()
        .map(|invoice| {
            let project = projects.project(&invoice.project_id)?;
            let client = projects.client_of(project)?;
            Ok(json!({
                "id": invoice.id,
                "displayNumber": invoice.display_number,
                "issueDate": invoice.issue_date,
                "dueDate": invoice.due_date,
                "daysOverdue": days_overdue(invoice, &today),
                "totalCents": invoice.total_cents,
                "balanceCents": invoice.balance_cents(),
                "project": {
                    "id": project.id,
                    "name": project.name,
                    "client": { "name": client.fields.name },
                },
            }))
        })
        .collect::<Result<Vec<Value>>>()?;
    let by_client: Vec<Value> = report
        .by_client
        .iter()
        .map(|(balance, client)| {
            json!({
                "client": { "id": client.id, "name": client.fields.name },
                "outstandingCents": balance.outstanding_cents,
                "overdueCents": balance.overdue_cents,
                "invoiceCount": balance.invoice_count,
            })
        })
        .collect();
    let aging = &report.aging;
    Ok(json!({ "receivables": {
        "asOf": report.as_of,
        "currency": report.currency,
        "totalCents": aging.total_cents(),
        "currentCents": aging.current_cents,
        "days1To30Cents": aging.days_1_to_30_cents,
        "days31To60Cents": aging.days_31_to_60_cents,
        "days61To90Cents": aging.days_61_to_90_cents,
        "daysOver90Cents": aging.days_over_90_cents,
        "byClient": by_client,
        "invoices": invoices,
    } }))
}

async fn export_csv(app: &impl ToolApp, who: Actor<'_>, args: ExportCsv) -> Result<Value> {
    let input = ExportInput {
        kind: args.kind,
        from: args.from,
        to: args.to,
        brand_id: args.brand_id,
    };
    Ok(json!({ "csv": reports::export(app, who, &args.instance_id, input).await? }))
}
