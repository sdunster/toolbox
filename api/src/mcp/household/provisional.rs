//! MCP tools for provisional household transactions (see CLAUDE.md's
//! "Provisional transactions" entry): entering a purchase from its receipt
//! before the bank's export has it, and matching it to its bank transaction
//! once that arrives.
//!
//! Like every household tool they **never send email**. A match is a proposal
//! with a confidence; undoing one, and voiding, record the user's decision.
//! Correcting a wrong figure on an open one (`update_…`) is the agent
//! fixing its own entry, so it needs no such word — which is why it exists:
//! a void is permanent.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::household::service::provisional::{
    self, Created, Matched, ProvisionalInput, ProvisionalUpdate, Waiting,
};
use crate::mcp::args::{Choice, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::inputs::{Enrichment, VERBOSE};
use super::views::{Show, field_names, transaction, transactions, txn_schema};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::write(
            "create_household_provisional_transaction",
            "Enter a purchase from its receipt",
            "Enter a purchase in a HOUSEHOLD instance from its receipt (an emailed receipt, a \
             photo) BEFORE the bank's export has it: a PROVISIONAL transaction. When you also \
             have the receipt itself to attach, use record_household_purchase instead: it does \
             this, attaches the receipt and records its lines in one call. It counts as spending \
             straight away and takes everything an imported transaction does - enrichment, a \
             split, a spread, receipts (attach_household_receipt, set_household_receipt_items) - \
             and is later matched to its bank transaction \
             (match_household_provisional_transaction). FIRST check the purchase isn't already \
             imported: when imported transactions of the same amount within a week exist, NOTHING \
             is created and they come back as `candidates` - attach the receipt to the right one \
             instead, and pass `createAnyway: true` only if none of them is this purchase. \
             `amountCents` is signed from the account's side: NEGATIVE for a purchase. Give \
             `accountId` when the receipt or the user says which card or account paid; when \
             nobody knows, leave it out and give `currency` - candidates are then looked for in \
             every account, and matching it later settles the account. Don't guess one. Give \
             `sourceRef` (the email's Message-ID, the receipt or order number) whenever there is \
             one: entering the same one again returns the first (`alreadyExists`) instead of a \
             duplicate. `enrichment` is recorded as an AI proposal with your `confidence`. Any \
             member. Sends no email.",
            create,
        )
        .returns(|| {
            wrap(
                "result",
                json!({ "type": "object", "properties": {
                    "transaction": { "type": ["object", "null"], "description": "null when \
                        nothing was created because of `candidates`." },
                    "created": { "type": "boolean" },
                    "alreadyExists": { "type": "boolean" },
                    "candidates": { "type": "array", "items": { "type": "object" },
                        "description": "Imported transactions that could already be this \
                            purchase." },
                } }),
            )
        })
        .idempotent(true),
        Tool::read(
            "list_household_provisional_transactions",
            "List provisional transactions",
            "The provisional transactions of a HOUSEHOLD instance still waiting for their bank \
             transaction, oldest first. Each has `candidates` - imported transactions of the same \
             amount within a week, closest first - and `stale`: its account's imports (for one \
             with no account, every account's in its currency) have gone a week past it and it is \
             still unmatched, so its bank transaction is probably there under another amount or \
             date (and the purchase is being counted twice) or it never reached the account. For \
             each: match it (match_household_provisional_transaction), fix a wrong figure \
             (update_household_provisional_transaction), or ask the user whether to void it. Any \
             member can read.",
            list,
        )
        .returns(|| {
            wrap(
                "provisional",
                json!({ "type": "array", "items": {
                    "type": "object", "properties": {
                        "transaction": { "type": "object" },
                        "stale": { "type": "boolean" },
                        "candidates": { "type": "array", "items": { "type": "object" } },
                    } } }),
            )
        }),
        Tool::write(
            "match_household_provisional_transaction",
            "Match a provisional transaction to its bank transaction",
            "Say that a provisional transaction and an imported one are the same purchase. The \
             IMPORTED one stays - it is the bank's fact - and takes the provisional one's \
             enrichment, split, spread and receipts; the provisional one is kept but leaves every \
             listing and total, so the purchase is counted once. The provisional one's values win \
             over a rule's or an earlier guess on the imported one, but never over a field the \
             user set or confirmed there (`kept`). The amounts must be equal in the same \
             currency; where they honestly differ (a tip, a card surcharge, a foreign purchase) \
             pass `allowAmountDifference: true` - the IMPORTED amount is the one kept and a split \
             is scaled to it (`splitsScaled`). Give an honest `confidence` (0-100). It can be \
             undone with unmatch_household_provisional_transaction. Any member. Sends no email.",
            match_to,
        )
        .short_title("Match a provisional transaction")
        .returns(|| wrap("result", match_result_schema()))
        .idempotent(true),
        Tool::write(
            "unmatch_household_provisional_transaction",
            "Undo a provisional match",
            "Record the USER'S decision that a provisional transaction and the imported one it \
             was matched to are NOT the same purchase - call it only on the user's word. The \
             imported transaction's enrichment goes back to what it was before the match \
             (anything set on it since goes with it), the provisional one is open again with its \
             own values, and the receipts that came with it return to it. Any member. Sends no \
             email.",
            unmatch,
        )
        .returns(|| wrap("result", match_result_schema())),
        Tool::write(
            "update_household_provisional_transaction",
            "Correct a provisional transaction",
            "Correct a provisional transaction IN PLACE - a wrong currency, amount, date, \
             description or account - instead of voiding it and entering it again (a void is \
             permanent and keeps the sourceRef, so the purchase couldn't be re-entered under it). \
             Only what you pass changes; the currency is never defaulted, so name it if it is the \
             thing being fixed. Only an OPEN provisional transaction can be edited: not an \
             imported one, nor one already matched or voided. Its meaning (category, merchant, \
             ...), receipts and sourceRef are untouched; a split is scaled pro rata to a new \
             amount. An exact AUD amount (set_household_aud_amounts) or a finance link that the \
             change would contradict is refused until the user has cleared it. The edit is \
             recorded in the transaction's history. This is correcting your own entry, not a \
             decision of the user's. Any member. Sends no email.",
            update,
        )
        .returns(|| wrap("transaction", json!({ "type": "object" })))
        .idempotent(true),
        Tool::write(
            "void_household_provisional_transaction",
            "Void a provisional transaction",
            "Record the USER'S decision to give up on a provisional transaction - entered by \
             mistake, a duplicate, or a purchase that never reached the account. Call it only on \
             the user's word. It is kept, with its receipts, but leaves every listing and total. \
             THERE IS NO UN-VOID. If its bank transaction exists, match it instead. Any member. \
             Sends no email.",
            void,
        )
        .returns(|| wrap("transaction", json!({ "type": "object" })))
        .destructive(true)
        .idempotent(true),
    ]
}

fn match_result_schema() -> Value {
    let fields = json!({ "type": "array", "items": { "type": "string" } });
    json!({ "type": "object", "properties": {
        "transaction": txn_schema(),
        "provisional": txn_schema(),
        "changed": { "type": "boolean", "description": "false when there was nothing to do." },
        "taken": fields.clone(),
        "kept": fields,
        "splitsScaled": { "type": "boolean" },
        "splitsDropped": { "type": "boolean" },
        "receiptsMoved": { "type": "integer" },
    } })
}

tool_args! {
    struct Create, missing: ["instanceId", "amountCents", "date", "description"] {
        instance_id: String,
        account_id: Option<String> = "The account it was paid from (list_household_accounts) - \
            where its bank transaction will turn up. Optional: leave it out when it isn't known.",
        date: String = "YYYY-MM-DD, the day of the purchase.",
        amount_cents: i64 = "Signed: negative for a purchase, positive for money back.",
        currency: Option<String> = "ISO code of the amount AS THE RECEIPT PRINTS IT. If omitted \
            it defaults to the ACCOUNT's currency, which is wrong for an AUD receipt paid on a \
            USD card: pass it whenever the receipt's currency isn't certain to be the account's. \
            Required without `accountId`. A wrong one can be fixed with \
            update_household_provisional_transaction.",
        description: String = "What it was - usually the merchant as the receipt names it. At \
            most 200 characters.",
        source_ref: Option<String> = "What it was entered from (the email's Message-ID, an order \
            number); at most 300 characters. It is an idempotency key: entering the same one \
            again returns the first transaction (`alreadyExists`) instead of a duplicate, so a \
            call that failed part-way can be repeated.",
        enrichment: Option<Enrichment> = "What it means, as in propose_household_enrichment.",
        confidence: Option<i32> = "Required with `enrichment`."
            => { "minimum": 0, "maximum": 100 },
        create_anyway: bool,
        verbose: bool = VERBOSE,
    }

    struct List {
        instance_id: String,
        verbose: bool = VERBOSE,
    }

    struct Match, missing: ["instanceId", "confidence", "provisionalTxnId", "txnId"] {
        instance_id: String,
        provisional_txn_id: String,
        txn_id: String = "The imported transaction.",
        confidence: i32 => { "minimum": 0, "maximum": 100 },
        allow_amount_difference: bool,
        verbose: bool = VERBOSE,
    }

    struct Unmatch, missing: ["instanceId", "provisionalTxnId"] {
        instance_id: String,
        provisional_txn_id: String,
        verbose: bool = VERBOSE,
    }

    struct Update, missing: ["instanceId", "txnId"] {
        instance_id: String,
        txn_id: String = "The provisional transaction.",
        account_id: Option<String> = "Move it to another account (list_household_accounts). It \
            can't be taken off.",
        date: Option<String> = "YYYY-MM-DD.",
        amount_cents: Option<i64> = "Signed: negative for a purchase.",
        currency: Option<String> = "ISO code of the amount as the receipt prints it.",
        description: Option<String> = "At most 200 characters.",
        verbose: bool = VERBOSE,
    }

    struct Void, missing: ["instanceId", "txnId"] {
        instance_id: String,
        txn_id: String,
        reason: Option<String> = "Why, in a few words (at most 200 characters).",
        verbose: bool = VERBOSE,
    }
}

async fn create(app: &impl ToolApp, who: Writer<'_>, args: Create) -> Result<Value> {
    let input = ProvisionalInput {
        account_id: args.account_id,
        date: args.date,
        amount_cents: args.amount_cents,
        currency: args.currency,
        description: args.description,
        source_ref: args.source_ref,
    };
    let made = provisional::create(
        app,
        who,
        &args.instance_id,
        &input,
        args.enrichment.map(Into::into).as_ref(),
        args.confidence,
        args.create_anyway,
    )
    .await?;
    Ok(json!({ "result": created(&made, args.verbose) }))
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let show = Show::listed(args.verbose);
    let view = |w: &Waiting| {
        let t = &w.transaction;
        let mut shown = transaction(t, show);
        shown["sourceRef"] = json!(t.manual.as_ref().and_then(|m| m.source_ref.as_deref()));
        shown["kind"] = json!(t.enrichment.kind.map(Choice::name));
        shown["category"] = json!(t.enrichment.category);
        json!({
            "stale": w.stale,
            "transaction": shown,
            "candidates": transactions(&w.candidates, show),
        })
    };
    let waiting = provisional::list(app, who, &args.instance_id).await?;
    Ok(json!({ "provisional": waiting.iter().map(view).collect::<Vec<_>>() }))
}

async fn match_to(app: &impl ToolApp, who: Writer<'_>, args: Match) -> Result<Value> {
    let m = provisional::match_to(
        app,
        who,
        &args.instance_id,
        &args.provisional_txn_id,
        &args.txn_id,
        args.confidence,
        args.allow_amount_difference,
    )
    .await?;
    Ok(json!({ "result": matched(&m, args.verbose) }))
}

async fn unmatch(app: &impl ToolApp, who: Writer<'_>, args: Unmatch) -> Result<Value> {
    let m = provisional::unmatch(app, who, &args.instance_id, &args.provisional_txn_id).await?;
    Ok(json!({ "result": matched(&m, args.verbose) }))
}

async fn update(app: &impl ToolApp, who: Writer<'_>, args: Update) -> Result<Value> {
    let changes = ProvisionalUpdate {
        account_id: args.account_id,
        date: args.date,
        amount_cents: args.amount_cents,
        currency: args.currency,
        description: args.description,
    };
    let t = provisional::update(app, who, &args.instance_id, &args.txn_id, &changes).await?;
    // Shown as listed: what it says now is what the caller was changing.
    Ok(json!({ "transaction": transaction(&t, Show::listed(args.verbose)) }))
}

async fn void(app: &impl ToolApp, who: Writer<'_>, args: Void) -> Result<Value> {
    let reason = args.reason.as_deref();
    let t = provisional::void(app, who, &args.instance_id, &args.txn_id, reason).await?;
    Ok(json!({ "transaction": transaction(&t, Show::written(args.verbose)) }))
}

/// What entering a purchase did.
pub(super) fn created(c: &Created, verbose: bool) -> Value {
    let show = Show::written(verbose);
    json!({
        "created": c.created,
        "alreadyExists": c.already_exists,
        "transaction": c.transaction.as_ref().map(|t| transaction(t, show)),
        "candidates": transactions(&c.candidates, Show::listed(verbose)),
    })
}

fn matched(m: &Matched, verbose: bool) -> Value {
    let show = Show::written(verbose);
    json!({
        "changed": m.changed,
        "taken": field_names(&m.taken),
        "kept": field_names(&m.kept),
        "splitsScaled": m.splits_scaled,
        "splitsDropped": m.splits_dropped,
        "receiptsMoved": m.receipts_moved,
        "transaction": transaction(&m.transaction, show),
        "provisional": transaction(&m.provisional, show),
    })
}
