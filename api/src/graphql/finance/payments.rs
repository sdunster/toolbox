//! Payments received against an invoice. See `finance::service::payments`.

use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::finance::service::payments;
use crate::graphql::auth::actor;

use super::invoices::Invoice;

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

pub(super) struct PaymentsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> PaymentsMutation<A> {
    /// Mark a finalized invoice paid in full on `paidDate` — a shortcut for
    /// `recordInvoicePayment` of its whole remaining balance — or, with
    /// `null`, remove every payment recorded against it. `CONFLICT` on a
    /// draft, when `paidDate` is given but nothing is owed, or if the
    /// invoice changed concurrently.
    async fn set_invoice_paid(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        paid_date: Option<String>,
    ) -> Result<Invoice<A>> {
        let invoice = payments::set_paid(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            paid_date.as_deref(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Record a payment received against a finalized invoice: `amountCents`
    /// (GST-inclusive, > 0, no more than the balance owing) on `date`. When
    /// it settles the balance the invoice becomes PAID, dated by the latest
    /// payment. `CONFLICT` on a draft, an already-settled invoice, or a
    /// concurrent change.
    async fn record_invoice_payment(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        input: RecordPaymentInput,
    ) -> Result<Invoice<A>> {
        let invoice = payments::record(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Remove one recorded payment (a mistake, a bounced transfer). The
    /// invoice goes back to UNPAID if that leaves anything owing.
    /// `NOT_FOUND` for a payment id not on this invoice.
    async fn delete_invoice_payment(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        payment_id: ID,
    ) -> Result<Invoice<A>> {
        let invoice = payments::delete(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            payment_id.as_str(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }
}
