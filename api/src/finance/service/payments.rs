//! What has been paid against a finalized invoice.

use anyhow::{Result, anyhow};

use super::invoice_changed;
use super::invoices::require_invoice_member;
use crate::access::Writer;
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;

/// A payment to record with [`record`].
#[derive(Clone, Debug)]
pub struct RecordPaymentInput {
    /// `YYYY-MM-DD` — when the money arrived.
    pub date: String,
    /// GST-inclusive cents, > 0 and no more than the invoice's balance.
    pub amount_cents: i64,
    pub note: Option<String>,
}

/// Mark a finalized invoice paid in full on `paid_date` (one payment of its
/// whole remaining balance), or, with `None`, remove every payment recorded
/// against it.
pub async fn set_paid(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    paid_date: Option<&str>,
) -> Result<db::Invoice> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    let user_id = who.require_user()?.id;
    if invoice.status != db::InvoiceStatus::Finalized {
        return Err(ApiError::conflict("Only a finalized invoice can be marked paid").into());
    }
    let payments = match paid_date {
        Some(d) => {
            let date = finance::validate_item_date(d).map_err(|e| anyhow!(e))?;
            let balance = invoice.balance_cents();
            if balance <= 0 {
                return Err(ApiError::conflict("Invoice is already paid").into());
            }
            let mut payments = invoice.payments.clone();
            payments.push(new_payment(&date, balance, None, user_id));
            payments
        }
        None => Vec::new(),
    };
    write_payments(app, invoice, payments).await
}

/// Record a payment received against a finalized invoice.
pub async fn record(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    input: RecordPaymentInput,
) -> Result<db::Invoice> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    let user_id = who.require_user()?.id;
    if invoice.status != db::InvoiceStatus::Finalized {
        return Err(ApiError::conflict("Only a finalized invoice can take payments").into());
    }
    let date = finance::validate_item_date(&input.date).map_err(|e| anyhow!(e))?;
    let note =
        finance::ledger::validate_payment_note(input.note.as_deref()).map_err(|e| anyhow!(e))?;
    let balance = invoice.balance_cents();
    if balance <= 0 {
        return Err(ApiError::conflict("Invoice is already paid").into());
    }
    if input.amount_cents <= 0 {
        return Err(anyhow!("Amount must be greater than zero"));
    }
    if input.amount_cents > balance {
        return Err(anyhow!(
            "Amount is more than the {} still owing",
            finance::money::format_cents(balance)
        ));
    }
    if invoice.payments.len() >= finance::ledger::MAX_PAYMENTS_PER_INVOICE {
        return Err(anyhow!(
            "An invoice can have at most {} payments",
            finance::ledger::MAX_PAYMENTS_PER_INVOICE
        ));
    }
    let mut payments = invoice.payments.clone();
    payments.push(new_payment(&date, input.amount_cents, note, user_id));
    write_payments(app, invoice, payments).await
}

/// Remove one recorded payment, `NOT_FOUND` if it isn't on this invoice.
pub async fn delete(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    invoice_id: &str,
    payment_id: &str,
) -> Result<db::Invoice> {
    let invoice = require_invoice_member(app, *who, invoice_id).await?;
    if !invoice.payments.iter().any(|p| p.id == payment_id) {
        return Err(ApiError::not_found("Payment", payment_id).into());
    }
    let payments = invoice
        .payments
        .iter()
        .filter(|p| p.id != payment_id)
        .cloned()
        .collect();
    write_payments(app, invoice, payments).await
}

/// A new payment row, stamped with who recorded it and when.
fn new_payment(
    date: &str,
    amount_cents: i64,
    note: Option<String>,
    user_id: &str,
) -> db::InvoicePayment {
    db::InvoicePayment {
        id: crate::dynamodb::new_id(),
        date: date.to_string(),
        amount_cents,
        note,
        recorded_by_user_id: user_id.to_string(),
        recorded_at: crate::clock::now_sec(),
    }
}

/// Write a finalized invoice's new `payments` list, recomputing `settled_date`
/// (`finance::ledger::settled_date`) in the same conditional write, and
/// return the updated invoice. An invoice that was already settled keeps
/// its `settled_date` if it still is; one newly settled is dated by its latest
/// payment. `CONFLICT` if it changed since `invoice` was read.
async fn write_payments(
    app: &(impl HasDb + Sync),
    invoice: db::Invoice,
    payments: Vec<db::InvoicePayment>,
) -> Result<db::Invoice> {
    let fallback = invoice.settled_date.clone().unwrap_or_default();
    let settled_date = finance::ledger::settled_date(
        invoice.total_cents.unwrap_or(0),
        invoice.credited_cents,
        &payments,
        &fallback,
    )
    .map(|d| match &invoice.settled_date {
        Some(existing) => existing.clone(),
        None => d,
    })
    // Settled by credits alone with nothing to date it by.
    .map(|d| {
        if d.is_empty() {
            finance::today_utc()
        } else {
            d
        }
    });
    let committed = app
        .db()
        .set_invoice_payments(
            &invoice.id,
            invoice.version,
            &payments,
            settled_date.as_deref(),
        )
        .await?;
    if !committed {
        return Err(invoice_changed().into());
    }
    Ok(db::Invoice {
        payments,
        settled_date,
        version: invoice.version + 1,
        updated_at: crate::clock::now_sec(),
        ..invoice
    })
}
