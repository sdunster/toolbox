//! What a statement import couldn't settle on its own.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::service::imports;
use crate::mcp::args::{Choice, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_household_conflicts",
            "List import conflicts",
            "What statement imports of a HOUSEHOLD instance couldn't settle on their own, newest \
             first (open ones only unless includeResolved). MISSING_IN_EXPORT: stored \
             transactions on a day the new file covers aren't in it. CHANGED: on one day the \
             file and the stored transactions differ both ways — usually the bank rewording a \
             description; the file's rows (`heldRows`) were not inserted. BALANCE_MISMATCH: the \
             file's balances don't line up with the account's other transactions. Show the user \
             `existingTransactions` beside `heldRows` and let them decide; don't resolve on your \
             own judgement. Any member can read.",
            list,
        )
        .returns(|| wrap("conflicts", json!({ "type": "array", "items": schema() }))),
        Tool::write(
            "resolve_household_conflict",
            "Resolve an import conflict",
            "Resolve one conflict from list_household_conflicts, as the user decided. IGNORE: \
             keep the stored transactions and drop any held rows (the only choice for \
             BALANCE_MISMATCH, which acknowledges it). INSERT (CHANGED only): add the held rows \
             beside the stored ones — both were real. SUPERSEDE: add the held rows, if any, and \
             supersede the stored ones — the stored ones were wrong or renamed (for \
             MISSING_IN_EXPORT: the stored ones shouldn't be there). Superseded transactions are \
             kept but hidden from every listing; nothing is deleted. IRREVERSIBLE: a resolved \
             conflict can't be reopened. Any member. Sends no email.",
            resolve,
        )
        .returns(|| wrap("conflict", schema()))
        .destructive(true)
        .idempotence_unstated(),
    ]
}

choices! {
    db::ConflictKind {
        MissingInExport => "MISSING_IN_EXPORT",
        Changed => "CHANGED",
        BalanceMismatch => "BALANCE_MISMATCH",
    }
    db::ConflictResolution {
        Ignore => "IGNORE",
        Insert => "INSERT",
        Supersede => "SUPERSEDE",
    }
}

tool_args! {
    struct List {
        instance_id: String,
        include_resolved: bool,
    }

    struct Resolve {
        id: String,
        resolution: db::ConflictResolution,
    }
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let conflicts =
        imports::list_conflicts(app, who, &args.instance_id, args.include_resolved).await?;
    Ok(json!({ "conflicts": views(app, who, &conflicts).await? }))
}

async fn resolve(app: &impl ToolApp, who: Writer<'_>, args: Resolve) -> Result<Value> {
    let conflict = imports::resolve_conflict(app, who, &args.id, args.resolution).await?;
    let conflict = views(app, *who, &[conflict]).await?;
    Ok(json!({ "conflict": conflict.first() }))
}

async fn views(
    app: &impl ToolApp,
    who: Actor<'_>,
    conflicts: &[db::HouseholdConflict],
) -> Result<Vec<Value>> {
    let existing = imports::conflicting_txns(app, who, conflicts).await?;
    let both = conflicts.iter().zip(&existing);
    Ok(both.map(|(c, existing)| view(c, existing)).collect())
}

fn view(c: &db::HouseholdConflict, existing: &[db::HouseholdTxn]) -> Value {
    let existing = existing.iter().map(|t| {
        json!({
            "id": t.id,
            "postedDate": t.posted_date,
            "amountCents": t.amount_cents,
            "description": t.raw_description,
            "balanceAfterCents": t.balance_after_cents,
        })
    });
    let held = c.held.iter().map(|row| {
        json!({
            "lineNo": row.line_no,
            "postedDate": row.posted_date,
            "amountCents": row.amount_cents,
            "description": row.raw_description,
            "balanceAfterCents": row.balance_after_cents,
        })
    });
    json!({
        "id": c.id,
        "accountId": c.account_id,
        "batchId": c.batch_id,
        "kind": c.kind.name(),
        "postedDate": c.posted_date,
        "detail": c.detail,
        "existingTransactions": existing.collect::<Vec<_>>(),
        "heldRows": held.collect::<Vec<_>>(),
        "resolved": c.resolution.is_some(),
        "resolution": c.resolution.map(Choice::name),
        "resolvedAt": c.resolved_at,
        "createdAt": c.created_at,
    })
}

fn schema() -> Value {
    let row = json!({ "type": "object", "properties": {
        "postedDate": { "type": "string" },
        "amountCents": { "type": "integer" },
        "description": { "type": "string" },
        "balanceAfterCents": { "type": ["integer", "null"] },
    } });
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "accountId": { "type": "string" },
            "batchId": { "type": "string" },
            "kind": { "type": "string", "enum": ["MISSING_IN_EXPORT", "CHANGED", "BALANCE_MISMATCH"] },
            "postedDate": { "type": ["string", "null"] },
            "detail": { "type": ["string", "null"] },
            "existingTransactions": { "type": "array", "items": row.clone() },
            "heldRows": { "type": "array", "items": row },
            "resolved": { "type": "boolean" },
            "resolution": { "type": ["string", "null"], "enum": ["IGNORE", "INSERT", "SUPERSEDE", null] },
            "resolvedAt": { "type": ["integer", "null"] },
            "createdAt": { "type": "integer" },
        },
    })
}
