//! Credit notes: the correction for a finalized invoice, which itself never
//! changes.

use anyhow::{Result, anyhow};

use super::invoices::{MAX_INVOICE_ITEMS, frozen_snapshot, require_invoice_member};
use super::{
    DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, brand_filter, explicit_number, invoice_changed, one,
    require_finance_instance, require_instance, split_list_cursor,
};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::finance::snapshot::InvoiceSnapshot;
use crate::page::{Page, PageRequest, fetch_limit, pagination_args};

/// Longest credit-note reason, in characters.
const MAX_CREDIT_NOTE_REASON_LEN: usize = 500;

/// One line of a credit note.
#[derive(Clone, Debug)]
pub struct CreditNoteLineInput {
    pub description: String,
    /// GST-exclusive cents, > 0.
    pub amount_cents: i64,
    pub gst_free: bool,
}

/// A credit note to issue with [`issue`].
#[derive(Clone, Debug)]
pub struct CreditNoteInput {
    /// `YYYY-MM-DD`; on or after the invoice's issue date.
    pub issue_date: String,
    /// Why — printed on the credit note. Required.
    pub reason: String,
    /// Omitted, the whole invoice is credited, which is only allowed while
    /// nothing has been credited against it.
    pub lines: Option<Vec<CreditNoteLineInput>>,
    /// Owner only: exactly this number instead of the next in sequence, for
    /// importing.
    pub number: Option<i32>,
}

/// What [`list`] is narrowed to.
#[derive(Clone, Debug, Default)]
pub struct ListCreditNotesInput {
    pub invoice_id: Option<String>,
    /// Only this brand's (`"default"` for the default brand).
    pub brand_id: Option<String>,
    pub page: PageRequest,
}

/// Issue a credit note against a finalized invoice: numbered from its own
/// sequence, frozen at once, never editable or deletable. Its total can't
/// exceed what's left uncredited, and the invoice's balance drops by it in
/// the same transaction.
pub async fn issue(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    input: CreditNoteInput,
) -> Result<db::CreditNote> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    let user = who.require_user()?;
    if invoice.status != db::InvoiceStatus::Finalized {
        return Err(ApiError::conflict("A credit note can only adjust a finalized invoice").into());
    }
    let issue_date = finance::validate_item_date(&input.issue_date).map_err(|e| anyhow!(e))?;
    if invoice
        .issue_date
        .as_deref()
        .is_some_and(|d| issue_date.as_str() < d)
    {
        return Err(anyhow!(
            "A credit note can't be dated before the invoice it adjusts"
        ));
    }
    let reason = input.reason.trim().to_string();
    if reason.is_empty() {
        return Err(anyhow!("Give a reason for the credit note"));
    }
    if reason.chars().count() > MAX_CREDIT_NOTE_REASON_LEN {
        return Err(anyhow!(
            "Reason cannot be longer than {MAX_CREDIT_NOTE_REASON_LEN} characters"
        ));
    }
    let invoice_snap = frozen_snapshot(&invoice)?;
    let lines = match &input.lines {
        None => {
            if invoice.credited_cents > 0 {
                return Err(anyhow!(
                    "This invoice already has a credit note — list the lines to credit"
                ));
            }
            finance::snapshot::full_credit_lines(&invoice_snap)
        }
        Some(lines) => {
            if lines.is_empty() || lines.len() > MAX_INVOICE_ITEMS {
                return Err(anyhow!(
                    "A credit note needs between 1 and {MAX_INVOICE_ITEMS} lines"
                ));
            }
            lines
                .iter()
                .map(|l| {
                    if l.amount_cents <= 0 {
                        return Err(anyhow!("Each line's amount must be greater than zero"));
                    }
                    finance::validate_unit_price_cents(l.amount_cents).map_err(|e| anyhow!(e))?;
                    Ok(finance::snapshot::CreditLine {
                        description: finance::validate_description(&l.description)
                            .map_err(|e| anyhow!(e))?,
                        amount_cents: l.amount_cents,
                        gst_free: l.gst_free,
                    })
                })
                .collect::<Result<Vec<_>>>()?
        }
    };
    // Check the total against what's left before spending a number on it.
    let explicit_number =
        explicit_number(user, &invoice.instance_id, input.number, "a credit note")?;
    let trial = finance::snapshot::build_credit_note_snapshot(
        &invoice_snap,
        "",
        &issue_date,
        &reason,
        &lines,
    );
    let creditable = invoice.total_cents.unwrap_or(0) - invoice.credited_cents;
    if trial.total_cents > creditable {
        return Err(anyhow!(
            "That credits {} but only {} of this invoice is left to credit",
            finance::money::format_cents(trial.total_cents),
            finance::money::format_cents(creditable.max(0))
        ));
    }

    let instance = require_instance(app, &invoice.instance_id).await?;

    // The counter's next, or the owner's explicit choice — the same
    // rules as finalizing an invoice.
    let number = match explicit_number {
        None => {
            let n = app
                .db()
                .increment_credit_note_counter(&invoice.instance_id)
                .await?;
            u32::try_from(n).unwrap_or(u32::MAX)
        }
        Some(n) => {
            if app
                .db()
                .credit_note_number_used(&invoice.instance_id, n)
                .await?
            {
                return Err(credit_note_number_used(n).into());
            }
            app.db()
                .set_last_credit_note_number(&invoice.instance_id, u64::from(n))
                .await?;
            n
        }
    };
    let display_number = instance.number_format.credit_note(number);
    let snapshot = finance::snapshot::build_credit_note_snapshot(
        &invoice_snap,
        &display_number,
        &issue_date,
        &reason,
        &lines,
    );
    let note = db::CreditNote {
        id: crate::dynamodb::new_id(),
        instance_id: invoice.instance_id.clone(),
        invoice_id: invoice.id.clone(),
        project_id: invoice.project_id.clone(),
        number,
        display_number,
        issue_date: issue_date.clone(),
        list_key: db::issued_list_key(&issue_date, number),
        reason,
        snapshot: serde_json::to_string(&snapshot)
            .map_err(|e| anyhow!("Failed to serialize credit note snapshot: {e}"))?,
        subtotal_cents: snapshot.subtotal_cents,
        gst_cents: snapshot.gst_cents,
        total_cents: snapshot.total_cents,
        created_by_user_id: user.id.to_string(),
        created_at: crate::clock::now_sec(),
        pdf_s3_key: None,
        sent_at: None,
        sent_to: Vec::new(),
        brand_id: invoice.brand_id.clone(),
    };
    let settled = if invoice.settled_date.is_none() {
        finance::ledger::settled_date(
            invoice.total_cents.unwrap_or(0),
            invoice.credited_cents + note.total_cents,
            &invoice.payments,
            &issue_date,
        )
    } else {
        None
    };
    let committed = app
        .db()
        .create_credit_note(&note, invoice.version, settled.as_deref())
        .await?;
    if !committed {
        // A counter-allocated number is now a gap, never a duplicate —
        // like an invoice number lost to a failed finalize.
        if app
            .db()
            .credit_note_number_used(&invoice.instance_id, number)
            .await?
        {
            return Err(credit_note_number_used(number).into());
        }
        return Err(invoice_changed().into());
    }
    Ok(note)
}

/// One credit note by id: `None` for one that's missing, in an instance the
/// caller isn't a member of, or in an instance that isn't a finance one,
/// alike.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::CreditNote>> {
    let user = who.require_user()?;
    let note = app.db().get_credit_note_consistent(id).await?;
    let Some(note) = note.filter(|n| user.is_member(&n.instance_id)) else {
        return Ok(None);
    };
    let is_finance = one(app.db().get_instances(&[note.instance_id.as_str()]).await?)
        .is_some_and(|i| i.kind == db::InstanceKind::Finance);
    Ok(is_finance.then_some(note))
}

/// A finance instance's credit notes, or one invoice's, in list order. An
/// invoice of another instance is `NOT_FOUND`.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    input: ListCreditNotesInput,
) -> Result<Page<db::CreditNote>> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let invoice_id = input.invoice_id.as_deref();
    if let Some(invoice_id) = invoice_id {
        one(app.db().get_invoices(&[invoice_id]).await?)
            .filter(|i| i.instance_id == instance.id)
            .ok_or_else(|| ApiError::not_found("Invoice", invoice_id))?;
    }

    let after = input.page.after.as_deref().map(decode_cursor).transpose()?;
    let has_after = after.is_some();
    let (page_size, _) = pagination_args(input.page.first, None, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE)?;
    let limit = fetch_limit(page_size)?;
    let scope = match invoice_id {
        Some(i) => db::CreditNoteScope::Invoice(i),
        None => db::CreditNoteScope::Instance(&instance.id),
    };
    let notes = app
        .db()
        .list_credit_notes(
            scope,
            brand_filter(&instance, input.brand_id.as_deref())?,
            db::ListCreditNotesPage { after, limit },
        )
        .await?;
    Ok(Page::new(notes, page_size, has_after, encode_cursor))
}

/// The credit notes issued against an invoice, highest number first; none for
/// a draft. For an invoice the caller has already been allowed to read.
pub async fn of_invoice(
    app: &(impl HasDb + Sync),
    invoice: &db::Invoice,
) -> Result<Vec<db::CreditNote>> {
    if invoice.status != db::InvoiceStatus::Finalized {
        return Ok(vec![]);
    }
    let mut notes = app
        .db()
        .list_all_credit_notes(db::CreditNoteScope::Invoice(&invoice.id))
        .await?;
    notes.sort_by_key(|n| std::cmp::Reverse(n.number));
    Ok(notes)
}

/// `{list_key}:{id}`, the position in the index the list is read from.
fn encode_cursor(n: &db::CreditNote) -> String {
    format!("{}:{}", n.list_key, n.id)
}

fn decode_cursor(cursor: &str) -> Result<db::CreditNoteCursor> {
    let (list_key, id) = split_list_cursor(cursor)?;
    Ok(db::CreditNoteCursor { list_key, id })
}

/// What a credit note prints, frozen when it was issued. For a note the
/// caller has already been allowed to read.
pub fn snapshot(note: &db::CreditNote) -> Result<InvoiceSnapshot> {
    serde_json::from_str(&note.snapshot)
        .map_err(|e| anyhow!("Credit note {} has a corrupt snapshot: {e}", note.id))
}

/// The credit-note counterpart of [`require_invoice_member`]: `NOT_FOUND`
/// for missing and not-yours alike; superusers get no access.
pub(super) async fn require_credit_note_member(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::CreditNote> {
    let user = who.require_user()?;
    let note = app.db().get_credit_note_consistent(id).await?;
    Ok(user.member_record("CreditNote", id, note, |r| &r.instance_id)?)
}

/// [`issue`]'s `CONFLICT` for a number another credit note in the instance
/// already has.
fn credit_note_number_used(number: u32) -> ApiError {
    ApiError::conflict(format!(
        "Credit note number {number} is already used in this instance"
    ))
}
