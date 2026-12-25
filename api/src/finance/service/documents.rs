//! The PDFs of invoices and credit notes: downloaded, or emailed.
//!
//! A finalized document's PDF is rendered once from its frozen snapshot,
//! stored, and its key recorded on the row. Rendering is deterministic, so two
//! callers racing the first render each store a correct PDF of the same
//! document (`finance::pdf`).

use anyhow::{Result, anyhow};
use tracing::info;

use super::credit_notes::{self, require_credit_note_member};
use super::invoices::{draft_snapshot, frozen_snapshot, require_invoice_member};
use super::one;
use crate::access::{Actor, Writer};
use crate::app::{HasDb, HasMail, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::finance::snapshot::InvoiceSnapshot;
use crate::mail::Handler as _;
use crate::storage::Handler as _;
use crate::suppression;

/// Who to send a document to, and what to say.
#[derive(Clone, Debug, Default)]
pub struct SendDocumentInput {
    /// Empty means the project's client email.
    pub to: Vec<String>,
    pub cc: Vec<String>,
    /// An optional covering note, put above the summary in the email.
    pub message: Option<String>,
}

/// A link that downloads an invoice's PDF. A draft's is its live content,
/// watermarked, rendered afresh on every call and stored where the bucket
/// expires it after a day; it records nothing on the invoice.
///
/// Takes an [`Actor`], not a [`Writer`]: all it ever writes is a cached
/// rendering of what the caller can already read, so a read-only connection
/// may call it.
pub async fn download_invoice_pdf(
    app: &(impl HasDb + HasStorage + Sync),
    who: Actor<'_>,
    invoice_id: &str,
) -> Result<String> {
    let invoice = require_invoice_member(app, who, invoice_id).await?;
    if invoice.status == db::InvoiceStatus::Draft {
        let snapshot = draft_snapshot(app, &invoice).await?;
        let bytes = finance::pdf::render_draft_invoice_pdf(&snapshot)?;
        let filename = DRAFT_INVOICE_PDF_FILENAME;
        let key = format!(
            "invoice-drafts/{}/{}/{}/{filename}",
            invoice.instance_id,
            invoice.id,
            nanoid::nanoid!()
        );
        app.storage()
            .put_bytes(&key, &bytes, "application/pdf")
            .await?;
        return app.storage().presign_get_download(&key, filename).await;
    }
    let filename = invoice_pdf_filename(&invoice);
    let key = match invoice.pdf_s3_key.clone() {
        Some(key) => key,
        None => {
            let snapshot = frozen_snapshot(&invoice)?;
            let (key, _) = document_pdf(
                app,
                None,
                &snapshot,
                &format!("invoices/{}/{}/{filename}", invoice.instance_id, invoice.id),
            )
            .await?;
            app.db().set_invoice_pdf_key(&invoice.id, &key).await?;
            key
        }
    };
    app.storage().presign_get_download(&key, &filename).await
}

/// A link that downloads a credit note's PDF. Takes an [`Actor`] for the
/// reason [`download_invoice_pdf`] does.
pub async fn download_credit_note_pdf(
    app: &(impl HasDb + HasStorage + Sync),
    who: Actor<'_>,
    credit_note_id: &str,
) -> Result<String> {
    let note = require_credit_note_member(app, who, credit_note_id).await?;
    let filename = credit_note_pdf_filename(&note);
    let key = match note.pdf_s3_key.clone() {
        Some(key) => key,
        None => {
            let snapshot = credit_notes::snapshot(&note)?;
            let (key, _) = document_pdf(
                app,
                None,
                &snapshot,
                &format!("credit-notes/{}/{}/{filename}", note.instance_id, note.id),
            )
            .await?;
            app.db().set_credit_note_pdf_key(&note.id, &key).await?;
            key
        }
    };
    app.storage().presign_get_download(&key, &filename).await
}

/// **Sends email.** Mail a finalized invoice to the client with its PDF
/// attached (`finance::send`). Sending is the whole point, so a send failure
/// is this operation's failure, and nothing is recorded.
pub async fn send_invoice(
    app: &(impl HasDb + HasMail + HasStorage + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    input: SendDocumentInput,
) -> Result<db::Invoice> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    if invoice.status != db::InvoiceStatus::Finalized {
        return Err(ApiError::conflict("Only a finalized invoice can be sent").into());
    }
    let client_email = project_client_email(app, &invoice.project_id).await?;
    let (to, cc, message) = resolve_send_input(&input, client_email.as_deref())?;
    suppression::refuse_suppressed(app, &to, &cc, "sendInvoice").await?;
    let snapshot = frozen_snapshot(&invoice)?;
    let filename = invoice_pdf_filename(&invoice);
    let (key, bytes) = document_pdf(
        app,
        invoice.pdf_s3_key.as_deref(),
        &snapshot,
        &format!("invoices/{}/{}/{filename}", invoice.instance_id, invoice.id),
    )
    .await?;
    if invoice.pdf_s3_key.is_none() {
        app.db().set_invoice_pdf_key(&invoice.id, &key).await?;
    }
    let built = finance::send::build(
        &snapshot,
        invoice.balance_cents(),
        &bytes,
        &filename,
        &to,
        &cc,
        message.as_deref(),
    )?;
    app.mail()
        .send_raw(&built.raw, &built.to, &built.cc)
        .await
        .map_err(|e| anyhow!("Sending the invoice failed: {e}"))?;
    let now = crate::clock::now_sec();
    let mut sent_to = to.clone();
    sent_to.extend(cc);
    app.db()
        .set_invoice_sent(&invoice.id, now, &sent_to)
        .await?;
    info!(invoice_id = %invoice.id, "sent invoice");
    Ok(db::Invoice {
        sent_at: Some(now),
        sent_to,
        pdf_s3_key: Some(key),
        ..invoice
    })
}

/// **Sends email.** [`send_invoice`] for a credit note.
pub async fn send_credit_note(
    app: &(impl HasDb + HasMail + HasStorage + Sync),
    who: Writer<'_>,
    credit_note_id: &str,
    input: SendDocumentInput,
) -> Result<db::CreditNote> {
    let note = require_credit_note_member(app, *who, credit_note_id).await?;
    let client_email = project_client_email(app, &note.project_id).await?;
    let (to, cc, message) = resolve_send_input(&input, client_email.as_deref())?;
    suppression::refuse_suppressed(app, &to, &cc, "sendCreditNote").await?;
    let snapshot = credit_notes::snapshot(&note)?;
    let filename = credit_note_pdf_filename(&note);
    let (key, bytes) = document_pdf(
        app,
        note.pdf_s3_key.as_deref(),
        &snapshot,
        &format!("credit-notes/{}/{}/{filename}", note.instance_id, note.id),
    )
    .await?;
    if note.pdf_s3_key.is_none() {
        app.db().set_credit_note_pdf_key(&note.id, &key).await?;
    }
    let built = finance::send::build(
        &snapshot,
        0,
        &bytes,
        &filename,
        &to,
        &cc,
        message.as_deref(),
    )?;
    app.mail()
        .send_raw(&built.raw, &built.to, &built.cc)
        .await
        .map_err(|e| anyhow!("Sending the credit note failed: {e}"))?;
    let now = crate::clock::now_sec();
    let mut sent_to = to.clone();
    sent_to.extend(cc);
    app.db()
        .set_credit_note_sent(&note.id, now, &sent_to)
        .await?;
    Ok(db::CreditNote {
        sent_at: Some(now),
        sent_to,
        pdf_s3_key: Some(key),
        ..note
    })
}

/// Resolve a [`SendDocumentInput`]'s recipients (an empty `to` means
/// the project's client email) and covering message.
fn resolve_send_input(
    input: &SendDocumentInput,
    client_email: Option<&str>,
) -> Result<(Vec<String>, Vec<String>, Option<String>)> {
    let to = if input.to.is_empty() {
        vec![
            client_email
                .ok_or_else(|| {
                    anyhow!("This project has no client email — add one, or say who to send it to")
                })?
                .to_string(),
        ]
    } else {
        input.to.clone()
    };
    let (to, cc) = finance::send::normalize_recipients(&to, &input.cc).map_err(|e| anyhow!(e))?;
    let message =
        finance::send::validate_message(input.message.as_deref()).map_err(|e| anyhow!(e))?;
    Ok((to, cc, message))
}

/// `Invoice-008.pdf`.
fn invoice_pdf_filename(invoice: &db::Invoice) -> String {
    let display_number = invoice.display_number.as_deref().unwrap_or("unknown");
    crate::storage::sanitize_download_filename(&format!("Invoice-{display_number}.pdf"))
}

/// What a draft invoice's watermarked PDF downloads as — it has no number.
const DRAFT_INVOICE_PDF_FILENAME: &str = "Invoice-DRAFT.pdf";

/// `Credit-Note-CN-001.pdf`.
fn credit_note_pdf_filename(note: &db::CreditNote) -> String {
    crate::storage::sanitize_download_filename(&format!("Credit-Note-{}.pdf", note.display_number))
}

/// The email address a project's documents go to by default: its client's.
async fn project_client_email(
    app: &(impl HasDb + Sync),
    project_id: &str,
) -> Result<Option<String>> {
    let project = one(app.db().get_projects(&[project_id]).await?)
        .ok_or_else(|| ApiError::not_found("Project", project_id))?;
    Ok(
        one(app.db().get_clients(&[project.client_id.as_str()]).await?)
            .and_then(|c| c.fields.email),
    )
}

/// A frozen document's PDF: the cached object at `cached_key` when there is
/// one, else rendered from `snapshot` and stored at `new_key`. Returns the
/// key and the bytes; the caller records a newly stored key on its row.
async fn document_pdf(
    app: &(impl HasStorage + Sync),
    cached_key: Option<&str>,
    snapshot: &InvoiceSnapshot,
    new_key: &str,
) -> Result<(String, Vec<u8>)> {
    if let Some(key) = cached_key {
        return Ok((key.to_string(), app.storage().get_bytes(key).await?));
    }
    let bytes = finance::pdf::render_invoice_pdf(snapshot)?;
    app.storage()
        .put_bytes(new_key, &bytes, "application/pdf")
        .await?;
    Ok((new_key.to_string(), bytes))
}
