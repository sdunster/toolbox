//! What happens to an invoice once it is issued: payments, and sending it.

use anyhow::Result;
use serde_json::Value;

use crate::access::Writer;
use crate::finance::service::documents::{self, SendDocumentInput};
use crate::finance::service::payments::{self, RecordPaymentInput};
use crate::mcp::args::{Flat, tool_args};
use crate::mcp::typed::{Tool, ToolApp};

use super::invoices::{detail, one_schema, summary};

pub fn set_paid_tool<A: ToolApp>() -> Tool<A> {
    Tool::write(
        "set_invoice_paid",
        "Set invoice paid date",
        "Mark a FINALIZED invoice paid in full on `paidDate` (YYYY-MM-DD) — \
             records one payment of its whole remaining balance — or remove every recorded \
             payment by omitting `paidDate`. For part-payments use record_invoice_payment. \
             Refused on a draft.",
        set_paid,
    )
    .returns(one_schema)
    .idempotent(true)
}

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::write(
            "record_invoice_payment",
            "Record invoice payment",
            "Record money received against a FINALIZED invoice: `amountCents` \
             (GST-inclusive, no more than the balance owing) on `date` (YYYY-MM-DD), with an \
             optional `note`. The invoice becomes PAID when its balance reaches zero. Sends no email.",
            record_payment,
        )
        .returns(one_schema),
        Tool::write(
            "delete_invoice_payment",
            "Delete invoice payment",
            "Remove one recorded payment (get its id from get_invoice's \
             `payments`). The invoice goes back to UNPAID if anything is then owed.",
            delete_payment,
        )
        .returns(one_schema)
        .destructive(true)
        .idempotent(true),
        Tool::write(
            "send_invoice",
            "Email invoice to client",
            "**SENDS EMAIL to the client, which cannot be unsent.** Email a \
             FINALIZED invoice with its PDF attached: to `to` (default: the project's client \
             email) and `cc`, at most 10 addresses, with an optional covering `message`. It \
             comes from the business name with replies going to the business email. Can be \
             sent again as a reminder. Only do this when the user has asked to send this \
             specific invoice, and confirm the recipients with them.",
            send_invoice,
        )
        .returns(one_schema)
        .destructive(false)
        .open_world(true),
    ]
}

tool_args! {
    struct SetPaid {
        invoice_id: String,
        paid_date: Option<String> = "YYYY-MM-DD; omit to mark unpaid.",
    }

    struct RecordPayment {
        invoice_id: String,
        date: String,
        amount_cents: i64,
        note: Option<String>,
    }

    struct DeletePayment {
        invoice_id: String,
        payment_id: String,
    }

    struct SendInvoice {
        invoice_id: String,
        email: Flat<Email>,
    }

    /// Who a document is mailed to, and what the mail says.
    pub struct Email {
        to: Vec<String>,
        cc: Vec<String>,
        message: Option<String>,
    }
}

impl From<Email> for SendDocumentInput {
    fn from(e: Email) -> Self {
        Self {
            to: e.to,
            cc: e.cc,
            message: e.message,
        }
    }
}

async fn set_paid(app: &impl ToolApp, who: Writer<'_>, args: SetPaid) -> Result<Value> {
    let paid_date = args.paid_date.as_deref();
    let invoice = payments::set_paid(app, who, &args.invoice_id, paid_date).await?;
    summary(app, *who, invoice).await
}

async fn record_payment(app: &impl ToolApp, who: Writer<'_>, args: RecordPayment) -> Result<Value> {
    let input = RecordPaymentInput {
        date: args.date,
        amount_cents: args.amount_cents,
        note: args.note,
    };
    let invoice = payments::record(app, who, &args.invoice_id, input).await?;
    detail(app, *who, invoice).await
}

async fn delete_payment(app: &impl ToolApp, who: Writer<'_>, args: DeletePayment) -> Result<Value> {
    let invoice = payments::delete(app, who, &args.invoice_id, &args.payment_id).await?;
    detail(app, *who, invoice).await
}

async fn send_invoice(app: &impl ToolApp, who: Writer<'_>, args: SendInvoice) -> Result<Value> {
    let input = args.email.0.into();
    let invoice = documents::send_invoice(app, who, &args.invoice_id, input).await?;
    summary(app, *who, invoice).await
}
