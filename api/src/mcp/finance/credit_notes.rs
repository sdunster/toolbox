//! Credit notes: how a finalized invoice is corrected.

use std::collections::HashMap;

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::finance::service::credit_notes::{
    self, CreditNoteInput, CreditNoteLineInput, ListCreditNotesInput,
};
use crate::finance::service::{documents, invoices};
use crate::finance::snapshot::InvoiceSnapshot;
use crate::mcp::args::{Flat, Paging, WholeNumber, tool_args};
use crate::mcp::typed::{Tool, ToolApp, listing, listing_schema, split_page, wrap};

use super::linked::{BrandRef, brand_ref, instance_of, required};
use super::payments::Email;
use super::{BRAND_FILTER, ByCreditNote, url_schema};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::write(
            "issue_credit_note",
            "Issue credit note",
            "**IRREVERSIBLE.** Issue a credit note (an \"Adjustment Note\" for a \
             tax invoice) against a FINALIZED invoice — the only way to correct one. It gets \
             the next credit-note number (or, owner-only, exactly `number`, for importing an \
             existing credit note — any number not already used) and can never be edited or \
             deleted. `lines` are GST-exclusive \
             amounts to credit ({description, amountCents, gstFree}); omit them to credit the \
             whole invoice (only while nothing has been credited yet). GST is added at the \
             invoice's own rate. The credit can't exceed what's left uncredited; it reduces \
             the invoice's balance and marks it PAID if that reaches zero. `issueDate` and \
             `reason` are required: confirm them with the user. Sends no email.",
            issue,
        )
        .returns(|| wrap("creditNote", credit_note_schema()))
        .destructive(true),
        Tool::read(
            "list_credit_notes",
            "List credit notes",
            "List credit notes in a FINANCE instance, newest first, optionally \
             for one invoice. Paged: pass `endCursor` as `after` for the next page.",
            list,
        )
        .returns(|| listing_schema("creditNotes", credit_note_schema())),
        Tool::read(
            "get_credit_note_pdf_url",
            "Get credit note PDF link",
            "Get a time-limited download link for a credit note's PDF. Hand it to \
             the user; don't fetch it.",
            pdf_url,
        )
        .returns(url_schema),
        Tool::write(
            "send_credit_note",
            "Email credit note to client",
            "**SENDS EMAIL to the client, which cannot be unsent.** send_invoice \
             for a credit note: emails it with its PDF to `to` (default: the project's client \
             email) and `cc`. Only when the user has asked; confirm the recipients.",
            send,
        )
        .returns(|| wrap("creditNote", credit_note_schema()))
        .destructive(false)
        .open_world(true),
    ]
}

tool_args! {
    struct IssueCreditNote {
        invoice_id: String,
        issue_date: String = "YYYY-MM-DD, not before the invoice's issue date.",
        reason: String = "Printed on the credit note.",
        number: Option<WholeNumber> = "Owner-only: use exactly this credit-note number instead of the next \
            in sequence. For importing existing credit notes; omit otherwise." => { "minimum": 1 },
        lines: Option<Vec<CreditLine>>,
    }

    /// Strict, because it can't be taken back: a misspelt `gstFree` that was
    /// ignored would credit the wrong amount for good.
    struct CreditLine, reading: Strict {
        description: String,
        amount_cents: i64,
        gst_free: Option<bool>,
    }

    struct ListCreditNotes {
        instance_id: String,
        invoice_id: Option<String>,
        brand_id: Option<String> = BRAND_FILTER,
        paging: Flat<Paging>,
    }

    struct SendCreditNote {
        credit_note_id: String,
        email: Flat<Email>,
    }
}

async fn issue(app: &impl ToolApp, who: Writer<'_>, args: IssueCreditNote) -> Result<Value> {
    let line = |l: CreditLine| CreditNoteLineInput {
        description: l.description,
        amount_cents: l.amount_cents,
        gst_free: l.gst_free.unwrap_or(false),
    };
    let input = CreditNoteInput {
        issue_date: args.issue_date,
        reason: args.reason,
        lines: args
            .lines
            .map(|lines| lines.into_iter().map(line).collect()),
        number: args.number.map(|n| n.0),
    };
    let note = credit_notes::issue(app, who, &args.invoice_id, input).await?;
    one(app, *who, note).await
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: ListCreditNotes) -> Result<Value> {
    let input = ListCreditNotesInput {
        invoice_id: args.invoice_id,
        brand_id: args.brand_id,
        page: args.paging.0.into(),
    };
    let (rows, end) = split_page(credit_notes::list(app, who, &args.instance_id, input).await?);
    let invoice_ids = rows.iter().map(|n| n.invoice_id.as_str()).collect();
    let invoices = invoices::by_ids(app, who, invoice_ids).await?;
    let notes = views(app, who, &rows, &invoices).await?;
    Ok(listing("creditNotes", notes, end))
}

async fn pdf_url(app: &impl ToolApp, who: Actor<'_>, args: ByCreditNote) -> Result<Value> {
    Ok(json!({ "url": documents::download_credit_note_pdf(app, who, &args.credit_note_id).await? }))
}

async fn send(app: &impl ToolApp, who: Writer<'_>, args: SendCreditNote) -> Result<Value> {
    let input = args.email.0.into();
    let note = documents::send_credit_note(app, who, &args.credit_note_id, input).await?;
    one(app, *who, note).await
}

/// One credit note. Its invoice is read by itself, consistently: it may have
/// been finalized a moment ago.
async fn one(app: &impl ToolApp, who: Actor<'_>, note: db::CreditNote) -> Result<Value> {
    let invoice = invoices::get(app, who, &note.invoice_id).await?;
    let invoices = invoice.into_iter().map(|i| (i.id.clone(), i)).collect();
    let rows = [note];
    let note = views(app, who, &rows, &invoices).await?.pop();
    Ok(json!({ "creditNote": note }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreditNoteView<'a> {
    id: &'a str,
    display_number: &'a str,
    issue_date: &'a str,
    reason: &'a str,
    title: String,
    subtotal_cents: i64,
    gst_cents: i64,
    total_cents: i64,
    currency: String,
    created_at: u64,
    sent_at: Option<u64>,
    sent_to: &'a [String],
    invoice: Value,
    brand: BrandRef,
    lines: Vec<Value>,
}

async fn views<'a>(
    app: &impl ToolApp,
    who: Actor<'_>,
    rows: &'a [db::CreditNote],
    invoices: &HashMap<String, db::Invoice>,
) -> Result<Vec<CreditNoteView<'a>>> {
    let Some(first) = rows.first() else {
        return Ok(vec![]);
    };
    let instance = instance_of(app, who, &first.instance_id).await?;
    rows.iter()
        .map(|note| {
            let invoice = required(invoices, "Invoice", &note.invoice_id)?;
            // What it prints was frozen when it was issued.
            let printed = credit_notes::snapshot(note)?;
            Ok(CreditNoteView {
                id: &note.id,
                display_number: &note.display_number,
                issue_date: &note.issue_date,
                reason: &note.reason,
                subtotal_cents: note.subtotal_cents,
                gst_cents: note.gst_cents,
                total_cents: note.total_cents,
                created_at: note.created_at,
                sent_at: note.sent_at,
                sent_to: &note.sent_to,
                invoice: json!({ "id": invoice.id, "displayNumber": invoice.display_number }),
                brand: brand_ref(&instance, note.brand_id.as_deref()),
                lines: lines(&printed),
                title: printed.title,
                currency: printed.currency,
            })
        })
        .collect()
}

fn lines(printed: &InvoiceSnapshot) -> Vec<Value> {
    printed
        .lines
        .iter()
        .map(|l| {
            json!({
                "description": l.description,
                "amountCents": l.amount_cents,
                "discount": l.discount,
                "gstFree": l.gst_free,
            })
        })
        .collect()
}

fn credit_note_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "displayNumber": { "type": "string", "description": "e.g. \"CN-001\"." },
            "issueDate": { "type": "string" },
            "reason": { "type": "string" },
            "title": { "type": "string", "description": "\"Adjustment Note\" or \"Credit Note\"." },
            "subtotalCents": { "type": "integer" },
            "gstCents": { "type": "integer" },
            "totalCents": { "type": "integer", "description": "GST-inclusive amount taken off the invoice's balance." },
            "currency": { "type": "string" },
            "invoice": { "type": "object" },
            "lines": { "type": "array" },
        },
    })
}
