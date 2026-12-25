//! GraphQL types for the money that moves after an invoice is issued:
//! payments, credit notes, and the reports built over them. Resolvers live
//! on `QueryRoot`/`MutationRoot` like everything else; this module just
//! keeps their types out of the already-large `query.rs`. See CLAUDE.md's
//! "Payments and credit notes" and "Reports" house rules.

use std::marker::PhantomData;

use anyhow::{Result, anyhow};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb};
use crate::db;
use crate::db::prelude::*;
use crate::finance::service::{credit_notes, documents, payments, reports};
use crate::finance::{self, report};

use super::ProjectId;
use super::dataloader::DatabaseLoader;
use super::query::{
    Brand, Client, Invoice, InvoiceBillToInfo, InvoiceLineInfo, InvoiceSellerInfo, Project,
    load_brand,
};

/// One payment received against an invoice.
#[derive(SimpleObject, Clone, Debug)]
pub struct InvoicePaymentInfo {
    pub id: ID,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// GST-inclusive cents.
    pub amount_cents: i64,
    pub note: Option<String>,
    /// Unix seconds.
    pub recorded_at: i64,
}

impl From<&db::InvoicePayment> for InvoicePaymentInfo {
    fn from(p: &db::InvoicePayment) -> Self {
        Self {
            id: ID(p.id.clone()),
            date: p.date.clone(),
            amount_cents: p.amount_cents,
            note: p.note.clone(),
            recorded_at: p.recorded_at as i64,
        }
    }
}

/// `recordInvoicePayment`'s argument.
#[derive(InputObject, Clone, Debug)]
pub struct RecordPaymentInput {
    /// `YYYY-MM-DD` — when the money arrived.
    pub date: String,
    /// GST-inclusive cents, > 0 and no more than the invoice's balance.
    pub amount_cents: i64,
    pub note: Option<String>,
}

impl From<RecordPaymentInput> for payments::RecordPaymentInput {
    fn from(i: RecordPaymentInput) -> Self {
        Self {
            date: i.date,
            amount_cents: i.amount_cents,
            note: i.note,
        }
    }
}

/// One line of a credit note: a GST-exclusive amount being credited.
#[derive(InputObject, Clone, Debug)]
pub struct CreditNoteLineInput {
    pub description: String,
    /// GST-exclusive cents, > 0.
    pub amount_cents: i64,
    #[graphql(default)]
    pub gst_free: bool,
}

/// `issueCreditNote`'s argument. Omit `lines` to credit the whole invoice
/// (only allowed when nothing has been credited against it yet).
#[derive(InputObject, Clone, Debug)]
pub struct CreditNoteInput {
    /// `YYYY-MM-DD`; on or after the invoice's issue date.
    pub issue_date: String,
    /// Why — printed on the credit note. Required.
    pub reason: String,
    pub lines: Option<Vec<CreditNoteLineInput>>,
    /// Owner only: take exactly this number instead of the next in
    /// sequence — any number no credit note in the instance has, as
    /// `finalizeInvoice(number:)` does for an invoice. For importing.
    pub number: Option<i32>,
}

impl From<CreditNoteInput> for credit_notes::CreditNoteInput {
    fn from(i: CreditNoteInput) -> Self {
        Self {
            issue_date: i.issue_date,
            reason: i.reason,
            lines: i.lines.map(|lines| {
                lines
                    .into_iter()
                    .map(|l| credit_notes::CreditNoteLineInput {
                        description: l.description,
                        amount_cents: l.amount_cents,
                        gst_free: l.gst_free,
                    })
                    .collect()
            }),
            number: i.number,
        }
    }
}

/// `sendInvoice`/`sendCreditNote`'s argument. An empty `to` means the
/// project's client email.
#[derive(InputObject, Clone, Debug, Default)]
pub struct SendDocumentInput {
    #[graphql(default)]
    pub to: Vec<String>,
    #[graphql(default)]
    pub cc: Vec<String>,
    /// An optional covering note, put above the summary in the email.
    pub message: Option<String>,
}

impl From<SendDocumentInput> for documents::SendDocumentInput {
    fn from(i: SendDocumentInput) -> Self {
        Self {
            to: i.to,
            cc: i.cc,
            message: i.message,
        }
    }
}

/// A `credit_note` row, exposed to its finance instance's members. Every
/// printable field reads the frozen snapshot.
#[derive(Debug, PartialEq)]
pub struct CreditNote<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::CreditNote,
}

impl<A: App + HasDb + Send + Sync> CreditNote<A> {
    pub fn new(rec: db::CreditNote) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }

    fn snapshot(&self) -> Result<finance::snapshot::InvoiceSnapshot> {
        credit_notes::snapshot(&self.rec)
    }
}

impl<A: App + HasDb + Send + Sync> Clone for CreditNote<A> {
    fn clone(&self) -> Self {
        Self::new(self.rec.clone())
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> CreditNote<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn number(&self) -> i32 {
        self.rec.number as i32
    }
    /// The number as printed (`CN-001`), in the instance's number format
    /// when it was issued.
    async fn display_number(&self) -> &str {
        &self.rec.display_number
    }
    /// `YYYY-MM-DD`.
    async fn issue_date(&self) -> &str {
        &self.rec.issue_date
    }
    async fn reason(&self) -> &str {
        &self.rec.reason
    }
    /// The invoice this credit note adjusts. A strongly consistent read,
    /// not the dataloader: `issueCreditNote` returns this field in the same
    /// response that just changed the invoice's balance.
    async fn invoice(&self, ctx: &Context<'_>) -> Result<Invoice<A>> {
        let app = ctx.data_unchecked::<std::sync::Arc<A>>();
        app.db()
            .get_invoice_consistent(&self.rec.invoice_id)
            .await?
            .map(Invoice::new)
            .ok_or_else(|| anyhow!("Invoice with ID {} missing", self.rec.invoice_id))
    }
    async fn project(&self, ctx: &Context<'_>) -> Result<Project<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(ProjectId(ID(self.rec.project_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
            .map(Project::new)
            .ok_or_else(|| anyhow!("Project with ID {} missing", self.rec.project_id))
    }
    /// The brand it was issued under — its invoice's.
    async fn brand(&self, ctx: &Context<'_>) -> Result<Brand> {
        load_brand::<A>(ctx, &self.rec.instance_id, self.rec.brand_id.as_deref()).await
    }
    /// "Adjustment Note" or "Credit Note".
    async fn title(&self) -> Result<String> {
        Ok(self.snapshot()?.title)
    }
    async fn bill_to(&self) -> Result<InvoiceBillToInfo> {
        Ok(self.snapshot()?.bill_to.into())
    }
    async fn seller(&self) -> Result<InvoiceSellerInfo> {
        Ok(self.snapshot()?.seller.into())
    }
    async fn lines(&self) -> Result<Vec<InvoiceLineInfo>> {
        Ok(self
            .snapshot()?
            .lines
            .into_iter()
            .map(InvoiceLineInfo::from)
            .collect())
    }
    async fn subtotal_cents(&self) -> i64 {
        self.rec.subtotal_cents
    }
    async fn gst_cents(&self) -> i64 {
        self.rec.gst_cents
    }
    /// GST-inclusive — what this takes off the invoice's balance.
    async fn total_cents(&self) -> i64 {
        self.rec.total_cents
    }
    async fn currency(&self) -> Result<String> {
        Ok(self.snapshot()?.currency)
    }
    async fn gst_registered(&self) -> Result<bool> {
        Ok(self.snapshot()?.gst_registered)
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    /// When `sendCreditNote` last mailed it; `null` if never.
    async fn sent_at(&self) -> Option<i64> {
        self.rec.sent_at.map(|t| t as i64)
    }
    async fn sent_to(&self) -> &[String] {
        &self.rec.sent_to
    }
}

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

/// `Project.financials`. Everything GST-exclusive except where named —
/// and `expensesCents`, which is what the expenses cost net of the GST
/// claimed back (the full amount for a business not registered for GST).
#[derive(SimpleObject, Clone, Debug)]
pub struct ProjectFinancialsInfo {
    /// Finalized invoices, net of credit notes.
    pub invoiced_cents: i64,
    pub invoiced_incl_gst_cents: i64,
    pub paid_cents: i64,
    pub outstanding_cents: i64,
    pub expenses_cents: i64,
    /// Billable items not yet on any invoice.
    pub unbilled_cents: i64,
    /// Invoiced − expenses.
    pub profit_cents: i64,
}

impl From<report::ProjectFinancials> for ProjectFinancialsInfo {
    fn from(f: report::ProjectFinancials) -> Self {
        Self {
            invoiced_cents: f.invoiced_cents,
            invoiced_incl_gst_cents: f.invoiced_incl_gst_cents,
            paid_cents: f.paid_cents,
            outstanding_cents: f.outstanding_cents,
            expenses_cents: f.expenses_cents,
            unbilled_cents: f.unbilled_cents,
            profit_cents: f.profit_cents,
        }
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

/// An expense's uploaded receipt. Download it with
/// `downloadExpenseReceipt`.
#[derive(SimpleObject, Clone, Debug)]
pub struct ExpenseReceiptInfo {
    /// What `downloadExpenseReceipt`/`removeExpenseReceipt` name.
    pub id: ID,
    pub filename: String,
    pub content_type: String,
    pub size: i64,
    /// Unix seconds.
    pub uploaded_at: i64,
}

impl From<&db::ExpenseReceipt> for ExpenseReceiptInfo {
    fn from(r: &db::ExpenseReceipt) -> Self {
        Self {
            id: ID(r.id.clone()),
            filename: r.filename.clone(),
            content_type: r.content_type.clone(),
            size: r.size as i64,
            uploaded_at: r.uploaded_at as i64,
        }
    }
}
