//! Bank exports: importing one, what each import covered, and what to export
//! next. What an import couldn't settle is in [`super::conflicts`].

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::checklist::Status;
use crate::household::service::imports::{self, ChecklistItem};
use crate::mcp::args::{Choice, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::views::{Show, transaction};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::write(
            "import_household_statement",
            "Import a bank statement",
            "Import one bank export into a HOUSEHOLD account, passed inline as `content` (the \
             file's full text). NAB CSV transaction exports, Apple Card OFX exports (not its \
             QFX/QBO/CSV), Capital One OFX exports (its QFX/QBO are the same file; not its CSV) \
             and Chase checking CSV exports (not its QFX/QBO) are supported so far; the \
             account's `institution` must be `nab`, `apple`, `capital_one` or `chase` to match, \
             a Capital One account's `accountNumber` is the last four digits of its primary \
             card, and a Chase account must be USD. Use it for a month or so of new \
             transactions; years of history are better loaded with the CLI (`cli household \
             import`). Everything is checked before anything is written — the account number in \
             the file against the account's, its currency, and the running balance row by row \
             where the export has one — and a file that fails is refused with the line at fault. \
             Safe to repeat: the same file again returns `alreadyImported: true`, and \
             transactions already imported from an overlapping file are skipped, not doubled. \
             NAB rows not yet processed are left out (see `excluded`); export again later to \
             pick them up. Check `reconciliation`: UNCHECKED is expected for Apple Card and \
             Capital One, whose exports have no running balance (record a statement balance with \
             record_household_balance instead); MISMATCH means the balances don't line up with \
             the account's other transactions (a missing or doubled stretch) — tell the user. If \
             `conflictCount` > 0 the file disagreed with earlier imports about some days; call \
             list_household_conflicts. Any member. Sends no email.",
            import,
        )
        .returns(|| {
            wrap(
                "result",
                json!({ "type": "object", "properties": {
                    "batch": batch_schema(),
                    "alreadyImported": { "type": "boolean" },
                    "provisionalSuggestions": { "type": "array", "description": "Provisional \
                        transactions (entered from a receipt) that one of this account's \
                        imported transactions could be the bank side of: the same amount, \
                        within a week. Nothing is matched by an import - check each and call \
                        match_household_provisional_transaction.",
                        "items": { "type": "object", "properties": {
                            "daysApart": { "type": "integer" },
                            "provisional": { "type": "object" },
                            "transaction": { "type": "object" },
                        } } },
                } }),
            )
        })
        .idempotent(true),
        Tool::read(
            "list_household_imports",
            "List statement imports",
            "The statement imports of a HOUSEHOLD instance, newest first, optionally for one \
             account: the range each file covered, how many transactions it added or found \
             already there, what it left out, and whether its balances reconciled. Any member \
             can read.",
            list,
        )
        .returns(|| {
            wrap(
                "imports",
                json!({ "type": "array", "items": batch_schema() }),
            )
        }),
        Tool::read(
            "get_household_coverage",
            "Get import coverage",
            "For each account of a HOUSEHOLD instance: the date ranges its statement imports \
             cover (merged), the gaps between them, the last day covered and how many conflicts \
             are open. Use it to tell the user what to export next: from about a week before \
             `lastDate` (overlap is safe) to today. Any member can read.",
            coverage,
        )
        .returns(|| {
            wrap(
                "coverage",
                json!({ "type": "array", "items": { "type": "object", "properties": {
                    "accountId": { "type": "string" },
                    "accountName": { "type": "string" },
                    "ranges": days_schema(),
                    "gaps": days_schema(),
                    "lastDate": { "type": ["string", "null"] },
                    "openConflicts": { "type": "integer" },
                } } }),
            )
        }),
        Tool::read(
            "get_household_import_checklist",
            "Get the monthly import checklist",
            "What the user should export from each bank now, for a HOUSEHOLD instance — the \
             monthly reminder. For each account: `status` (`DUE`, `NEVER_IMPORTED`, \
             `UP_TO_DATE`), the days to export (`exportFrom` — a week before the last day \
             already imported, since overlap is safe — to `exportTo`), the `fileFormat` to \
             download, and `balanceCheckDue` when the bank's export has no running balance and \
             no statement balance is recorded for the last month (ask the user for the \
             statement's closing balance and date, then `record_household_balance`). `gaps` are \
             older holes needing a backfill, not this month's export; `openConflicts` need \
             `resolve_household_conflict`. Tell the user each due account with its dates and \
             format; import the files with `import_household_statement`. `dueAfterDays` (default \
             7) is how far behind today an account may be before it is due. Any member can read.",
            checklist,
        )
        .returns(|| {
            wrap(
                "checklist",
                json!({ "type": "object", "properties": {
                    "asOf": { "type": "string" },
                    "dueAfterDays": { "type": "integer" },
                    "dueCount": { "type": "integer" },
                    "balanceChecksDue": { "type": "integer" },
                    "openConflicts": { "type": "integer" },
                    "items": { "type": "array", "items": checklist_item_schema() },
                } }),
            )
        }),
    ]
}

choices! {
    db::ReconciliationStatus {
        Ok => "OK",
        Mismatch => "MISMATCH",
        Unchecked => "UNCHECKED",
    }
    Status {
        NeverImported => "NEVER_IMPORTED",
        Due => "DUE",
        UpToDate => "UP_TO_DATE",
    }
}

tool_args! {
    struct Import {
        account_id: String = "From list_household_accounts.",
        filename: String = "The file's name, for the record.",
        content: String = "The CSV text, verbatim.",
    }

    struct List {
        instance_id: String,
        account_id: Option<String>,
    }

    struct Coverage {
        instance_id: String,
    }

    struct Checklist {
        instance_id: String,
        due_after_days: Option<i32> => { "minimum": 0, "maximum": 365 },
    }
}

async fn import(app: &impl ToolApp, who: Writer<'_>, args: Import) -> Result<Value> {
    let done = imports::import(app, who, &args.account_id, &args.filename, &args.content).await?;
    let suggestions = done.provisional_suggestions.iter().map(|s| {
        json!({
            "daysApart": s.days_apart,
            "provisional": transaction(&s.provisional, Show::Brief),
            "transaction": transaction(&s.transaction, Show::Brief),
        })
    });
    Ok(json!({ "result": {
        "batch": batch(&done.batch),
        "alreadyImported": done.already_imported,
        "provisionalSuggestions": suggestions.collect::<Vec<_>>(),
    } }))
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let account = args.account_id.as_deref();
    let batches = imports::list_batches(app, who, &args.instance_id, account).await?;
    let batches: Vec<_> = batches.iter().map(batch).collect();
    Ok(json!({ "imports": batches }))
}

async fn coverage(app: &impl ToolApp, who: Actor<'_>, args: Coverage) -> Result<Value> {
    let accounts = imports::coverage(app, who, &args.instance_id).await?;
    let accounts = accounts.iter().map(|c| {
        json!({
            "accountId": c.account.id,
            "accountName": c.account.fields.name,
            "ranges": days(&c.ranges),
            "gaps": days(&c.gaps),
            "lastDate": c.last_date(),
            "openConflicts": c.open_conflicts,
        })
    });
    Ok(json!({ "coverage": accounts.collect::<Vec<_>>() }))
}

async fn checklist(app: &impl ToolApp, who: Actor<'_>, args: Checklist) -> Result<Value> {
    let list = imports::checklist(app, who, &args.instance_id, args.due_after_days).await?;
    let items: Vec<_> = list.items.iter().map(checklist_item).collect();
    Ok(json!({ "checklist": {
        "asOf": list.as_of,
        "dueAfterDays": list.due_after_days,
        "dueCount": list.due_count,
        "balanceChecksDue": list.balance_checks_due,
        "openConflicts": list.open_conflicts,
        "items": items,
    } }))
}

fn batch(b: &db::HouseholdImportBatch) -> Value {
    let excluded = b.excluded.iter();
    let excluded = excluded.map(|r| json!({ "lineNo": r.line_no, "reason": r.reason }));
    // Absent until the import is finished.
    let result = b.result.as_ref();
    json!({
        "id": b.id,
        "accountId": b.account_id,
        "filename": b.filename,
        "fileSha256": b.file_sha256,
        "parser": b.parser,
        "parserVersion": b.parser_version,
        "rangeStart": b.range_start,
        "rangeEnd": b.range_end,
        "complete": b.status == db::ImportBatchStatus::Complete,
        "rowCount": b.row_count,
        "excluded": excluded.collect::<Vec<_>>(),
        "openingBalanceCents": b.opening_balance_cents,
        "closingBalanceCents": b.closing_balance_cents,
        "insertedCount": result.map(|r| r.inserted_count),
        "existingCount": result.map(|r| r.existing_count),
        "conflictCount": result.map(|r| r.conflict_count),
        "reconciliation": result.map(|r| r.reconciliation.name()),
        "reconciliationDetail": result.and_then(|r| r.reconciliation_detail.as_deref()),
        "createdAt": b.created_at,
        "completedAt": result.map(|r| r.completed_at),
    })
}

fn checklist_item(item: &ChecklistItem) -> Value {
    let (c, next) = (&item.coverage, &item.next);
    json!({
        "accountId": c.account.id,
        "accountName": c.account.fields.name,
        "institution": c.account.fields.institution,
        "currency": c.account.fields.currency,
        "status": next.status.name(),
        "lastDate": c.last_date(),
        "daysBehind": next.days_behind,
        "exportFrom": next.export_from,
        "exportTo": next.export_to,
        "fileFormat": next.format.map(|f| f.format),
        "runningBalance": next.format.is_some_and(|f| f.running_balance),
        "lastBalanceCheckDate": item.last_balance_check_date,
        "balanceCheckDue": next.balance_check_due,
        "gaps": days(&c.gaps),
        "openConflicts": c.open_conflicts,
    })
}

fn days(ranges: &[(String, String)]) -> Vec<Value> {
    let ranges = ranges.iter();
    ranges
        .map(|(start, end)| json!({ "start": start, "end": end }))
        .collect()
}

fn days_schema() -> Value {
    json!({ "type": "array", "items": { "type": "object", "properties": {
        "start": { "type": "string" },
        "end": { "type": "string" },
    } } })
}

fn batch_schema() -> Value {
    let opt_int = json!({ "type": ["integer", "null"] });
    let opt_str = json!({ "type": ["string", "null"] });
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "accountId": { "type": "string" },
            "filename": { "type": "string" },
            "fileSha256": { "type": "string" },
            "parser": { "type": "string" },
            "parserVersion": { "type": "integer" },
            "rangeStart": { "type": "string", "description": "YYYY-MM-DD: first day the file \
                covers." },
            "rangeEnd": { "type": "string", "description": "YYYY-MM-DD: last day the file \
                covers completely." },
            "complete": { "type": "boolean" },
            "rowCount": { "type": "integer" },
            "excluded": { "type": "array", "items": { "type": "object", "properties": {
                "lineNo": { "type": "integer" }, "reason": { "type": "string" } } } },
            "openingBalanceCents": opt_int,
            "closingBalanceCents": opt_int,
            "insertedCount": opt_int,
            "existingCount": opt_int,
            "conflictCount": { "type": ["integer", "null"], "description": "Conflicts raised; \
                see list_household_conflicts." },
            "reconciliation": { "type": ["string", "null"], "enum": ["OK", "MISMATCH", "UNCHECKED", null] },
            "reconciliationDetail": opt_str,
            "createdAt": { "type": "integer" },
            "completedAt": opt_int,
        },
    })
}

fn checklist_item_schema() -> Value {
    json!({ "type": "object", "properties": {
        "accountId": { "type": "string" },
        "accountName": { "type": "string" },
        "institution": { "type": "string" },
        "currency": { "type": "string" },
        "status": { "type": "string", "enum": Status::names() },
        "lastDate": { "type": ["string", "null"] },
        "daysBehind": { "type": ["integer", "null"] },
        "exportFrom": { "type": ["string", "null"] },
        "exportTo": { "type": "string" },
        "fileFormat": { "type": ["string", "null"] },
        "runningBalance": { "type": "boolean" },
        "lastBalanceCheckDate": { "type": ["string", "null"] },
        "balanceCheckDue": { "type": "boolean" },
        "gaps": days_schema(),
        "openConflicts": { "type": "integer" },
    } })
}
