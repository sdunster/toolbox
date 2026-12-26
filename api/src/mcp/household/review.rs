//! What still waits for a person: the review queue, and the transactions they
//! flagged for follow-up.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::household::enrich::ReviewReason;
use crate::household::service::review;
use crate::mcp::args::{Choice, Every, Id, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::inputs::VERBOSE;
use super::views::{Show, transaction, transactions, txn_schema};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    let listed = || {
        wrap(
            "transactions",
            json!({ "type": "array", "items": txn_schema() }),
        )
    };
    vec![
        Tool::read(
            "list_household_needs_review",
            "List transactions needing review",
            "The review queue of a HOUSEHOLD instance: transactions with no `kind` yet (reason \
             NO_KIND), or with an enrichment field proposed below `belowConfidence` that nobody \
             has confirmed (LOW_CONFIDENCE). Oldest first, at most `limit`; `total` is how many \
             there are in all, and `openConflicts` how many import conflicts are open \
             (list_household_conflicts). `followUps` is how many transactions the user flagged \
             for follow-up: if it is not 0, call list_household_follow_ups and ask the user \
             about those. `provisional` is how many transactions entered from a receipt still \
             wait for their bank transaction, and `staleProvisional` how many of those have \
             waited past their account's imports: if that is not 0, call \
             list_household_provisional_transactions and match or void each. Work through the \
             queue with propose_household_enrichment, then show the user anything you were \
             unsure of. Any member can read.",
            queue,
        )
        .returns(|| {
            wrap(
                "review",
                json!({ "type": "object", "properties": {
                    "total": { "type": "integer" },
                    "openConflicts": { "type": "integer" },
                    "followUps": { "type": "integer" },
                    "provisional": { "type": "integer" },
                    "staleProvisional": { "type": "integer" },
                    "items": { "type": "array", "items": { "type": "object", "properties": {
                        "reason": { "type": "string", "enum": ReviewReason::names() },
                        "transaction": txn_schema(),
                    } } },
                } }),
            )
        }),
        Tool::read(
            "list_household_follow_ups",
            "List transactions flagged for follow-up",
            "The transactions of a HOUSEHOLD instance that the user flagged for follow-up while \
             reviewing: they did not confirm what was proposed and want to be ASKED about each \
             one (`followUp.note` says what, if they wrote one). Oldest first. For each, show \
             the user the transaction and what is proposed, ask, then act on the answer - \
             propose_household_enrichment for a better guess, or confirm_household_enrichment \
             with what the user decided - and finish with clear_household_follow_up. Any member \
             can read.",
            follow_ups,
        )
        .returns(listed),
        Tool::write(
            "flag_household_follow_up",
            "Flag transactions for follow-up",
            "Mark up to 50 transactions of a HOUSEHOLD instance as needing a conversation with \
             the user later - e.g. the user said \"come back to that one\", or you could not ask \
             about it now. `note` says what to ask (flagging again replaces it). It changes no \
             enrichment value and confirms nothing. list_household_follow_ups lists them. Any \
             member. Sends no email.",
            flag,
        )
        .returns(listed)
        .idempotent(true),
        Tool::write(
            "clear_household_follow_up",
            "Clear a follow-up flag",
            "Take the follow-up flag off up to 50 transactions of a HOUSEHOLD instance. Call it \
             only once the user has ANSWERED the question the flag stood for (and you have \
             recorded their answer), or has told you to drop it - never to tidy the list. \
             Nothing else about the transaction changes. Any member. Sends no email.",
            clear,
        )
        .returns(listed)
        .idempotent(true),
    ]
}

choices! {
    ReviewReason { NoKind => "NO_KIND", LowConfidence => "LOW_CONFIDENCE" }
}

const BELOW_CONFIDENCE: i32 = 80;
const QUEUE_LIMIT: i32 = 50;

tool_args! {
    struct Queue {
        instance_id: String,
        account_id: Option<String>,
        below_confidence: Option<i32> => {
            "default": BELOW_CONFIDENCE, "minimum": 0, "maximum": 100,
        },
        limit: Option<i32> => { "default": QUEUE_LIMIT, "minimum": 1, "maximum": 200 },
    }

    struct FollowUps {
        instance_id: String,
    }

    struct Flag, missing: ["instanceId", "txnIds"] {
        instance_id: String,
        txn_ids: Every<Id> => { "minItems": 1, "maxItems": 50 },
        note: Option<String> => { "maxLength": 500 },
        verbose: bool = VERBOSE,
    }

    struct Clear, missing: ["instanceId", "txnIds"] {
        instance_id: String,
        txn_ids: Every<Id> => { "minItems": 1, "maxItems": 50 },
        verbose: bool = VERBOSE,
    }
}

async fn queue(app: &impl ToolApp, who: Actor<'_>, args: Queue) -> Result<Value> {
    let below = args.below_confidence.unwrap_or(BELOW_CONFIDENCE);
    let limit = args.limit.unwrap_or(QUEUE_LIMIT);
    let account = args.account_id.as_deref();
    let queue = review::queue(app, who, &args.instance_id, account, below, limit).await?;
    let items = queue.items.iter().map(|(txn, reason)| {
        json!({ "reason": reason.name(), "transaction": transaction(txn, Show::Full) })
    });
    Ok(json!({ "review": {
        "total": queue.total,
        "openConflicts": queue.open_conflicts,
        "followUps": queue.follow_ups,
        "provisional": queue.provisional,
        "staleProvisional": queue.stale_provisional,
        "items": items.collect::<Vec<_>>(),
    } }))
}

async fn follow_ups(app: &impl ToolApp, who: Actor<'_>, args: FollowUps) -> Result<Value> {
    let flagged = review::follow_ups(app, who, &args.instance_id).await?;
    Ok(json!({ "transactions": transactions(&flagged, Show::Full) }))
}

async fn flag(app: &impl ToolApp, who: Writer<'_>, args: Flag) -> Result<Value> {
    let ids: Vec<String> = args.txn_ids.0.into_iter().map(|id| id.0).collect();
    let note = args.note.as_deref();
    let txns = review::set_follow_up(app, who, &args.instance_id, &ids, true, note).await?;
    Ok(json!({ "transactions": transactions(&txns, Show::written(args.verbose)) }))
}

async fn clear(app: &impl ToolApp, who: Writer<'_>, args: Clear) -> Result<Value> {
    let ids: Vec<String> = args.txn_ids.0.into_iter().map(|id| id.0).collect();
    let txns = review::set_follow_up(app, who, &args.instance_id, &ids, false, None).await?;
    Ok(json!({ "transactions": transactions(&txns, Show::written(args.verbose)) }))
}
