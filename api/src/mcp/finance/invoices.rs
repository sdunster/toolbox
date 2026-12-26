//! Invoices: drafting, finalizing and reading them.

use anyhow::{Result, bail};
use futures_util::future::try_join_all;
use serde::Serialize;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::finance::service::invoices::{
    self, CreateInvoiceInput, FinalizeInvoiceInput, InvoiceFilter, ListInvoicesInput,
};
use crate::finance::service::{credit_notes, documents};
use crate::finance::snapshot::InvoiceSnapshot;
use crate::finance::{self, report};
use crate::mcp::args::{Flat, NonEmpty, OrDefault, Paging, WholeNumber, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, listing, listing_schema, split_page, wrap};

use super::items::{ItemFields, ItemView, invoice_statuses};
use super::linked::{BrandRef, Projects, brand_ref, instance_of};
use super::{BRAND_FILTER, ByInvoice, deleted_schema, url_schema};

/// Everything up to `get_invoice_pdf_url`; [`super::payments`] has the rest of
/// what can be done with an invoice.
pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_invoices",
            "List invoices",
            "List invoices in a FINANCE instance, newest first, optionally for \
             one project. `filter`: DRAFT, UNPAID (finalized, something still owed), OVERDUE \
             (unpaid and past its due date), PAID or ALL. \
             Summaries only — use `get_invoice` for the lines and seller/bill-to detail. \
             Results are paged: pass `endCursor` as `after` for the next page.",
            list_invoices,
        )
        .returns(|| listing_schema("invoices", invoice_schema())),
        Tool::read(
            "get_invoice",
            "Get invoice",
            "Fetch one invoice in full: totals, due date, payments, credit notes, \
             balance, the printed lines, seller and bill-to blocks, payment details, and its \
             current items. A FINALIZED invoice \
             shows exactly what was frozen when it was finalized; a DRAFT shows a live \
             preview that changes as items and settings change.",
            get_invoice,
        )
        .returns(one_schema),
        Tool::write(
            "create_invoice",
            "Create draft invoice",
            "Start a DRAFT invoice for a project, with its lines entered \
             directly (`newItems`), taken from the project's existing UNBILLED items \
             (`itemIds`, see `list_billable_items`), or both — at least one line in all, at \
             most 50. A draft has no number and can be freely changed or deleted (deleting \
             it returns its lines, new ones included, to UNBILLED); nothing is final until \
             `finalize_invoice`. Optional `reference` (e.g. the client's PO number, printed \
             in place of the project's) and `notes` (printed above the payment details). \
             Sends no email.",
            create_invoice,
        )
        .returns(one_schema),
        Tool::write(
            "update_invoice_details",
            "Set a draft's reference and notes",
            "Set a DRAFT invoice's own `reference` (e.g. a PO number, printed in \
             place of its project's) and `notes` (printed above the payment details). A full \
             replace: an omitted or empty one is cleared. Refused once finalized. Sends no email.",
            update_details,
        )
        .returns(one_schema)
        .idempotent(true),
        // Not idempotent: each call with `newItems` creates new lines.
        Tool::write(
            "add_invoice_items",
            "Add items to a draft invoice",
            "Add lines to a DRAFT invoice: new lines entered directly \
             (`newItems`), more of the project's UNBILLED items (`itemIds`), or both. To \
             change a line already on the draft use update_billable_item; to take one off, \
             remove_invoice_items. Refused on a finalized invoice. Sends no email.",
            add_items,
        )
        .returns(one_schema),
        Tool::write(
            "remove_invoice_items",
            "Remove items from a draft invoice",
            "Detach items from a DRAFT invoice; they go back to UNBILLED. Removing \
             every item leaves an empty draft, which can't be finalized. Refused on a \
             finalized invoice.",
            remove_items,
        )
        .returns(one_schema)
        .idempotent(true),
        Tool::write(
            "delete_invoice",
            "Delete draft invoice",
            "Delete a DRAFT invoice outright; its items go back to UNBILLED. A \
             finalized invoice can never be deleted.",
            delete_invoice,
        )
        .returns(deleted_schema)
        .destructive(true)
        .idempotent(true),
        Tool::write(
            "finalize_invoice",
            "Finalize invoice",
            "**IRREVERSIBLE.** Finalize a DRAFT invoice: assigns the next invoice \
             number, freezes everything it prints (seller, bill-to, lines, totals, currency, \
             payment details) and locks its items. There is no void and no un-finalize, and \
             the number cannot be reused. Requires the instance's finance settings to \
             already have a business name. `issueDate` (YYYY-MM-DD) is required: confirm it \
             with the user rather than guessing. Only do this when the user has explicitly \
             asked to finalize this specific invoice; check it first with `get_invoice`.\n\n\
             Importing an existing invoice: give its original `issueDate` (past dates are \
             fine) and its original `number`. `number` is owner-only and may be any number \
             no invoice in the instance already has, in any order; a used one is refused and \
             leaves the invoice a draft. Automatic numbering carries on after the highest \
             number used. Without `number`, the next number in sequence is used. The number \
             prints in the instance's CURRENT number format (prefix and padding), and the \
             seller details, GST registration and payment text printed are the instance's \
             CURRENT finance settings — set them to what the original invoice showed before \
             importing it. Refused while its discounts outweigh its charges. \
             `dueDate` defaults to issueDate + the client's (else the instance's) payment \
             terms. A mistake is corrected afterwards with issue_credit_note. Sends no email.",
            finalize_invoice,
        )
        .returns(one_schema)
        .destructive(true),
        super::payments::set_paid_tool(),
        Tool::read(
            "get_invoice_pdf_url",
            "Get invoice PDF link",
            "Get a time-limited download link for an invoice's PDF. A finalized \
             invoice's is rendered from exactly what was frozen at finalization; a draft's \
             shows its current content with DRAFT stamped across every page, for review \
             only — it is not an invoice to send. \
             The link is a presigned URL: hand it to the user, don't try to fetch it.",
            pdf_url,
        )
        .returns(url_schema),
    ]
}

choices! {
    InvoiceFilter {
        All => "ALL",
        Draft => "DRAFT",
        Unpaid => "UNPAID",
        Overdue => "OVERDUE",
        Paid => "PAID",
    }
}

/// `newItems`: lines entered directly on a draft, with the same fields as
/// `create_billable_item` but no project.
const NEW_ITEMS: &str = "Lines to enter directly on the invoice, each created already on it             (they never sit in the project's UNBILLED pool) — no need to create_billable_item             first. Same fields and rules as create_billable_item: an omitted unitPriceCents on             a CHARGE takes the project's default rate. Refused for an archived project.";

tool_args! {
    struct ListInvoices {
        instance_id: String,
        project_id: Option<String>,
        filter: OrDefault<InvoiceFilter>,
        brand_id: Option<String> = BRAND_FILTER,
        paging: Flat<Paging>,
    }

    struct CreateInvoice {
        project_id: String,
        new_items: Vec<ItemFields> = NEW_ITEMS,
        item_ids: Vec<String> = "Existing UNBILLED items of this project to put on the invoice.",
        reference: Option<String>,
        notes: Option<String>,
    }

    struct UpdateDetails {
        invoice_id: String,
        reference: Option<String>,
        notes: Option<String>,
    }

    struct AddItems {
        invoice_id: String,
        new_items: Vec<ItemFields> = NEW_ITEMS,
        item_ids: Vec<String> = "Existing UNBILLED items of the invoice's project to attach.",
    }

    struct RemoveItems {
        invoice_id: String,
        item_ids: NonEmpty<String>,
    }

    struct Finalize {
        invoice_id: String,
        issue_date: String = "YYYY-MM-DD; may be in the past.",
        number: Option<WholeNumber> = "Owner-only: use exactly this invoice number (e.g. 8 for \"INV-008\") \
            instead of the next in sequence. For importing existing invoices; omit otherwise." => { "minimum": 1 },
        due_date: Option<String> = "YYYY-MM-DD, on or after issueDate. Optional.",
    }
}

async fn list_invoices(app: &impl ToolApp, who: Actor<'_>, args: ListInvoices) -> Result<Value> {
    let input = ListInvoicesInput {
        project_id: args.project_id,
        filter: args.filter.0,
        brand_id: args.brand_id,
        page: args.paging.0.into(),
    };
    let (rows, end) = split_page(invoices::list(app, who, &args.instance_id, input).await?);
    let shown = Shown::load(app, who, rows).await?;
    Ok(listing("invoices", shown.summaries()?, end))
}

async fn get_invoice(app: &impl ToolApp, who: Actor<'_>, args: ByInvoice) -> Result<Value> {
    // Missing and not the caller's to see, alike.
    let Some(invoice) = invoices::get(app, who, &args.invoice_id).await? else {
        bail!("Invoice not found (or you are not a member of its instance)");
    };
    detail(app, who, invoice).await
}

async fn create_invoice(app: &impl ToolApp, who: Writer<'_>, args: CreateInvoice) -> Result<Value> {
    let input = CreateInvoiceInput {
        item_ids: args.item_ids,
        new_items: args.new_items.into_iter().map(Into::into).collect(),
        reference: args.reference,
        notes: args.notes,
    };
    let invoice = invoices::create(app, who, &args.project_id, input).await?;
    detail(app, *who, invoice).await
}

async fn update_details(app: &impl ToolApp, who: Writer<'_>, args: UpdateDetails) -> Result<Value> {
    let (reference, notes) = (args.reference.as_deref(), args.notes.as_deref());
    let invoice = invoices::update_details(app, who, &args.invoice_id, reference, notes).await?;
    detail(app, *who, invoice).await
}

async fn add_items(app: &impl ToolApp, who: Writer<'_>, args: AddItems) -> Result<Value> {
    let new_items: Vec<_> = args.new_items.into_iter().map(Into::into).collect();
    let invoice =
        invoices::add_items(app, who, &args.invoice_id, &args.item_ids, &new_items).await?;
    detail(app, *who, invoice).await
}

async fn remove_items(app: &impl ToolApp, who: Writer<'_>, args: RemoveItems) -> Result<Value> {
    let invoice = invoices::remove_items(app, who, &args.invoice_id, &args.item_ids.0).await?;
    detail(app, *who, invoice).await
}

async fn delete_invoice(app: &impl ToolApp, who: Writer<'_>, args: ByInvoice) -> Result<Value> {
    Ok(json!({ "deletedId": invoices::delete(app, who, &args.invoice_id).await? }))
}

async fn finalize_invoice(app: &impl ToolApp, who: Writer<'_>, args: Finalize) -> Result<Value> {
    let input = FinalizeInvoiceInput {
        issue_date: args.issue_date,
        number: args.number.map(|n| n.0),
        due_date: args.due_date,
    };
    let invoice = invoices::finalize(app, who, &args.invoice_id, input).await?;
    detail(app, *who, invoice).await
}

async fn pdf_url(app: &impl ToolApp, who: Actor<'_>, args: ByInvoice) -> Result<Value> {
    Ok(json!({ "url": documents::download_invoice_pdf(app, who, &args.invoice_id).await? }))
}

// ── What an invoice looks like ──────────────────────────────────────────────

/// Invoices with everything showing them takes: what each prints (frozen, or
/// a draft's live content, worked out once each), and the projects, clients
/// and brands they name.
pub struct Shown {
    instance: Option<db::Instance>,
    projects: Projects,
    invoices: Vec<(db::Invoice, InvoiceSnapshot)>,
    today: String,
}

impl Shown {
    /// `rows` are invoices of one instance, which the caller may read.
    pub async fn load(app: &impl ToolApp, who: Actor<'_>, rows: Vec<db::Invoice>) -> Result<Self> {
        let instance = match rows.first() {
            Some(first) => Some(instance_of(app, who, &first.instance_id).await?),
            None => None,
        };
        let project_ids = rows.iter().map(|i| i.project_id.as_str()).collect();
        let projects = Projects::with_clients(app, who, project_ids).await?;
        let snapshots = try_join_all(rows.iter().map(|i| invoices::snapshot(app, i))).await?;
        Ok(Self {
            instance,
            projects,
            invoices: rows.into_iter().zip(snapshots).collect(),
            today: finance::today_utc(),
        })
    }

    pub fn summaries(&self) -> Result<Vec<InvoiceSummary<'_>>> {
        let Some(instance) = &self.instance else {
            return Ok(vec![]);
        };
        self.invoices
            .iter()
            .map(|(invoice, snapshot)| self.summary(instance, invoice, snapshot))
            .collect()
    }

    fn summary<'a>(
        &'a self,
        instance: &db::Instance,
        invoice: &'a db::Invoice,
        snapshot: &'a InvoiceSnapshot,
    ) -> Result<InvoiceSummary<'a>> {
        let project = self.projects.project(&invoice.project_id)?;
        let client = self.projects.client_of(project)?;
        // A draft goes out under whatever its project's brand is by then.
        let brand_id = match invoice.status {
            db::InvoiceStatus::Finalized => &invoice.brand_id,
            db::InvoiceStatus::Draft => &project.brand_id,
        };
        Ok(InvoiceSummary {
            id: &invoice.id,
            status: invoice.status.as_str().to_ascii_uppercase(),
            number: invoice.number,
            display_number: invoice.display_number.as_deref(),
            issue_date: invoice.issue_date.as_deref(),
            due_date: invoice.due_date.as_deref(),
            paid_date: invoice.settled_date.as_deref(),
            overdue: invoice.is_overdue(&self.today),
            days_overdue: days_overdue(invoice, &self.today),
            title: &snapshot.title,
            reference: snapshot.reference.as_deref(),
            subtotal_cents: snapshot.subtotal_cents,
            gst_cents: snapshot.gst_cents,
            total_cents: snapshot.total_cents,
            paid_cents: invoice.paid_cents(),
            credited_cents: invoice.credited_cents,
            balance_cents: invoice.balance_cents(),
            currency: &snapshot.currency,
            created_at: invoice.created_at,
            finalized_at: invoice.finalized_at,
            sent_at: invoice.sent_at,
            project: InvoiceProject {
                id: &project.id,
                name: &project.name,
                client: InvoiceClient {
                    id: &client.id,
                    name: &client.fields.name,
                    email: None,
                },
            },
            brand: brand_ref(instance, brand_id.as_deref()),
        })
    }
}

/// Whole days past due while unpaid; `None` when it isn't overdue.
pub fn days_overdue(invoice: &db::Invoice, today: &str) -> Option<i64> {
    let due = invoice.due_date.as_deref()?;
    invoice
        .is_overdue(today)
        .then(|| report::days_between(due, today))
}

/// An invoice as a list shows it: what `set_invoice_paid` and `send_invoice`
/// return too.
pub async fn summary(app: &impl ToolApp, who: Actor<'_>, invoice: db::Invoice) -> Result<Value> {
    let shown = Shown::load(app, who, vec![invoice]).await?;
    Ok(json!({ "invoice": shown.summaries()?.pop() }))
}

/// An invoice in full: what most of the invoice tools return.
pub async fn detail(app: &impl ToolApp, who: Actor<'_>, invoice: db::Invoice) -> Result<Value> {
    let items = invoices::items(app, &invoice).await?;
    let statuses = invoice_statuses(app, who, &items, Some(&invoice)).await?;
    let credit_notes = credit_notes::of_invoice(app, &invoice).await?;
    let shown = Shown::load(app, who, vec![invoice]).await?;

    let mut detail = None;
    for (mut summary, (invoice, snapshot)) in shown.summaries()?.into_iter().zip(&shown.invoices) {
        let project = shown.projects.project(&invoice.project_id)?;
        let client = shown.projects.client_of(project)?;
        summary.project.client.email = Some(client.fields.email.as_deref());
        let mut payments: Vec<_> = invoice.payments.iter().map(PaymentView::from).collect();
        payments.sort_by_key(|p| p.date);
        detail = Some(InvoiceDetail {
            summary,
            own_reference: invoice.reference.as_deref(),
            notes: invoice.notes.as_deref(),
            totals_problem: match invoice.status {
                db::InvoiceStatus::Finalized => None,
                db::InvoiceStatus::Draft => finance::snapshot::check_discounts(snapshot).err(),
            },
            gst_registered: snapshot.gst_registered,
            payment_details: snapshot.payment_details.as_deref(),
            sent_to: &invoice.sent_to,
            bill_to: json!({
                "name": snapshot.bill_to.name,
                "abn": snapshot.bill_to.abn,
                "address": snapshot.bill_to.address,
            }),
            seller: json!({
                "name": snapshot.seller.name,
                "legalName": snapshot.seller.legal_name,
                "abn": snapshot.seller.abn,
                "address": snapshot.seller.address,
                "phone": snapshot.seller.phone,
                "email": snapshot.seller.email,
            }),
            lines: snapshot
                .lines
                .iter()
                .map(|l| {
                    json!({
                        "date": l.date,
                        "description": l.description,
                        "quantity": l.quantity,
                        "unit": l.unit,
                        "unitPriceCents": l.unit_price_cents,
                        "amountCents": l.amount_cents,
                        "discount": l.discount,
                        "gstFree": l.gst_free,
                    })
                })
                .collect(),
            items: items.iter().map(|i| ItemView::new(i, &statuses)).collect(),
            payments,
            credit_notes: credit_notes
                .iter()
                .map(|n| {
                    json!({
                        "id": n.id,
                        "displayNumber": n.display_number,
                        "issueDate": n.issue_date,
                        "reason": n.reason,
                        "totalCents": n.total_cents,
                    })
                })
                .collect(),
        });
    }
    Ok(json!({ "invoice": detail }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceSummary<'a> {
    id: &'a str,
    status: String,
    number: Option<u32>,
    display_number: Option<&'a str>,
    issue_date: Option<&'a str>,
    due_date: Option<&'a str>,
    paid_date: Option<&'a str>,
    overdue: bool,
    days_overdue: Option<i64>,
    title: &'a str,
    reference: Option<&'a str>,
    subtotal_cents: i64,
    gst_cents: i64,
    total_cents: i64,
    paid_cents: i64,
    credited_cents: i64,
    balance_cents: i64,
    currency: &'a str,
    created_at: u64,
    finalized_at: Option<u64>,
    sent_at: Option<u64>,
    project: InvoiceProject<'a>,
    brand: BrandRef,
}

#[derive(Serialize)]
struct InvoiceProject<'a> {
    id: &'a str,
    name: &'a str,
    client: InvoiceClient<'a>,
}

#[derive(Serialize)]
struct InvoiceClient<'a> {
    id: &'a str,
    name: &'a str,
    /// Only in an invoice's detail, where it is `null` if there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<Option<&'a str>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InvoiceDetail<'a> {
    #[serde(flatten)]
    summary: InvoiceSummary<'a>,
    own_reference: Option<&'a str>,
    notes: Option<&'a str>,
    totals_problem: Option<String>,
    gst_registered: bool,
    payment_details: Option<&'a str>,
    sent_to: &'a [String],
    bill_to: Value,
    seller: Value,
    lines: Vec<Value>,
    items: Vec<ItemView<'a>>,
    /// Oldest first.
    payments: Vec<PaymentView<'a>>,
    credit_notes: Vec<Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PaymentView<'a> {
    id: &'a str,
    date: &'a str,
    amount_cents: i64,
    note: Option<&'a str>,
}

impl<'a> From<&'a db::InvoicePayment> for PaymentView<'a> {
    fn from(p: &'a db::InvoicePayment) -> Self {
        Self {
            id: &p.id,
            date: &p.date,
            amount_cents: p.amount_cents,
            note: p.note.as_deref(),
        }
    }
}

/// The schema of one invoice's result, in full or not.
pub fn one_schema() -> Value {
    wrap("invoice", invoice_schema())
}

fn invoice_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "status": { "type": "string", "enum": ["DRAFT", "FINALIZED"] },
            "number": { "type": ["integer", "null"], "description": "Null for a draft." },
            "displayNumber": { "type": ["string", "null"], "description": "As printed, in the instance's number format when finalized, e.g. \"INV-0008\"; null for a draft." },
            "issueDate": { "type": ["string", "null"], "description": "YYYY-MM-DD; null for a draft." },
            "dueDate": { "type": ["string", "null"], "description": "YYYY-MM-DD; null for a draft." },
            "paidDate": { "type": ["string", "null"], "description": "YYYY-MM-DD the balance reached zero (payments and credit notes); null while anything is owed." },
            "overdue": { "type": "boolean" },
            "daysOverdue": { "type": ["integer", "null"] },
            "paidCents": { "type": "integer" },
            "creditedCents": { "type": "integer", "description": "Sum of its credit notes, GST-inclusive." },
            "balanceCents": { "type": "integer", "description": "total - credited - paid." },
            "sentAt": { "type": ["integer", "null"], "description": "Unix seconds send_invoice last mailed it." },
            "title": { "type": "string" },
            "reference": { "type": ["string", "null"], "description": "The reference printed: the invoice's own, else its project's." },
            "ownReference": { "type": ["string", "null"], "description": "The invoice's own reference (e.g. a PO number); null when it prints its project's." },
            "notes": { "type": ["string", "null"], "description": "Printed above the payment details." },
            "totalsProblem": { "type": ["string", "null"], "description": "Why this draft can't be finalized as it stands (its discounts outweigh its charges), else null." },
            "subtotalCents": { "type": "integer" },
            "gstCents": { "type": "integer" },
            "totalCents": { "type": "integer" },
            "currency": { "type": "string" },
            "createdAt": { "type": "integer" },
            "finalizedAt": { "type": ["integer", "null"] },
            "project": { "type": "object" },
            "brand": { "type": "object", "description": "The brand it goes out under." },
        },
    })
}
