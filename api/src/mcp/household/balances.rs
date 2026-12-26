//! Balances read off a statement, and whether the transactions agree.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::service::balances::{self, EvaluatedCheck};
use crate::mcp::args::{Choice, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::write(
            "record_household_balance",
            "Record a statement balance",
            "Record an account's closing balance on a day, as a statement or the bank's app \
             shows it, and learn whether the imported transactions agree. `balanceCents` is \
             integer cents, signed from the account's perspective: money owed (a loan, a credit \
             card) is NEGATIVE. Never estimate one — only record a balance the user read out or \
             that is printed on a statement. `status` OK: the transactions agree. MISMATCH: they \
             give `expectedCents` — something is missing, doubled or mistyped; tell the user. \
             UNCHECKED: nothing to compare with yet (no import covers the day; or, for an \
             account whose exports carry no running balance, this is its first recorded balance \
             and anchors later ones). One per account per day: recording the day again replaces \
             it. Any member. Sends no email.",
            record,
        )
        .returns(|| wrap("balanceCheck", schema()))
        .idempotent(true),
        Tool::read(
            "list_household_balance_checks",
            "List statement balances",
            "The balances recorded for a HOUSEHOLD instance's accounts (one account's with \
             accountId), each with what the imported transactions say about it now — `status` is \
             worked out on every call, so a MISMATCH clears once the missing statement is \
             imported. Grouped by account, oldest first. Any member can read.",
            list,
        )
        .returns(|| {
            wrap(
                "balanceChecks",
                json!({ "type": "array", "items": schema() }),
            )
        }),
        Tool::write(
            "remove_household_balance_check",
            "Remove a statement balance",
            "Delete one recorded balance (a mistyped amount or day), by its id from \
             list_household_balance_checks. Transactions are untouched. Any member. Sends no \
             email.",
            remove,
        )
        .returns(|| wrap("removedId", json!({ "type": "string" })))
        .destructive(true),
    ]
}

tool_args! {
    struct Record, missing: ["accountId/date", "balanceCents"] {
        account_id: String,
        date: String = "YYYY-MM-DD, not in the future.",
        balance_cents: i64,
        note: Option<String> = "Where it came from, e.g. \"March statement\".",
    }

    struct List {
        instance_id: String,
        account_id: Option<String>,
    }

    struct Remove {
        id: String,
    }
}

async fn record(app: &impl ToolApp, who: Writer<'_>, args: Record) -> Result<Value> {
    let (account, cents, note) = (&args.account_id, args.balance_cents, args.note.as_deref());
    let check = balances::record(app, who, account, &args.date, cents, note).await?;
    Ok(json!({ "balanceCheck": view(&check) }))
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let account = args.account_id.as_deref();
    let checks = balances::list(app, who, &args.instance_id, account).await?;
    let checks: Vec<_> = checks.iter().map(view).collect();
    Ok(json!({ "balanceChecks": checks }))
}

async fn remove(app: &impl ToolApp, who: Writer<'_>, args: Remove) -> Result<Value> {
    Ok(json!({ "removedId": balances::remove(app, who, &args.id).await? }))
}

fn view(e: &EvaluatedCheck) -> Value {
    let (c, found) = (&e.check, &e.evaluation);
    json!({
        "id": c.id,
        "accountId": c.account_id,
        "date": c.date,
        "balanceCents": c.balance_cents,
        "note": c.note,
        "status": found.status.name(),
        "expectedCents": found.expected_cents,
        "differenceCents": found.expected_cents.map(|expected| c.balance_cents - expected),
        "detail": found.detail,
        "createdAt": c.created_at,
    })
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "accountId": { "type": "string" },
            "date": { "type": "string", "description": "YYYY-MM-DD; the balance at the end of this day." },
            "balanceCents": { "type": "integer", "description": "As recorded; money owed is negative." },
            "note": { "type": ["string", "null"] },
            "status": { "type": "string", "enum": db::ReconciliationStatus::names(),
                "description": "OK: the imported transactions agree. MISMATCH: they give \
                    expectedCents instead. UNCHECKED: nothing to compare with yet (see detail)." },
            "expectedCents": { "type": ["integer", "null"] },
            "differenceCents": { "type": ["integer", "null"],
                "description": "balanceCents - expectedCents." },
            "detail": { "type": ["string", "null"] },
            "createdAt": { "type": "integer" },
        },
    })
}
