//! `record_household_purchase`: a purchase entered from its receipt in one
//! call — the provisional transaction, the receipt on it and the receipt's
//! lines — instead of `create_household_provisional_transaction`,
//! `attach_household_receipt` and `set_household_receipt_items` one after
//! another, each repeating the instance and plumbing ids to the next.
//!
//! Like every tool here it only runs GraphQL as the caller (three documents,
//! in order, the way `link_household_transfers` runs one per pair) and
//! **never sends email**. What it adds is the joins:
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

use serde_json::{Value, json};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

use super::finance::{string_arg, wrap};
use super::household::{TXN_BRIEF_FIELDS, enrichment_props, verbose_prop, written_txn_fields};
use super::household_receipts::{
    DETAIL_ARGS, RECEIPT_FIELDS, detail_props, items_input_schema, items_with_kind, receipt_schema,
};
use super::tool::{ToolContext, ToolOutcome, missing_argument};

pub fn catalogue() -> Vec<Value> {
    let mut enrichment = enrichment_props();
    enrichment.remove("txnId");
    let mut receipt_props = detail_props();
    receipt_props.insert(
        "key".into(),
        json!({ "type": "string", "description": "From create_household_receipt_upload, once \
            the file's bytes have been PUT to its URL. Needs `contentType`." }),
    );
    receipt_props.insert(
        "contentType".into(),
        json!({ "type": "string", "description": "The file's type, as given to \
            create_household_receipt_upload. Required with `key`." }),
    );
    receipt_props.insert("items".into(), items_input_schema());
    vec![json!({
        "name": "record_household_purchase",
        "title": "Record a purchase from its receipt",
        "description": "THE way to record a purchase from its receipt in a HOUSEHOLD \
            instance, in one call instead of three: it enters the purchase as a PROVISIONAL \
            transaction (as create_household_provisional_transaction does: counted as \
            spending at once, matched later to its bank transaction), attaches the receipt \
            to it (as attach_household_receipt does) and records the receipt's lines (as \
            set_household_receipt_items does). To include the receipt's FILE, first call \
            create_household_receipt_upload (no transaction id needed), PUT the file's \
            bytes to the URL, and pass the `key` it returned in `receipt` - never send the \
            file's bytes in this call. Everything that can be checked is checked before \
            anything is written (the lines must add up to `receipt.totalCents`). As with \
            create_household_provisional_transaction: when imported transactions of the \
            same amount within a week exist, NOTHING is recorded and they come back as \
            `candidates` - attach the receipt to the right one instead \
            (attach_household_receipt), and pass `createAnyway: true` only if none of them \
            is this purchase. `amountCents` is signed from the account's side: NEGATIVE for \
            a purchase. Give `accountId` when the receipt or the user says which card or \
            account paid (list_household_accounts takes a `cardEnding` to find it); \
            otherwise leave it out and give `currency` - don't guess one. Give \
            `sourceRef` (the email's Message-ID, the receipt or order number) whenever \
            there is one: it makes the call safe to repeat - the same one returns the \
            first transaction (`alreadyExists`), attaches no second receipt if it already \
            has one, and sets the lines again. If a later step fails, the error names what \
            was already recorded: finish with that step's own tool. `enrichment` is \
            recorded as an AI proposal with your `confidence`. Any member. Sends no email.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "instanceId": { "type": "string" },
                "accountId": { "type": "string", "description": "The account it was paid \
                    from. Optional: leave it out when it isn't known." },
                "date": { "type": "string", "description": "YYYY-MM-DD, the day of the \
                    purchase." },
                "amountCents": { "type": "integer", "description": "Signed: negative for a \
                    purchase, positive for money back." },
                "currency": { "type": "string", "description": "ISO code; defaults to the \
                    account's. Required without `accountId`." },
                "description": { "type": "string", "description": "What it was - usually the \
                    merchant as the receipt names it. At most 200 characters." },
                "sourceRef": { "type": "string", "description": "What it was entered from; \
                    at most 300 characters. Entering the same one again is a repeat, not a \
                    second purchase." },
                "enrichment": { "type": "object", "properties": enrichment,
                    "description": "What it means, as in propose_household_enrichment." },
                "confidence": { "type": "integer", "minimum": 0, "maximum": 100,
                    "description": "Required with `enrichment`." },
                "receipt": { "type": "object", "properties": receipt_props,
                    "description": "The receipt: its file (`key` + `contentType`), what it \
                        says (`text` - transcribe it in full - `merchantName`, \
                        `purchasedOn`, `totalCents`, `currency`) or both, and its lines \
                        (`items`, which must add up to `totalCents`, given with them)." },
                "createAnyway": { "type": "boolean", "default": false },
                "verbose": verbose_prop(),
            },
            "required": ["instanceId", "date", "amountCents", "description"],
        },
        "outputSchema": wrap("result", json!({ "type": "object", "properties": {
            "transaction": { "type": ["object", "null"], "description": "null when nothing \
                was recorded because of `candidates`." },
            "created": { "type": "boolean" },
            "alreadyExists": { "type": "boolean" },
            "candidates": { "type": "array", "items": { "type": "object" },
                "description": "Imported transactions that could already be this purchase. \
                    When there are any, nothing was recorded." },
            "receipt": { "anyOf": [receipt_schema(), { "type": "null" }] },
            "receiptAlreadyAttached": { "type": "boolean", "description": "The transaction \
                already had a receipt (a repeat), so `receipt` is that one and nothing new \
                was attached." },
        } })),
        "annotations": { "title": "Record a purchase from its receipt", "idempotentHint": true },
    })]
}

/// What the `receipt` argument asks for, checked before anything is written.
struct ReceiptArg {
    key: Option<String>,
    content_type: Option<String>,
    details: Option<Value>,
    total_cents: Option<i64>,
    items: Option<Vec<Value>>,
}

fn parse_receipt(arguments: &Value) -> Result<Option<ReceiptArg>, String> {
    let Some(r) = arguments.get("receipt").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    if !r.is_object() {
        return Err("receipt must be an object".into());
    }
    let key = string_arg(r, "key").map(str::to_string);
    let content_type = string_arg(r, "contentType").map(str::to_string);
    if key.is_some() && content_type.is_none() {
        return Err("receipt.contentType is required with receipt.key".into());
    }
    let mut details = serde_json::Map::new();
    for name in DETAIL_ARGS {
        if let Some(v) = r.get(name).filter(|v| !v.is_null()) {
            details.insert(name.to_string(), v.clone());
        }
    }
    if key.is_none() && !details.contains_key("text") {
        return Err("A receipt needs a file (receipt.key, from \
            create_household_receipt_upload) or its text (receipt.text)"
            .into());
    }
    let total_cents = r.get("totalCents").and_then(Value::as_i64);
    let items = match r.get("items").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::Array(items)) if items.is_empty() => {
            return Err("receipt.items can't be empty: leave it out to record no lines".into());
        }
        Some(Value::Array(items)) => {
            let Some(total) = total_cents else {
                return Err(
                    "receipt.totalCents is required with receipt.items: the lines \
                    must add up to it"
                        .into(),
                );
            };
            let mut sum = 0i64;
            for (n, item) in items.iter().enumerate() {
                let amount = item
                    .get("amountCents")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| {
                        format!("receipt.items[{n}] needs a whole-number amountCents")
                    })?;
                sum = sum.saturating_add(amount);
            }
            if sum != total {
                return Err(format!(
                    "receipt.items add up to {sum} cents but receipt.totalCents is {total}: a \
                     line was misread or left out (list a discount as a negative DISCOUNT line; \
                     tax, a tip or shipping only when added on top). Nothing was recorded."
                ));
            }
            Some(items_with_kind(items))
        }
        Some(_) => return Err("receipt.items must be an array".into()),
    };
    Ok(Some(ReceiptArg {
        key,
        content_type,
        details: (!details.is_empty()).then_some(Value::Object(details)),
        total_cents,
        items,
    }))
}

/// A later step's failure, with what is already recorded.
fn partial(done: &str, step: &str, finish: &str, errors: Vec<String>) -> ToolOutcome {
    let mut messages = vec![format!(
        "{done} was recorded, but {step} failed. {finish} Do not call this tool again from \
         scratch for the same purchase unless you pass the same `sourceRef`."
    )];
    messages.extend(errors);
    ToolOutcome::Error(messages)
}

pub async fn dispatch<A>(
    ctx: &ToolContext<'_, A>,
    name: &str,
    arguments: &Value,
) -> Option<ToolOutcome>
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    if name != "record_household_purchase" {
        return None;
    }
    Some(record_purchase(ctx, arguments).await)
}

async fn record_purchase<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let (Some(instance_id), Some(date), Some(description)) = (
        string_arg(arguments, "instanceId"),
        string_arg(arguments, "date"),
        string_arg(arguments, "description"),
    ) else {
        return missing_argument("instanceId/date/description");
    };
    let Some(amount) = arguments.get("amountCents").and_then(Value::as_i64) else {
        return missing_argument("amountCents");
    };
    let receipt = match parse_receipt(arguments) {
        Ok(r) => r,
        Err(e) => return ToolOutcome::error(e),
    };
    let verbose = arguments
        .get("verbose")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let txn_fields = written_txn_fields(arguments);
    let brief = if verbose {
        txn_fields
    } else {
        TXN_BRIEF_FIELDS
    };

    // 1. The purchase.
    let doc = format!(
        "mutation McpRecordPurchase($instanceId: ID!, $input: HouseholdProvisionalInput!, \
         $enrichment: HouseholdEnrichmentInput, $confidence: Int, $anyway: Boolean!) {{ \
         createHouseholdProvisionalTransaction(instanceId: $instanceId, input: $input, \
         enrichment: $enrichment, confidence: $confidence, createAnyway: $anyway) \
         {{ created alreadyExists transaction {{ {txn_fields} }} candidates {{ {brief} }} }} }}"
    );
    let vars = json!({
        "instanceId": instance_id,
        "input": {
            "accountId": string_arg(arguments, "accountId"),
            "date": date,
            "amountCents": amount,
            "currency": string_arg(arguments, "currency"),
            "description": description,
            "sourceRef": string_arg(arguments, "sourceRef"),
        },
        "enrichment": arguments.get("enrichment").filter(|v| v.is_object()),
        "confidence": arguments.get("confidence").and_then(Value::as_i64),
        "anyway": arguments
            .get("createAnyway")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    });
    let mut result = match ctx.run(&doc, vars).await {
        Ok(mut data) => data["createHouseholdProvisionalTransaction"].take(),
        Err(e) => return ToolOutcome::Error(e),
    };
    let Some(txn_id) = result["transaction"]["id"].as_str().map(str::to_string) else {
        // Candidates: nothing was created, so nothing is attached either.
        result["receipt"] = Value::Null;
        return ToolOutcome::Ok(json!({ "result": result }));
    };
    let Some(receipt) = receipt else {
        result["receipt"] = Value::Null;
        return ToolOutcome::Ok(json!({ "result": result }));
    };
    let done = format!("The transaction {txn_id}");
    let already_exists = result["alreadyExists"].as_bool().unwrap_or(false);

    // 2. The receipt on it — unless a repeat finds one already there.
    let mut existing: Option<Value> = None;
    if already_exists {
        let doc = format!(
            "query McpRecordPurchaseReceipts($instanceId: ID!, $txnIds: [ID!]!) {{ \
             householdReceipts(instanceId: $instanceId, txnIds: $txnIds) \
             {{ {RECEIPT_FIELDS} }} }}"
        );
        match ctx
            .run(
                &doc,
                json!({ "instanceId": instance_id, "txnIds": [txn_id] }),
            )
            .await
        {
            Ok(data) => {
                existing = data["householdReceipts"]
                    .as_array()
                    .and_then(|rs| rs.first())
                    .cloned();
            }
            Err(e) => {
                return partial(
                    &done,
                    "reading its receipts",
                    "Use list_household_receipts to see whether it has one, then \
                     attach_household_receipt or set_household_receipt_items.",
                    e,
                );
            }
        }
    }
    let attached = existing.is_some();
    let mut receipt_value = match existing {
        Some(r) => r,
        None => {
            let doc = format!(
                "mutation McpRecordPurchaseAttach($instanceId: ID!, $txnId: ID!, $key: String, \
                 $contentType: String, $details: HouseholdReceiptDetailsInput) {{ \
                 attachHouseholdReceipt(instanceId: $instanceId, txnId: $txnId, key: $key, \
                 contentType: $contentType, details: $details) {{ {RECEIPT_FIELDS} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id, "txnId": txn_id,
                "key": receipt.key, "contentType": receipt.content_type,
                "details": receipt.details,
            });
            match ctx.run(&doc, vars).await {
                Ok(mut data) => data["attachHouseholdReceipt"].take(),
                Err(e) => {
                    return partial(
                        &done,
                        "attaching the receipt",
                        "Fix what the error says and call attach_household_receipt with this \
                         transaction's id.",
                        e,
                    );
                }
            }
        }
    };
    result["receiptAlreadyAttached"] = json!(attached);

    // 3. Its lines (a replace, so safe to repeat).
    if let (Some(items), Some(total)) = (&receipt.items, receipt.total_cents) {
        let Some(receipt_id) = receipt_value["id"].as_str().map(str::to_string) else {
            return ToolOutcome::error("The receipt came back without an id");
        };
        let doc = format!(
            "mutation McpRecordPurchaseItems($instanceId: ID!, $receiptId: ID!, \
             $items: [HouseholdReceiptItemInput!]!, $total: Int!) {{ \
             setHouseholdReceiptItems(instanceId: $instanceId, receiptId: $receiptId, \
             items: $items, totalCents: $total) {{ {RECEIPT_FIELDS} }} }}"
        );
        match ctx
            .run(
                &doc,
                json!({ "instanceId": instance_id, "receiptId": receipt_id,
                        "items": items, "total": total }),
            )
            .await
        {
            Ok(mut data) => receipt_value = data["setHouseholdReceiptItems"].take(),
            Err(e) => {
                return partial(
                    &format!("The transaction {txn_id} and its receipt {receipt_id}"),
                    "recording the receipt's lines",
                    "Fix what the error says and call set_household_receipt_items with this \
                     receipt's id.",
                    e,
                );
            }
        }
    }
    result["receipt"] = receipt_value;
    ToolOutcome::Ok(json!({ "result": result }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(receipt: Value) -> Value {
        json!({ "receipt": receipt })
    }

    #[test]
    fn a_receipt_needs_a_file_or_text_and_a_content_type_with_a_key() {
        assert!(parse_receipt(&json!({})).unwrap().is_none());
        assert!(parse_receipt(&args(json!({ "merchantName": "x" }))).is_err());
        assert!(parse_receipt(&args(json!({ "key": "k" }))).is_err());
        assert!(
            parse_receipt(&args(json!({ "key": "k", "contentType": "image/jpeg" })))
                .unwrap()
                .is_some()
        );
        assert!(
            parse_receipt(&args(json!({ "text": "Total 5.00" })))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn items_must_add_up_to_the_total_before_anything_is_written() {
        let ok = args(json!({ "text": "t", "totalCents": 1000, "items": [
            { "name": "a", "amountCents": 1200 },
            { "name": "off", "kind": "DISCOUNT", "amountCents": -200 },
        ] }));
        let parsed = parse_receipt(&ok).unwrap().unwrap();
        let items = parsed.items.unwrap();
        // A line is a product unless it says otherwise.
        assert_eq!(items[0]["kind"], "PRODUCT");
        assert_eq!(items[1]["kind"], "DISCOUNT");

        let short = args(json!({ "text": "t", "totalCents": 1000, "items": [
            { "name": "a", "amountCents": 900 },
        ] }));
        let err = parse_receipt(&short).err().unwrap();
        assert!(err.contains("900") && err.contains("1000"), "{err}");

        let no_total = args(json!({ "text": "t", "items": [{ "name": "a", "amountCents": 1 }] }));
        assert!(parse_receipt(&no_total).is_err());
        let empty = args(json!({ "text": "t", "totalCents": 1, "items": [] }));
        assert!(parse_receipt(&empty).is_err());
        let no_amount = args(json!({ "text": "t", "totalCents": 1, "items": [{ "name": "a" }] }));
        assert!(parse_receipt(&no_amount).is_err());
    }

    #[test]
    fn the_catalogue_names_the_tool_and_requires_the_purchase() {
        let tools = catalogue();
        assert_eq!(tools[0]["name"], "record_household_purchase");
        let required = tools[0]["inputSchema"]["required"].as_array().unwrap();
        assert_eq!(required.len(), 4);
        // The file travels by key, never as bytes.
        let props = &tools[0]["inputSchema"]["properties"]["receipt"]["properties"];
        assert!(props.get("key").is_some());
        assert!(props.get("contentBase64").is_none());
    }
}
