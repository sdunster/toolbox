//! What ties a transaction to something else: the other side of a transfer, a
//! refund's purchase, its own parts, a finance record, an exact AUD amount.
//!
//! **Two tools take a list and make one write for each** of it, so that one
//! refused doesn't stop or undo the rest: it comes back with its `error`. Their
//! lists are read here rather than by their type ([`Unread`]), to say which
//! element is wrong and to let one without a `confidence` take the call's. All
//! of a list is checked before anything is written.

use std::marker::PhantomData;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::service::links::{self, LinkKind, Linked, SplitInput};
use crate::mcp::args::{Arg, Every, Flat, choices, tool_args, wrong_type};
use crate::mcp::typed::{Tool, ToolApp, log_failure, wrap};

use super::inputs::{Enrichment, VERBOSE};
use super::views::{Show, enriched, enriched_schema, transaction, transactions, txn_schema};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "suggest_household_transfers",
            "Suggest transfer pairs",
            "Pairs of transactions in a HOUSEHOLD instance that look like one transfer between \
             two of its accounts, among those dated `from` to `to` (at most two years): equal \
             and opposite amounts in the same currency, in different accounts, at most \
             `maxDaysApart` days apart, neither side already linked, split or given another \
             kind. Each transaction appears in at most one pair. `sharedReference` (a reference \
             both descriptions carry) is strong evidence; `alternatives` above 0 means other \
             transactions could equally pair with one side, so check with the user. Links \
             nothing - accept pairs with link_household_transfers (many at once) or \
             link_household_transfer. Any member can read.",
            suggest,
        )
        .returns(|| {
            wrap(
                "suggestions",
                json!({ "type": "object", "properties": {
                    "total": { "type": "integer", "description": "How many pairs there are in all." },
                    "suggestions": { "type": "array", "items": { "type": "object", "properties": {
                        "fromTransaction": txn_schema(),
                        "toTransaction": txn_schema(),
                        "daysApart": { "type": "integer" },
                        "sharedReference": { "type": ["string", "null"] },
                        "alternatives": { "type": "integer" },
                    } } },
                } }),
            )
        }),
        Tool::write(
            "link_household_transfer",
            "Link a transfer",
            "Link the two sides of one transfer between two accounts of a HOUSEHOLD instance: \
             money out of one, the same amount into the other (in another currency, any two \
             opposite amounts), at most 14 days apart. Each then names the other and both become \
             kind TRANSFER, category transfer.internal, so neither counts as spending or income. \
             This is a proposal like propose_household_enrichment: give an honest `confidence` \
             (0-100; below 80 it stays in the review queue), and the user confirms it with \
             confirm_household_enrichment. Refused if either side is already linked to something \
             else, is split, has a refund link, or has a kind a person or rule set to anything \
             but TRANSFER. Linking the same pair again changes nothing. A transfer to an account \
             the household hasn't imported has only one side: give it kind TRANSFER with \
             propose_household_enrichment instead. Any member. Sends no email.",
            transfer,
        )
        .returns(|| wrap("link", linked_schema()))
        .idempotent(true),
        Tool::write(
            "link_household_transfers",
            "Link several transfers",
            "link_household_transfer for up to 50 pairs at once - for accepting the pairs \
             suggest_household_transfers returned. Every rule of link_household_transfer applies \
             to each pair, and each is a proposal with its own `confidence` (or the call's, when \
             the pair gives none). Pairs are linked one by one, each on its own: a pair that is \
             refused comes back with its `error` and does not stop or undo the others, so read \
             `failed`. Linking a pair again changes nothing, so a call is safe to repeat. Any \
             member. Sends no email.",
            transfers,
        )
        .returns(|| {
            wrap(
                "links",
                json!({ "type": "object", "properties": {
                    "linked": { "type": "integer", "description": "Pairs newly linked." },
                    "unchanged": { "type": "integer", "description": "Pairs already linked like that." },
                    "failed": { "type": "integer", "description": "Pairs refused: see each `error`." },
                    "results": { "type": "array", "description": "One per pair, in order.",
                        "items": { "type": "object", "properties": {
                            "txnId": { "type": "string" },
                            "otherTxnId": { "type": "string" },
                            "changed": { "type": ["boolean", "null"] },
                            "error": { "type": ["string", "null"] },
                        } } },
                } }),
            )
        })
        .idempotent(true),
        Tool::write(
            "link_household_refund",
            "Link a refund to its purchase",
            "Link a refund (money in) to the purchase it gives money back for (money out, dated \
             on or before the refund) in a HOUSEHOLD instance, so a report can net one against \
             the other. The refund becomes kind REFUND and the purchase lists it in \
             refundedByTxnIds; a purchase's refunds in its own currency can't add up to more \
             than it. A refund in another currency (a USD card purchase reimbursed in AUD) may \
             be linked too: both amounts are kept and that limit isn't checked, so check the \
             amounts are plausible yourself. A proposal: give an honest `confidence` (0-100), \
             and the user confirms it with confirm_household_enrichment. Any member. Sends no \
             email.",
            refund,
        )
        .returns(|| wrap("link", linked_schema()))
        .idempotent(true),
        Tool::write(
            "unlink_household_transaction",
            "Remove a link",
            "Remove a transfer or refund link in a HOUSEHOLD instance - the USER'S decision that \
             it was wrong, so call it only when the user says so. TRANSFER clears both sides; \
             REFUND (give the refund's id, not the purchase's) clears the refund and its entry \
             on the purchase. Kinds and categories stay as they are and can be changed once \
             unlinked. Any member. Sends no email.",
            unlink,
        )
        .returns(|| wrap("link", linked_schema()))
        .idempotent(true),
        Tool::write(
            "split_household_transaction",
            "Split a transaction",
            "Divide one transaction of a HOUSEHOLD instance into 2-20 parts that add up to its \
             amount exactly, each signed like it (a purchase's parts are negative) and carrying \
             only the enrichment values that differ from the transaction's own - e.g. a \
             supermarket shop that was part groceries, part a gift. A part may have its own \
             `spread`, so one payment can cover two periods (or be part spread, part not); a \
             part without one takes the transaction's. Replaces an unconfirmed split; a split \
             the user confirmed is left alone and comes back in `skipped`. A proposal: give an \
             honest `confidence` (0-100). To remove a split, confirm_household_enrichment with \
             clear [\"SPLITS\"]. A linked transfer can't be split. Any member. Sends no email.",
            split,
        )
        .returns(|| wrap("result", enriched_schema()))
        .idempotent(true),
        Tool::write(
            "link_household_finance_record",
            "Link a transaction to a finance record",
            "Say that one transaction of a HOUSEHOLD instance is the bank's side of a record in \
             a FINANCE instance: `INVOICE_PAYMENT` (money in, against the finalized invoice \
             `recordId`) or `EXPENSE` (money out, the expense `recordId`). The caller must be a \
             member of both instances; a record you can't see is not found. Only the ids are \
             stored, and NOTHING changes in the finance instance - it does not record a payment \
             (that is record_invoice_payment). Find the record first with list_invoices or \
             list_expenses and check the amount and date agree. A proposal: give an honest \
             `confidence` (0-100). Replaces an unconfirmed link; one the user confirmed is left \
             alone and comes back in `skipped`. To remove it, confirm_household_enrichment with \
             clear [\"FINANCE\"]. Any member. Sends no email.",
            finance_record,
        )
        .returns(|| wrap("result", enriched_schema()))
        .idempotent(true),
        Tool::write(
            "set_household_aud_amounts",
            "Record exact AUD amounts",
            "Record what transactions in another currency came to in AUD, EXACTLY, for up to 50 \
             at once - a US card used in Australia shows only USD, while the receipt, invoice or \
             purchase confirmation says what was charged in AUD. `audCents` is that figure in \
             AUD cents, always positive (for a refund too: the sign is the transaction's own). \
             Reports then use it in place of an amount converted at the day's exchange rate, and \
             the parts of a split share it in proportion. ONLY a figure you have read from a \
             document or the user gave you: never one you converted or estimated yourself - \
             without one, leave the transaction alone and the rate is used. Refused for a \
             transaction already in AUD. A proposal: give an honest `confidence` (0-100) that \
             this is the AUD amount of this very transaction. Replaces an unconfirmed amount; \
             one the user confirmed is left alone (`skipped`). Each transaction is its own \
             write: one that is refused comes back with its `error` and does not stop the \
             others, so read `failed`. Setting the same amount again changes nothing. To remove \
             one, confirm_household_enrichment with clear [\"AUD_AMOUNT\"]. A purchase entered \
             in AUD as a provisional transaction gets this by itself when it is matched to its \
             transaction in another currency. Any member. Sends no email.",
            aud_amounts,
        )
        .returns(|| {
            wrap(
                "amounts",
                json!({ "type": "object", "properties": {
                    "set": { "type": "integer", "description": "Amounts newly set or replaced." },
                    "unchanged": { "type": "integer", "description": "Already that amount." },
                    "skipped": { "type": "integer", "description": "Left alone: the user \
                        confirmed another amount." },
                    "failed": { "type": "integer", "description": "Refused: see each `error`." },
                    "results": { "type": "array", "description": "One per transaction, in order.",
                        "items": { "type": "object", "properties": {
                            "txnId": { "type": "string" },
                            "outcome": { "type": ["string", "null"],
                                "enum": ["SET", "UNCHANGED", "SKIPPED", null] },
                            "error": { "type": ["string", "null"] },
                        } } },
                } }),
            )
        })
        .idempotent(true),
    ]
}

choices! {
    LinkKind { Transfer => "TRANSFER", Refund => "REFUND" }
}

/// At most this many pairs in one `link_household_transfers` call.
const MAX_PAIRS: usize = 50;
/// At most this many transactions in one `set_household_aud_amounts` call.
const MAX_AUD_AMOUNTS: usize = 50;

const DAYS_APART: i32 = 3;
const SUGGESTIONS: i32 = 50;

tool_args! {
    struct Suggest, missing: ["instanceId", "from", "to"] {
        instance_id: String,
        from: String = "YYYY-MM-DD.",
        to: String = "YYYY-MM-DD.",
        max_days_apart: Option<i32> => { "default": DAYS_APART, "minimum": 0, "maximum": 14 },
        limit: Option<i32> => { "default": SUGGESTIONS, "minimum": 1, "maximum": 200 },
        verbose: bool = "Return both transactions in full. By default each shows only its id, \
            account, date, amount, currency and description.",
    }

    struct Transfer, missing: ["instanceId", "txnId", "otherTxnId", "confidence"] {
        instance_id: String,
        txn_id: String,
        other_txn_id: String,
        confidence: i32 => { "minimum": 0, "maximum": 100 },
        verbose: bool = VERBOSE,
    }

    struct Transfers, missing: ["instanceId", "pairs"] {
        instance_id: String,
        pairs: Unread<Pair> => { "minItems": 1, "maxItems": MAX_PAIRS },
        confidence: Option<i64> = "For every pair that gives none of its own." => { "minimum": 0, "maximum": 100 },
    }

    #[allow(dead_code)] // only its schema is used
    struct Pair {
        txn_id: String,
        other_txn_id: String,
        confidence: Option<i64> => { "minimum": 0, "maximum": 100 },
    }

    struct Refund, missing: ["instanceId", "refundTxnId", "purchaseTxnId", "confidence"] {
        instance_id: String,
        refund_txn_id: String,
        purchase_txn_id: String,
        confidence: i32 => { "minimum": 0, "maximum": 100 },
        verbose: bool = VERBOSE,
    }

    struct Unlink, missing: ["instanceId", "txnId", "link"] {
        instance_id: String,
        txn_id: String,
        link: LinkKind,
        verbose: bool = VERBOSE,
    }

    struct Split, missing: ["instanceId", "txnId", "parts", "confidence"] {
        instance_id: String,
        txn_id: String,
        parts: Every<Part> => { "minItems": 2, "maxItems": 20 },
        confidence: i32 => { "minimum": 0, "maximum": 100 },
        verbose: bool = VERBOSE,
    }

    struct Part, reading: Exact {
        amount_cents: i64 = "This part's share, signed like the transaction's amount (negative \
            for a purchase). The parts must add up to it.",
        note: Option<String> = "What the part is, in a few words.",
        values: Flat<Enrichment>,
    }

    struct FinanceRecord, missing: ["instanceId", "txnId", "kind", "recordId", "confidence"] {
        instance_id: String = "The HOUSEHOLD instance.",
        txn_id: String,
        kind: db::FinanceLinkKind,
        record_id: String = "The invoice's or expense's id.",
        confidence: i32 => { "minimum": 0, "maximum": 100 },
        verbose: bool = VERBOSE,
    }

    struct AudAmounts, missing: ["instanceId", "amounts"] {
        instance_id: String,
        amounts: Unread<AudAmount> => { "minItems": 1, "maxItems": MAX_AUD_AMOUNTS },
        confidence: Option<i64> = "For every transaction that gives none of its own." => { "minimum": 0, "maximum": 100 },
    }

    #[allow(dead_code)] // only its schema is used
    struct AudAmount {
        txn_id: String,
        aud_cents: i64 = "AUD cents, positive." => { "minimum": 1 },
        confidence: Option<i64> => { "minimum": 0, "maximum": 100 },
    }
}

/// A list of `T`, which the tool reads itself.
#[derive(Clone, Debug)]
struct Unread<T>(Vec<Value>, PhantomData<T>);

impl<T: Arg> Arg for Unread<T> {
    fn schema() -> Value {
        Vec::<T>::schema()
    }
    fn parse(_: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(value.as_array().map(|v| Self(v.clone(), PhantomData)))
    }
}

async fn suggest(app: &impl ToolApp, who: Actor<'_>, args: Suggest) -> Result<Value> {
    let found = links::transfer_suggestions(
        app,
        who,
        &args.instance_id,
        &args.from,
        &args.to,
        args.max_days_apart.unwrap_or(DAYS_APART),
        args.limit.unwrap_or(SUGGESTIONS),
    )
    .await?;
    let show = Show::listed(args.verbose);
    let suggestions = found.suggestions.iter().map(|s| {
        json!({
            "fromTransaction": transaction(&s.from, show),
            "toTransaction": transaction(&s.to, show),
            "daysApart": s.days_apart,
            "sharedReference": s.shared_reference,
            "alternatives": s.alternatives,
        })
    });
    Ok(json!({ "suggestions": {
        "total": found.total,
        "suggestions": suggestions.collect::<Vec<_>>(),
    } }))
}

async fn transfer(app: &impl ToolApp, who: Writer<'_>, args: Transfer) -> Result<Value> {
    let (a, b) = (&args.txn_id, &args.other_txn_id);
    let done = links::transfer(app, who, &args.instance_id, a, b, args.confidence).await?;
    Ok(linked(&done, args.verbose))
}

/// `link_household_transfer`, once per pair. Both sides of a pair are one
/// write.
async fn transfers(app: &impl ToolApp, who: Writer<'_>, args: Transfers) -> Result<Value> {
    let pairs = pairs(&args.pairs.0, args.confidence)?;
    let (mut linked, mut unchanged, mut failed) = (0, 0, 0);
    let mut results = Vec::with_capacity(pairs.len());
    for (a, b, confidence) in pairs {
        let done = match in_range(confidence) {
            Ok(c) => links::transfer(app, who, &args.instance_id, a, b, c).await,
            Err(refusal) => Err(refusal),
        };
        let (changed, error) = match done {
            Ok(done) => (Some(done.changed), None),
            Err(error) => {
                log_failure("link_household_transfers", *who, &error);
                (None, Some(error.to_string()))
            }
        };
        *match changed {
            Some(true) => &mut linked,
            Some(false) => &mut unchanged,
            None => &mut failed,
        } += 1;
        results.push(json!({ "txnId": a, "otherTxnId": b, "changed": changed, "error": error }));
    }
    Ok(json!({ "links": {
        "linked": linked, "unchanged": unchanged, "failed": failed, "results": results,
    } }))
}

/// Each pair as `(txnId, otherTxnId, confidence)`, its own confidence winning
/// over the call's.
fn pairs(pairs: &[Value], confidence: Option<i64>) -> Result<Vec<(&str, &str, i64)>> {
    if pairs.is_empty() || pairs.len() > MAX_PAIRS {
        bail!("\"pairs\" takes 1 to {MAX_PAIRS} pairs");
    }
    let mut read = Vec::with_capacity(pairs.len());
    for (n, pair) in (1..).zip(pairs) {
        let own = own_or(pair, confidence).map_err(|e| anyhow!("Pair {n}: {e}"))?;
        let Some(confidence) = own else {
            bail!("Pair {n}: no \"confidence\", and the call gives none");
        };
        let Some(a) = pair["txnId"].as_str() else {
            bail!("Pair {n}: missing or invalid \"txnId\"");
        };
        let Some(b) = pair["otherTxnId"].as_str() else {
            bail!("Pair {n}: missing or invalid \"otherTxnId\"");
        };
        read.push((a, b, confidence));
    }
    Ok(read)
}

/// `item`'s confidence, or else the call's.
fn own_or(item: &Value, confidence: Option<i64>) -> std::result::Result<Option<i64>, String> {
    let own = &item["confidence"];
    if own.is_null() {
        return Ok(confidence);
    }
    let read = i64::parse("confidence", own)?;
    read.map(Some).ok_or_else(|| wrong_type("confidence"))
}

fn in_range(confidence: i64) -> Result<i32> {
    match i32::try_from(confidence) {
        Ok(confidence) => Ok(confidence),
        Err(_) => bail!("\"confidence\" is out of range"),
    }
}

async fn refund(app: &impl ToolApp, who: Writer<'_>, args: Refund) -> Result<Value> {
    let (refund, purchase) = (&args.refund_txn_id, &args.purchase_txn_id);
    let instance = &args.instance_id;
    let done = links::refund(app, who, instance, refund, purchase, args.confidence).await?;
    Ok(linked(&done, args.verbose))
}

async fn unlink(app: &impl ToolApp, who: Writer<'_>, args: Unlink) -> Result<Value> {
    let done = links::unlink(app, who, &args.instance_id, &args.txn_id, args.link).await?;
    Ok(linked(&done, args.verbose))
}

async fn split(app: &impl ToolApp, who: Writer<'_>, args: Split) -> Result<Value> {
    let parts = args.parts.0.into_iter().map(|p| SplitInput {
        amount_cents: p.amount_cents,
        note: p.note,
        values: p.values.0.into(),
    });
    let parts: Vec<_> = parts.collect();
    let (instance, txn) = (&args.instance_id, &args.txn_id);
    let done = links::split(app, who, instance, txn, &parts, args.confidence).await?;
    Ok(json!({ "result": enriched(&done, Show::written(args.verbose)) }))
}

async fn finance_record(app: &impl ToolApp, who: Writer<'_>, args: FinanceRecord) -> Result<Value> {
    let done = links::link_finance_record(
        app,
        who,
        &args.instance_id,
        &args.txn_id,
        args.kind,
        &args.record_id,
        args.confidence,
    )
    .await?;
    Ok(json!({ "result": enriched(&done, Show::written(args.verbose)) }))
}

/// `links::set_aud_amount`, once per transaction.
async fn aud_amounts(app: &impl ToolApp, who: Writer<'_>, args: AudAmounts) -> Result<Value> {
    let amounts = amounts(&args.amounts.0, args.confidence)?;
    let (mut set, mut unchanged, mut skipped, mut failed) = (0, 0, 0, 0);
    let mut results = Vec::with_capacity(amounts.len());
    for (txn, cents, confidence) in amounts {
        let done = match in_range(confidence) {
            Ok(c) => links::set_aud_amount(app, who, &args.instance_id, txn, cents, c).await,
            Err(refusal) => Err(refusal),
        };
        let (count, outcome, error) = match done {
            Ok(done) if !done.applied.is_empty() => (&mut set, Some("SET"), None),
            Ok(done) if !done.skipped.is_empty() => (&mut skipped, Some("SKIPPED"), None),
            Ok(_) => (&mut unchanged, Some("UNCHANGED"), None),
            Err(error) => {
                log_failure("set_household_aud_amounts", *who, &error);
                (&mut failed, None, Some(error.to_string()))
            }
        };
        *count += 1;
        results.push(json!({ "txnId": txn, "outcome": outcome, "error": error }));
    }
    Ok(json!({ "amounts": {
        "set": set, "unchanged": unchanged, "skipped": skipped, "failed": failed,
        "results": results,
    } }))
}

/// Each amount as `(txnId, audCents, confidence)`, its own confidence winning
/// over the call's.
fn amounts(amounts: &[Value], confidence: Option<i64>) -> Result<Vec<(&str, i64, i64)>> {
    if amounts.is_empty() || amounts.len() > MAX_AUD_AMOUNTS {
        bail!("\"amounts\" takes 1 to {MAX_AUD_AMOUNTS} transactions");
    }
    let mut read = Vec::with_capacity(amounts.len());
    for (n, amount) in (1..).zip(amounts) {
        let Some(txn) = amount["txnId"].as_str() else {
            bail!("Amount {n}: missing or invalid \"txnId\"");
        };
        let Some(cents) = amount["audCents"].as_i64() else {
            bail!("Amount {n}: missing or invalid \"audCents\" (whole AUD cents)");
        };
        let own = own_or(amount, confidence).map_err(|e| anyhow!("Amount {n}: {e}"))?;
        let Some(confidence) = own else {
            bail!("Amount {n}: no \"confidence\", and the call gives none");
        };
        read.push((txn, cents, confidence));
    }
    Ok(read)
}

fn linked(done: &Linked, verbose: bool) -> Value {
    json!({ "link": {
        "transactions": transactions(&done.txns, Show::written(verbose)),
        "changed": done.changed,
    } })
}

fn linked_schema() -> Value {
    json!({ "type": "object", "properties": {
        "transactions": { "type": "array", "items": txn_schema(), "description": "The \
            transactions involved, as they are now: only `id` unless `verbose`." },
        "changed": { "type": "boolean", "description": "false when they were already like \
            that and nothing was written." },
    } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_takes_the_calls_confidence_when_it_has_none() {
        let given = [
            json!({ "txnId": "a", "otherTxnId": "b", "confidence": 70 }),
            json!({ "txnId": "c", "otherTxnId": "d" }),
        ];
        let read = pairs(&given, Some(90)).unwrap();
        assert_eq!(read, [("a", "b", 70), ("c", "d", 90)]);
        let refusal = pairs(&given, None).unwrap_err().to_string();
        assert_eq!(
            refusal,
            "Pair 2: no \"confidence\", and the call gives none"
        );
    }

    #[test]
    fn what_is_wrong_with_a_list_is_said_of_the_element() {
        let refusal = |given: &[Value]| amounts(given, Some(90)).unwrap_err().to_string();
        let good = json!({ "txnId": "a", "audCents": 100 });
        assert!(amounts(std::slice::from_ref(&good), Some(90)).is_ok());
        assert_eq!(refusal(&[]), "\"amounts\" takes 1 to 50 transactions");
        for (bad, what) in [
            (json!("x"), "missing or invalid \"txnId\""),
            (
                json!({ "txnId": "a", "audCents": 1.5 }),
                "missing or invalid \"audCents\" (whole AUD cents)",
            ),
        ] {
            assert_eq!(refusal(&[good.clone(), bad]), format!("Amount 2: {what}"));
        }
    }
}
