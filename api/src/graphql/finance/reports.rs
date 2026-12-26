//! The GST and receivables reports, the CSV exports and the tax-year workbook.
//! See `finance::service::reports`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::finance::report;
use crate::finance::service::reports;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::{db, finance};

use super::clients::Client;
use super::invoices::Invoice;

/// `gstReport`'s basis.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum ReportBasisType {
    /// By payment date, GST apportioned per payment.
    Cash,
    /// By issue date.
    Accrual,
}

impl From<ReportBasisType> for report::Basis {
    fn from(b: ReportBasisType) -> Self {
        match b {
            ReportBasisType::Cash => Self::Cash,
            ReportBasisType::Accrual => Self::Accrual,
        }
    }
}

/// `gstReport`: the BAS figures for a period.
#[derive(SimpleObject, Clone, Debug)]
pub struct GstReport {
    /// `YYYY-MM-DD`, inclusive.
    pub from: String,
    pub to: String,
    pub basis: ReportBasisType,
    /// Whether the instance is set as GST-registered *now* — a non-registered
    /// business has no BAS GST to report, though the sales figures still
    /// stand.
    pub gst_registered: bool,
    pub currency: String,
    /// G1: total sales, GST-inclusive, net of credit notes.
    pub sales_cents: i64,
    /// 1A: GST on sales.
    pub gst_on_sales_cents: i64,
    /// G11: non-capital purchases in the period — the business share,
    /// GST-inclusive. Vehicle trips and assets aren't counted.
    pub purchases_cents: i64,
    /// G10: assets bought in the period (`Expense.asset`) — the business
    /// share, GST-inclusive.
    pub capital_purchases_cents: i64,
    /// 1B: GST on purchases.
    pub gst_on_purchases_cents: i64,
    /// 1A − 1B: positive is GST payable, negative a refund.
    pub net_gst_cents: i64,
    pub invoice_count: i32,
    pub credit_note_count: i32,
    pub payment_count: i32,
    pub expense_count: i32,
}

impl GstReport {
    pub fn new(r: reports::GstReport, basis: ReportBasisType) -> Self {
        let summary = r.summary;
        Self {
            net_gst_cents: summary.net_gst_cents(),
            from: r.from,
            to: r.to,
            basis,
            gst_registered: r.gst_registered,
            currency: r.currency,
            sales_cents: summary.sales_cents,
            gst_on_sales_cents: summary.gst_on_sales_cents,
            purchases_cents: summary.purchases_cents,
            capital_purchases_cents: summary.capital_purchases_cents,
            gst_on_purchases_cents: summary.gst_on_purchases_cents,
            invoice_count: summary.invoice_count as i32,
            credit_note_count: summary.credit_note_count as i32,
            payment_count: summary.payment_count as i32,
            expense_count: summary.expense_count as i32,
        }
    }
}

/// `receivables`: what clients owe, by how overdue it is.
#[derive(Debug)]
pub struct ReceivablesReport<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: reports::Receivables,
}

impl<A: App + HasDb + Send + Sync> ReceivablesReport<A> {
    pub fn new(rec: reports::Receivables) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> ReceivablesReport<A> {
    /// `YYYY-MM-DD` — the (UTC) date the buckets are measured from.
    async fn as_of(&self) -> &str {
        &self.rec.as_of
    }
    async fn currency(&self) -> &str {
        &self.rec.currency
    }
    async fn total_cents(&self) -> i64 {
        self.rec.aging.total_cents()
    }
    /// Not yet due.
    async fn current_cents(&self) -> i64 {
        self.rec.aging.current_cents
    }
    async fn days_1_to_30_cents(&self) -> i64 {
        self.rec.aging.days_1_to_30_cents
    }
    async fn days_31_to_60_cents(&self) -> i64 {
        self.rec.aging.days_31_to_60_cents
    }
    async fn days_61_to_90_cents(&self) -> i64 {
        self.rec.aging.days_61_to_90_cents
    }
    async fn days_over_90_cents(&self) -> i64 {
        self.rec.aging.days_over_90_cents
    }
    /// Every invoice with a balance owing, most overdue first.
    async fn invoices(&self) -> Vec<Invoice<A>> {
        self.rec
            .invoices
            .iter()
            .cloned()
            .map(Invoice::new)
            .collect()
    }
    /// What each client owes across all their projects, largest first.
    async fn by_client(&self) -> Vec<ClientReceivable<A>> {
        self.rec
            .by_client
            .iter()
            .cloned()
            .map(|(balance, client)| ClientReceivable {
                balance,
                client,
                _marker: PhantomData,
            })
            .collect()
    }
}

/// One `ReceivablesReport.byClient` row.
pub struct ClientReceivable<A: App + HasDb + Send + Sync> {
    balance: report::ClientBalance,
    client: db::Client,
    _marker: PhantomData<A>,
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> ClientReceivable<A> {
    async fn client(&self) -> Client<A> {
        Client::new(self.client.clone())
    }
    async fn outstanding_cents(&self) -> i64 {
        self.balance.outstanding_cents
    }
    /// The part of `outstandingCents` past its due date.
    async fn overdue_cents(&self) -> i64 {
        self.balance.overdue_cents
    }
    async fn invoice_count(&self) -> i32 {
        self.balance.invoice_count as i32
    }
}

/// `financeExport`'s kind.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum CsvExportType {
    Invoices,
    CreditNotes,
    Payments,
    Expenses,
}

impl From<CsvExportType> for finance::csv::Export {
    fn from(k: CsvExportType) -> Self {
        match k {
            CsvExportType::Invoices => Self::Invoices,
            CsvExportType::CreditNotes => Self::CreditNotes,
            CsvExportType::Payments => Self::Payments,
            CsvExportType::Expenses => Self::Expenses,
        }
    }
}

pub(super) struct ReportsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> ReportsQuery<A> {
    /// The BAS figures for `from..=to` (`YYYY-MM-DD`, at most 2 years
    /// apart): sales and GST on sales (G1/1A) from finalized invoices,
    /// credit notes and payments on the chosen `basis`, and purchases and
    /// GST on purchases (1B) from expenses by their date. See
    /// `finance::report::gst_summary` for exactly how each basis counts.
    /// Member; a support instance is rejected.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn gst_report(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        basis: ReportBasisType,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
    ) -> Result<GstReport> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let report = reports::gst(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            reports::GstReportInput {
                from,
                to,
                basis: basis.into(),
                brand_id: brand_id.map(|id| id.0),
            },
        )
        .await?;
        Ok(GstReport::new(report, basis))
    }

    /// Aged receivables: every finalized invoice with a balance owing,
    /// bucketed by days past due as of today (UTC). Member; a support
    /// instance is rejected.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn receivables(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
    ) -> Result<ReceivablesReport<A>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let report = reports::receivables(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            brand_id.as_deref().map(String::as_str),
        )
        .await?;
        Ok(ReceivablesReport::new(report))
    }

    /// A CSV export for `from..=to` (`YYYY-MM-DD`, at most 2 years apart):
    /// finalized invoices by issue date, credit notes by issue date,
    /// payments by payment date, or expenses by date. Returned as the CSV
    /// text itself; the web app saves it as a file. Member; a support
    /// instance is rejected. See `finance::csv`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn finance_export(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        kind: CsvExportType,
        from: String,
        to: String,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
    ) -> Result<String> {
        let app = ctx.data_unchecked::<Arc<A>>();
        reports::export(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            reports::ExportInput {
                kind: kind.into(),
                from,
                to,
                brand_id: brand_id.map(|id| id.0),
            },
        )
        .await
    }
}

pub(super) struct ReportsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> ReportsMutation<A> {
    /// The tax-year workbook for a sole trader's accountant: one financial
    /// year (`financialYear` is the year it starts in — `2025` is 1 July
    /// 2025 – 30 June 2026) as an `.xlsx` — a Summary by the lines of the
    /// ATO's Business and professional items schedule, then the sales,
    /// payments, credit notes, debtors, expenses, assets and vehicle km
    /// behind it (`finance::tax_year`, `finance::workbook`). `basis`
    /// (default `CASH`) decides how income is counted. Returns a presigned
    /// download URL.
    ///
    /// Member; a support instance is rejected. Never filtered by brand —
    /// one ABN, one return; rows carry a brand column instead when the
    /// instance has more than one. A mutation, like `downloadInvoicePdf`,
    /// because it writes: the file is rendered afresh on every call and
    /// stored under `exports/`, which the bucket expires after a day.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn download_tax_workbook(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        financial_year: i32,
        #[graphql(default_with = "ReportBasisType::Cash")] basis: ReportBasisType,
    ) -> Result<String> {
        reports::tax_workbook(
            &*self.app,
            actor(ctx),
            instance_id.as_str(),
            financial_year,
            basis.into(),
        )
        .await
    }
}
