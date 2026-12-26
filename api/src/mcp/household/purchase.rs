//! `record_household_purchase`: a purchase entered from its receipt in one
//! call — the provisional transaction, the receipt on it and the receipt's
//! lines — instead of `create_household_provisional_transaction`,
//! `attach_household_receipt` and `set_household_receipt_items` one after
//! another, each repeating the instance and plumbing ids to the next.
//!
//! Like every tool here it calls the service as its caller — the same three
//! functions those tools call, in order — and **never sends email**. What it
//! adds is the joins:
//!
//!   - **Everything checkable is checked before anything is written** — the
//!     receipt's shape, and that its lines add up to its total — so the usual
//!     refusals leave nothing behind.
//!   - **A step that fails after an earlier one succeeded says so**, naming
//!     the transaction (and receipt) that exist, so the caller finishes the
//!     job with the single tool for the step that failed rather than
//!     starting again.
//!   - **Repeating it is safe.** The transaction is idempotent by
//!     `sourceRef`; when it already exists and already has a receipt, no
//!     second receipt is attached (the existing one comes back, flagged),
//!     and the lines are set again, which replaces rather than adds.
//!
//! The receipt's *file* is not sent here: upload it first with
//! `create_household_receipt_upload` (no transaction needed) and pass the
//! `key`. The bytes never pass through the model.

use anyhow::{Result, anyhow};
use serde_json::{Value, json};

use crate::access::Writer;
use crate::error::ApiError;
use crate::household::service::provisional::{self, ProvisionalInput};
use crate::household::service::receipts::{self, ItemInput};
use crate::mcp::args::{Arg, Every, Flat, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::inputs::{Enrichment, VERBOSE};
use super::provisional::created;
use super::receipts::{Details, Line};
use super::views::{self, receipt_schema};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::write(
            "record_household_purchase",
            "Record a purchase from its receipt",
            "THE way to record a purchase from its receipt in a HOUSEHOLD instance, in one call \
             instead of three: it enters the purchase as a PROVISIONAL transaction (as \
             create_household_provisional_transaction does: counted as spending at once, matched \
             later to its bank transaction), attaches the receipt to it (as \
             attach_household_receipt does) and records the receipt's lines (as \
             set_household_receipt_items does). To include the receipt's FILE, first call \
             create_household_receipt_upload (no transaction id needed), PUT the file's bytes to \
             the URL, and pass the `key` it returned in `receipt` - never send the file's bytes \
             in this call. Everything that can be checked is checked before anything is written \
             (the lines must add up to `receipt.totalCents`). As with \
             create_household_provisional_transaction: when imported transactions of the same \
             amount within a week exist, NOTHING is recorded and they come back as `candidates` - \
             attach the receipt to the right one instead (attach_household_receipt), and pass \
             `createAnyway: true` only if none of them is this purchase. `amountCents` is signed \
             from the account's side: NEGATIVE for a purchase. Give `accountId` when the receipt \
             or the user says which card or account paid (list_household_accounts takes a \
             `cardEnding` to find it); otherwise leave it out and give `currency` - don't guess \
             one. Give `sourceRef` (the email's Message-ID, the receipt or order number) whenever \
             there is one: it makes the call safe to repeat - the same one returns the first \
             transaction (`alreadyExists`), attaches no second receipt if it already has one, and \
             sets the lines again. If a later step fails, the error names what was already \
             recorded: finish with that step's own tool. `enrichment` is recorded as an AI \
             proposal with your `confidence`. Any member. Sends no email.",
            record,
        )
        .returns(|| {
            wrap(
                "result",
                json!({ "type": "object", "properties": {
                    "transaction": { "type": ["object", "null"], "description": "null when nothing was \
                        recorded because of `candidates`." },
                    "created": { "type": "boolean" },
                    "alreadyExists": { "type": "boolean" },
                    "candidates": { "type": "array", "items": { "type": "object" },
                        "description": "Imported transactions that could already be this purchase. When \
                            there are any, nothing was recorded." },
                    "receipt": { "anyOf": [receipt_schema(), { "type": "null" }] },
                    "receiptAlreadyAttached": { "type": "boolean", "description": "The transaction \
                        already had a receipt (a repeat), so `receipt` is that one and nothing new was \
                        attached." },
                } }),
            )
        })
        .idempotent(true),
    ]
}

tool_args! {
    struct Purchase, missing: ["instanceId/date/description", "amountCents"] {
        instance_id: String,
        account_id: Option<String> = "The account it was paid from. Optional: leave it out when \
            it isn't known.",
        date: String = "YYYY-MM-DD, the day of the purchase.",
        amount_cents: i64 = "Signed: negative for a purchase, positive for money back.",
        currency: Option<String> = "ISO code; defaults to the account's. Required without \
            `accountId`.",
        description: String = "What it was - usually the merchant as the receipt names it. At \
            most 200 characters.",
        source_ref: Option<String> = "What it was entered from; at most 300 characters. Entering \
            the same one again is a repeat, not a second purchase.",
        receipt: Option<GivenReceipt> = "The receipt: its file (`key` + `contentType`), what it \
            says (`text` - transcribe it in full - `merchantName`, `purchasedOn`, `totalCents`, \
            `currency`) or both, and its lines (`items`, which must add up to `totalCents`, given \
            with them).",
        enrichment: Option<Enrichment> = "What it means, as in propose_household_enrichment.",
        confidence: Option<i32> = "Required with `enrichment`."
            => { "minimum": 0, "maximum": 100 },
        create_anyway: bool,
        verbose: bool = VERBOSE,
    }

    struct ReceiptFields {
        key: Option<String> = "From create_household_receipt_upload, once the file's bytes have \
            been PUT to its URL. Needs `contentType`.",
        content_type: Option<String> = "The file's type, as given to \
            create_household_receipt_upload. Required with `key`.",
        details: Flat<Details>,
        items: Option<Every<Line>> => { "minItems": 1, "maxItems": 200 },
    }
}

/// The `receipt` argument, checked before anything is written.
#[derive(Clone, Debug)]
struct GivenReceipt(ReceiptFields);

impl Arg for GivenReceipt {
    fn schema() -> Value {
        ReceiptFields::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        if value.is_null() {
            return Ok(None);
        }
        check_receipt(value)?;
        Ok(ReceiptFields::parse(path, value)?.map(Self))
    }
}

/// That it has a file or its text, and lines that add up to its total.
fn check_receipt(r: &Value) -> Result<(), String> {
    if !r.is_object() {
        return Err("receipt must be an object".into());
    }
    let has_key = r["key"].is_string();
    if has_key && !r["contentType"].is_string() {
        return Err("receipt.contentType is required with receipt.key".into());
    }
    if !has_key && r["text"].is_null() {
        return Err(
            "A receipt needs a file (receipt.key, from create_household_receipt_upload) or its \
             text (receipt.text)"
                .into(),
        );
    }
    let items = match &r["items"] {
        Value::Null => return Ok(()),
        Value::Array(items) if items.is_empty() => {
            return Err("receipt.items can't be empty: leave it out to record no lines".into());
        }
        Value::Array(items) => items,
        _ => return Err("receipt.items must be an array".into()),
    };
    let Some(total) = r["totalCents"].as_i64() else {
        return Err(
            "receipt.totalCents is required with receipt.items: the lines must add up to it".into(),
        );
    };
    let mut sum = 0i64;
    for (n, item) in items.iter().enumerate() {
        let amount = item["amountCents"]
            .as_i64()
            .ok_or_else(|| format!("receipt.items[{n}] needs a whole-number amountCents"))?;
        sum = sum.saturating_add(amount);
    }
    if sum != total {
        return Err(format!(
            "receipt.items add up to {sum} cents but receipt.totalCents is {total}: a line was \
             misread or left out (list a discount as a negative DISCOUNT line; tax, a tip or \
             shipping only when added on top). Nothing was recorded."
        ));
    }
    Ok(())
}

/// A later step's failure, with what is already recorded.
fn partial(done: &str, step: &str, finish: &str, error: anyhow::Error) -> anyhow::Error {
    let message = format!(
        "{done} was recorded, but {step} failed. {finish} Do not call this tool again from \
         scratch for the same purchase unless you pass the same `sourceRef`.\n{error}"
    );
    match error.downcast_ref::<ApiError>() {
        Some(e) => ApiError::new(e.code, message).into(),
        None => anyhow!(message),
    }
}

async fn record(app: &impl ToolApp, who: Writer<'_>, args: Purchase) -> Result<Value> {
    let instance_id = &args.instance_id;

    // 1. The purchase.
    let input = ProvisionalInput {
        account_id: args.account_id,
        date: args.date,
        amount_cents: args.amount_cents,
        currency: args.currency,
        description: args.description,
        source_ref: args.source_ref,
    };
    let enrichment = args.enrichment.map(Into::into);
    let (confidence, anyway) = (args.confidence, args.create_anyway);
    let entered = provisional::create(
        app,
        who,
        instance_id,
        &input,
        enrichment.as_ref(),
        confidence,
        anyway,
    )
    .await?;
    let mut result = created(&entered, args.verbose);
    // With candidates nothing was created, so nothing is attached either.
    let (Some(txn), Some(GivenReceipt(given))) = (&entered.transaction, args.receipt) else {
        result["receipt"] = Value::Null;
        return Ok(json!({ "result": result }));
    };
    let done = format!("The transaction {}", txn.id);

    // 2. The receipt on it — unless a repeat finds one already there.
    let mut existing = None;
    if entered.already_exists {
        let txn_ids = std::slice::from_ref(&txn.id);
        existing = receipts::list(app, *who, instance_id, txn_ids)
            .await
            .map_err(|e| {
                partial(
                    &done,
                    "reading its receipts",
                    "Use list_household_receipts to see whether it has one, then \
                     attach_household_receipt or set_household_receipt_items.",
                    e,
                )
            })?
            .into_iter()
            .next();
    }
    result["receiptAlreadyAttached"] = json!(existing.is_some());
    let details = given.details.0.given();
    let total_cents = details.as_ref().and_then(|d| d.total_cents);
    let mut receipt = match existing {
        Some(receipt) => receipt,
        None => receipts::attach(
            app,
            who,
            instance_id,
            &txn.id,
            given.key.as_deref(),
            given.content_type.as_deref(),
            details.as_ref(),
        )
        .await
        .map_err(|e| {
            partial(
                &done,
                "attaching the receipt",
                "Fix what the error says and call attach_household_receipt with this \
                 transaction's id.",
                e,
            )
        })?,
    };

    // 3. Its lines (a replace, so safe to repeat).
    if let (Some(lines), Some(total)) = (given.items, total_cents) {
        let lines: Vec<ItemInput> = lines.0.into_iter().map(Into::into).collect();
        let receipt_id = receipt.receipt.id;
        receipt = receipts::set_items(app, who, instance_id, &receipt_id, &lines, total)
            .await
            .map_err(|e| {
                partial(
                    &format!("{done} and its receipt {receipt_id}"),
                    "recording the receipt's lines",
                    "Fix what the error says and call set_household_receipt_items with this \
                     receipt's id.",
                    e,
                )
            })?;
    }
    result["receipt"] = views::receipt(&receipt);
    Ok(json!({ "result": result }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ReceiptLineKind;

    fn read(receipt: Value) -> Result<ReceiptFields, String> {
        Ok(GivenReceipt::parse("receipt", &receipt)?.unwrap().0)
    }

    #[test]
    fn a_receipt_needs_a_file_or_text_and_a_content_type_with_a_key() {
        assert!(
            GivenReceipt::parse("receipt", &json!(null))
                .unwrap()
                .is_none()
        );
        assert!(read(json!("x")).is_err());
        assert!(read(json!({ "merchantName": "x" })).is_err());
        assert!(read(json!({ "key": "k" })).is_err());
        assert!(read(json!({ "key": "k", "contentType": "image/jpeg" })).is_ok());
        assert!(read(json!({ "text": "Total 5.00" })).is_ok());
    }

    #[test]
    fn items_must_add_up_to_the_total_before_anything_is_written() {
        let given = |total: Value, items: Value| {
            read(json!({ "text": "t", "totalCents": total, "items": items }))
        };
        let lines = json!([
            { "name": "a", "amountCents": 1200 },
            { "name": "off", "kind": "DISCOUNT", "amountCents": -200 },
        ]);
        let lines: Vec<ItemInput> = given(json!(1000), lines)
            .unwrap()
            .items
            .unwrap()
            .0
            .into_iter()
            .map(Into::into)
            .collect();
        // A line is a product unless it says otherwise.
        assert_eq!(lines[0].kind, ReceiptLineKind::Product);
        assert_eq!(lines[1].kind, ReceiptLineKind::Discount);

        let short = json!([{ "name": "a", "amountCents": 900 }]);
        let err = given(json!(1000), short.clone()).unwrap_err();
        assert!(err.contains("900") && err.contains("1000"), "{err}");
        assert!(given(json!(null), short).is_err());
        assert!(given(json!(1), json!([])).is_err());
        assert!(given(json!(1), json!([{ "name": "a" }])).is_err());
    }

    #[test]
    fn what_a_receipt_says_is_checked_before_anything_is_written() {
        let line = |more: Value| {
            let mut line = json!({ "name": "a", "amountCents": 5 });
            line.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            read(json!({ "text": "t", "totalCents": 5, "items": [line] }))
        };
        assert!(line(json!({ "unit": null })).is_ok());
        for bad in [
            json!({ "quantity": 2 }),
            json!({ "kind": "GIFT" }),
            json!({ "nmae": "b" }),
        ] {
            assert!(line(bad).is_err());
        }
        assert!(read(json!({ "text": "t", "merchantName": 5 })).is_err());
    }

    #[test]
    fn the_file_travels_by_key_never_as_bytes() {
        let props = &GivenReceipt::schema()["properties"];
        assert!(props.get("key").is_some());
        assert!(props.get("contentBase64").is_none());
    }
}
