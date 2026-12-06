//! MCP tools for household instances (a family's personal finances — see
//! CLAUDE.md's "Household" entry): the people in the family and their
//! accounts, the AUD/USD exchange rates used to report USD accounts in AUD,
//! statement imports with their conflicts and coverage, and balance checks.
//! Enrichment arrives in later tools.
//!
//! Every tool runs one fixed GraphQL document as the caller (see
//! [`super::tool`]), so authorization is the site's: only a real member of a
//! **household** instance can use them, a superuser without a membership sees
//! nothing, and another kind of instance is refused by the resolver's own kind
//! check. **No household tool sends email.**
//!
//! The update tools merge: they read the row, apply only the arguments given
//! (an empty string clears an optional field), and write the full replace the
//! GraphQL mutation takes.

use serde_json::{Value, json};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

use super::finance::{rename, string_arg, wrap};
use super::tool::{ToolContext, ToolOutcome, missing_argument};

const PERSON_FIELDS: &str = "id name kind archived createdAt updatedAt";

const ACCOUNT_FIELDS: &str = "id name institution accountType currency accountNumber \
     holders { id name } offsetsAccount { id name } openedOn closedOn notes createdAt updatedAt";

const ACCOUNT_TYPES: [&str; 8] = [
    "TRANSACTION",
    "SAVINGS",
    "OFFSET",
    "CREDIT_CARD",
    "MORTGAGE",
    "LOAN",
    "BROKERAGE",
    "OTHER",
];

/// The optional text fields of an account: the arguments an update merges
/// and an empty string clears.
const ACCOUNT_OPTIONAL_FIELDS: [&str; 5] =
    ["accountNumber", "openedOn", "closedOn", "notes", "currency"];

fn person_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "kind": { "type": "string", "enum": ["ADULT", "CHILD"] },
            "archived": { "type": "boolean" },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "updatedAt": { "type": "integer", "description": "Unix seconds." },
        },
    })
}

const FX_RATE_FIELDS: &str = "pair date rate rateMicros source";

fn fx_rate_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "pair": { "type": "string", "description": "AUDUSD: base AUD, quote USD." },
            "date": { "type": "string", "description": "YYYY-MM-DD, the rate's own date \
                (earlier than the date asked for when that day had no rate)." },
            "rate": { "type": "string", "description": "USD per 1 AUD, as published, e.g. \"0.6828\"." },
            "rateMicros": { "type": "integer", "description": "rate x 1,000,000 (682800 for 0.6828)." },
            "source": { "type": "string", "description": "e.g. rba_f11." },
        },
    })
}

fn account_schema() -> Value {
    let named = json!({
        "type": "object",
        "properties": { "id": { "type": "string" }, "name": { "type": "string" } },
    });
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "institution": { "type": "string", "description": "Lowercase slug, e.g. \"nab\"." },
            "accountType": { "type": "string", "enum": ACCOUNT_TYPES },
            "currency": { "type": "string", "description": "ISO code, e.g. AUD." },
            "accountNumber": { "type": ["string", "null"] },
            "holders": { "type": "array", "items": named },
            "offsetsAccount": { "anyOf": [named, { "type": "null" }] },
            "openedOn": { "type": ["string", "null"], "description": "YYYY-MM-DD." },
            "closedOn": { "type": ["string", "null"], "description": "YYYY-MM-DD; set means closed or no longer used." },
            "notes": { "type": ["string", "null"] },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "updatedAt": { "type": "integer", "description": "Unix seconds." },
        },
    })
}

/// The account properties `create_household_account` and
/// `update_household_account` share.
fn account_props() -> serde_json::Map<String, Value> {
    let props = json!({
        "name": { "type": "string" },
        "institution": { "type": "string", "description": "Lowercase slug for the bank or \
            provider, e.g. \"nab\", \"chase\", \"apple\". Imports choose their parser by it." },
        "accountType": { "type": "string", "enum": ACCOUNT_TYPES },
        "currency": { "type": "string", "description": "ISO code; defaults to AUD." },
        "accountNumber": { "type": "string", "description": "As the bank prints it; spaces \
            and '-' are stripped. Unique in the household. Imports check a file against it." },
        "holderPersonIds": { "type": "array", "items": { "type": "string" },
            "description": "Ids from list_household_people — both people for a joint account." },
        "offsetsAccountId": { "type": "string", "description": "The MORTGAGE or LOAN account \
            this deposit account offsets." },
        "openedOn": { "type": "string", "description": "YYYY-MM-DD." },
        "closedOn": { "type": "string", "description": "YYYY-MM-DD; marks it closed or no \
            longer used." },
        "notes": { "type": "string" },
    });
    match props {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

/// The fields every import-batch tool returns.
const BATCH_FIELDS: &str = "id accountId filename fileSha256 parser parserVersion rangeStart \
    rangeEnd complete rowCount excluded { lineNo reason } openingBalanceCents \
    closingBalanceCents insertedCount existingCount conflictCount reconciliation \
    reconciliationDetail \
    createdAt completedAt";

/// The fields every conflict tool returns.
const CONFLICT_FIELDS: &str = "id accountId batchId kind postedDate detail \
    existingTransactions { id postedDate amountCents description balanceAfterCents } \
    heldRows { lineNo postedDate amountCents description balanceAfterCents } \
    resolved resolution resolvedAt createdAt";

fn conflict_schema() -> Value {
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

/// The fields every balance-check tool returns.
const BALANCE_CHECK_FIELDS: &str = "id accountId date balanceCents note status expectedCents \
    differenceCents detail createdAt";

fn balance_check_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "accountId": { "type": "string" },
            "date": { "type": "string", "description": "YYYY-MM-DD; the balance at the end of this day." },
            "balanceCents": { "type": "integer", "description": "As recorded; money owed is negative." },
            "note": { "type": ["string", "null"] },
            "status": { "type": "string", "enum": ["OK", "MISMATCH", "UNCHECKED"],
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

/// The fields every transaction tool returns.
const TXN_FIELDS: &str = "id accountId postedDate amountCents currency description \
    balanceAfterCents bankTxnType bankCategory bankMerchant batchId lineNo";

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

fn txn_schema() -> Value {
    let opt_str = json!({ "type": ["string", "null"] });
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "accountId": { "type": "string" },
            "postedDate": { "type": "string" },
            "amountCents": { "type": "integer", "description": "Signed: negative is money out \
                of the account." },
            "currency": { "type": "string" },
            "description": { "type": "string" },
            "balanceAfterCents": { "type": ["integer", "null"] },
            "bankTxnType": opt_str,
            "bankCategory": opt_str,
            "bankMerchant": opt_str,
            "batchId": { "type": "string" },
            "lineNo": { "type": "integer" },
        },
    })
}

pub fn catalogue() -> Vec<Value> {
    let mut create_props = account_props();
    create_props.insert("instanceId".into(), json!({ "type": "string" }));
    let mut update_props = account_props();
    update_props.insert("id".into(), json!({ "type": "string" }));
    update_props["offsetsAccountId"]["description"] =
        json!("The MORTGAGE or LOAN account this deposit account offsets; empty string clears it.");

    vec![
        json!({
            "name": "list_household_people",
            "title": "List household people",
            "description": "List the people of a HOUSEHOLD instance (account holders, and who \
                spending is for), by name. Archived people are hidden unless `includeArchived` \
                is true. Get `instanceId` from `whoami` (instances of kind HOUSEHOLD).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "includeArchived": { "type": "boolean", "default": false },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("people", json!({ "type": "array", "items": person_schema() })),
            "annotations": { "title": "List household people", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "create_household_person",
            "title": "Add household person",
            "description": "Add a person to a HOUSEHOLD instance: an ADULT (typically an \
                account holder) or a CHILD.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "name": { "type": "string" },
                    "kind": { "type": "string", "enum": ["ADULT", "CHILD"] },
                },
                "required": ["instanceId", "name", "kind"],
            },
            "outputSchema": wrap("person", person_schema()),
            "annotations": { "title": "Add household person", "idempotentHint": false },
        }),
        json!({
            "name": "update_household_person",
            "title": "Update household person",
            "description": "Change a household person. Only the fields you pass change. \
                There is no delete; `archived` true hides them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "kind": { "type": "string", "enum": ["ADULT", "CHILD"] },
                    "archived": { "type": "boolean" },
                },
                "required": ["id"],
            },
            "outputSchema": wrap("person", person_schema()),
            "annotations": { "title": "Update household person", "idempotentHint": true },
        }),
        json!({
            "name": "list_household_accounts",
            "title": "List household accounts",
            "description": "List the accounts of a HOUSEHOLD instance (bank, card, loan and \
                brokerage accounts), open ones by name. Closed accounts are included only when \
                `includeClosed` is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "includeClosed": { "type": "boolean", "default": false },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("accounts", json!({ "type": "array", "items": account_schema() })),
            "annotations": { "title": "List household accounts", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "create_household_account",
            "title": "Add household account",
            "description": "Add an account to a HOUSEHOLD instance. `name`, `institution` and \
                `accountType` are required; currency defaults to AUD.",
            "inputSchema": {
                "type": "object",
                "properties": Value::Object(create_props),
                "required": ["instanceId", "name", "institution", "accountType"],
            },
            "outputSchema": wrap("account", account_schema()),
            "annotations": { "title": "Add household account", "idempotentHint": false },
        }),
        json!({
            "name": "update_household_account",
            "title": "Update household account",
            "description": "Change a household account. Only the fields you pass change; an \
                empty string clears an optional one, and `holderPersonIds` replaces the whole \
                list. There is no delete: set `closedOn` instead.",
            "inputSchema": {
                "type": "object",
                "properties": Value::Object(update_props),
                "required": ["id"],
            },
            "outputSchema": wrap("account", account_schema()),
            "annotations": { "title": "Update household account", "idempotentHint": true },
        }),
        json!({
            "name": "import_fx_rates",
            "title": "Import AUD/USD exchange rates",
            "description": "Load historical AUD/USD exchange rates into a HOUSEHOLD instance \
                from the Reserve Bank of Australia's table F11.1 (Exchange Rates - Daily) CSV, \
                passed inline as `csv` (the file's full text, from \
                https://www.rba.gov.au/statistics/tables/csv/f11.1-data.csv). OWNER ONLY: a \
                plain agent is refused. Idempotent: a date already loaded is overwritten, so \
                re-importing a newer file is safe. Rows without a published rate are skipped \
                and counted; a file that can't be parsed writes nothing. Sends no email. Fine \
                for the RBA file (about 150 KB) but an operator can load larger or older \
                files with the CLI (`cli household fx-import`), which is better for bulk loads. \
                Returns how many dates were written and the date range.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "csv": { "type": "string", "description": "The RBA F11.1 CSV text." },
                },
                "required": ["instanceId", "csv"],
            },
            "outputSchema": wrap("result", json!({
                "type": "object",
                "properties": {
                    "pair": { "type": "string" },
                    "imported": { "type": "integer", "description": "Distinct dates written." },
                    "skipped": { "type": "integer", "description": "Rows with no usable rate." },
                    "firstDate": { "type": ["string", "null"] },
                    "lastDate": { "type": ["string", "null"] },
                },
            })),
            "annotations": { "title": "Import AUD/USD exchange rates", "idempotentHint": true },
        }),
        json!({
            "name": "get_fx_rate",
            "title": "Get exchange rate",
            "description": "The AUD/USD exchange rate in force on `date` for a HOUSEHOLD \
                instance: the nearest published rate dated on or before it (weekends and \
                public holidays have none), or null when no rate that early is loaded. \
                `rate` is USD per 1 AUD; to convert USD to AUD, divide by it. Use \
                `rateMicros` (integer) for arithmetic. Any member can read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "date": { "type": "string", "description": "YYYY-MM-DD." },
                    "pair": { "type": "string", "enum": ["AUDUSD"], "default": "AUDUSD" },
                },
                "required": ["instanceId", "date"],
            },
            "outputSchema": wrap("rate", json!({ "anyOf": [fx_rate_schema(), { "type": "null" }] })),
            "annotations": { "title": "Get exchange rate", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "list_fx_rates",
            "title": "List exchange rates",
            "description": "The AUD/USD exchange rates dated from `from` to `to` inclusive \
                (YYYY-MM-DD, at most two years apart), oldest first, for a HOUSEHOLD \
                instance. Business days only. Any member can read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "from": { "type": "string", "description": "YYYY-MM-DD." },
                    "to": { "type": "string", "description": "YYYY-MM-DD." },
                    "pair": { "type": "string", "enum": ["AUDUSD"], "default": "AUDUSD" },
                },
                "required": ["instanceId", "from", "to"],
            },
            "outputSchema": wrap("rates", json!({ "type": "array", "items": fx_rate_schema() })),
            "annotations": { "title": "List exchange rates", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "import_household_statement",
            "title": "Import a bank statement",
            "description": "Import one bank export into a HOUSEHOLD account, passed inline as \
                `content` (the file's full text). Only NAB CSV transaction exports are supported \
                so far. Use it for a month or so of new transactions; years of history are \
                better loaded with the CLI (`cli household import`). Everything is checked \
                before anything is written — the account number in the file against the \
                account's, and the running balance row by row — and a file that fails is refused \
                with the line at fault. Safe to repeat: the same file again returns \
                `alreadyImported: true`, and transactions already imported from an overlapping \
                file are skipped, not doubled. NAB rows not yet processed are left out (see \
                `excluded`); export again later to pick them up. Check `reconciliation`: \
                MISMATCH means the balances don't line up with the account's other \
                transactions (a missing or doubled stretch) — tell the user. If \
                `conflictCount` > 0 the file disagreed with earlier imports about some days; \
                call list_household_conflicts. Any member. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "accountId": { "type": "string", "description": "From list_household_accounts." },
                    "filename": { "type": "string", "description": "The file's name, for the record." },
                    "content": { "type": "string", "description": "The CSV text, verbatim." },
                },
                "required": ["accountId", "filename", "content"],
            },
            "outputSchema": wrap("result", json!({
                "type": "object",
                "properties": {
                    "batch": batch_schema(),
                    "alreadyImported": { "type": "boolean" },
                },
            })),
            "annotations": { "title": "Import a bank statement", "idempotentHint": true },
        }),
        json!({
            "name": "list_household_imports",
            "title": "List statement imports",
            "description": "The statement imports of a HOUSEHOLD instance, newest first, \
                optionally for one account: the range each file covered, how many transactions \
                it added or found already there, what it left out, and whether its balances \
                reconciled. Any member can read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "accountId": { "type": "string" },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("imports", json!({ "type": "array", "items": batch_schema() })),
            "annotations": { "title": "List statement imports", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "list_household_transactions",
            "title": "List transactions",
            "description": "The imported transactions of a HOUSEHOLD instance dated `from` to \
                `to` inclusive (YYYY-MM-DD, at most two years apart), oldest first — every \
                account's, or one account's. Amounts are signed integer cents from the \
                account's side (negative = money out) in the account's currency. Transfers \
                between the household's own accounts appear once in each account. Any member \
                can read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "accountId": { "type": "string" },
                    "from": { "type": "string", "description": "YYYY-MM-DD." },
                    "to": { "type": "string", "description": "YYYY-MM-DD." },
                },
                "required": ["instanceId", "from", "to"],
            },
            "outputSchema": wrap("transactions", json!({ "type": "array", "items": txn_schema() })),
            "annotations": { "title": "List transactions", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "list_household_conflicts",
            "title": "List import conflicts",
            "description": "What statement imports of a HOUSEHOLD instance couldn't settle on \
                their own, newest first (open ones only unless includeResolved). \
                MISSING_IN_EXPORT: stored transactions on a day the new file covers aren't in \
                it. CHANGED: on one day the file and the stored transactions differ both ways — \
                usually the bank rewording a description; the file's rows (`heldRows`) were not \
                inserted. BALANCE_MISMATCH: the file's balances don't line up with the \
                account's other transactions. Show the user `existingTransactions` beside \
                `heldRows` and let them decide; don't resolve on your own judgement. Any member \
                can read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "includeResolved": { "type": "boolean", "default": false },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("conflicts", json!({ "type": "array", "items": conflict_schema() })),
            "annotations": { "title": "List import conflicts", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "resolve_household_conflict",
            "title": "Resolve an import conflict",
            "description": "Resolve one conflict from list_household_conflicts, as the user \
                decided. IGNORE: keep the stored transactions and drop any held rows (the only \
                choice for BALANCE_MISMATCH, which acknowledges it). INSERT (CHANGED only): add \
                the held rows beside the stored ones — both were real. SUPERSEDE: add the held \
                rows, if any, and supersede the stored ones — the stored ones were wrong or \
                renamed (for MISSING_IN_EXPORT: the stored ones shouldn't be there). Superseded \
                transactions are kept but hidden from every listing; nothing is deleted. \
                IRREVERSIBLE: a resolved conflict can't be reopened. Any member. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "resolution": { "type": "string", "enum": ["IGNORE", "INSERT", "SUPERSEDE"] },
                },
                "required": ["id", "resolution"],
            },
            "outputSchema": wrap("conflict", conflict_schema()),
            "annotations": { "title": "Resolve an import conflict", "destructiveHint": true },
        }),
        json!({
            "name": "record_household_balance",
            "title": "Record a statement balance",
            "description": "Record an account's closing balance on a day, as a statement or \
                the bank's app shows it, and learn whether the imported transactions agree. \
                `balanceCents` is integer cents, signed from the account's perspective: money \
                owed (a loan, a credit card) is NEGATIVE. Never estimate one — only record a \
                balance the user read out or that is printed on a statement. `status` OK: the \
                transactions agree. MISMATCH: they give `expectedCents` — something is missing, \
                doubled or mistyped; tell the user. UNCHECKED: nothing to compare with yet (no \
                import covers the day; or, for an account whose exports carry no running \
                balance, this is its first recorded balance and anchors later ones). One per \
                account per day: recording the day again replaces it. Any member. Sends no \
                email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "accountId": { "type": "string" },
                    "date": { "type": "string", "description": "YYYY-MM-DD, not in the future." },
                    "balanceCents": { "type": "integer" },
                    "note": { "type": "string", "description": "Where it came from, e.g. \
                        \"March statement\"." },
                },
                "required": ["accountId", "date", "balanceCents"],
            },
            "outputSchema": wrap("balanceCheck", balance_check_schema()),
            "annotations": { "title": "Record a statement balance", "idempotentHint": true },
        }),
        json!({
            "name": "list_household_balance_checks",
            "title": "List statement balances",
            "description": "The balances recorded for a HOUSEHOLD instance's accounts (one \
                account's with accountId), each with what the imported transactions say about \
                it now — `status` is worked out on every call, so a MISMATCH clears once the \
                missing statement is imported. Grouped by account, oldest first. Any member can \
                read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "accountId": { "type": "string" },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("balanceChecks", json!({ "type": "array", "items": balance_check_schema() })),
            "annotations": { "title": "List statement balances", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "remove_household_balance_check",
            "title": "Remove a statement balance",
            "description": "Delete one recorded balance (a mistyped amount or day), by its id \
                from list_household_balance_checks. Transactions are untouched. Any member. \
                Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
            },
            "outputSchema": wrap("removedId", json!({ "type": "string" })),
            "annotations": { "title": "Remove a statement balance", "destructiveHint": true, "idempotentHint": false },
        }),
        json!({
            "name": "get_household_coverage",
            "title": "Get import coverage",
            "description": "For each account of a HOUSEHOLD instance: the date ranges its \
                statement imports cover (merged), the gaps between them, the last day covered \
                and how many conflicts are open. Use it to tell the user what to export next: \
                from about a week before `lastDate` (overlap is safe) to today. Any member can \
                read.",
            "inputSchema": {
                "type": "object",
                "properties": { "instanceId": { "type": "string" } },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("coverage", json!({ "type": "array", "items": {
                "type": "object",
                "properties": {
                    "accountId": { "type": "string" },
                    "accountName": { "type": "string" },
                    "ranges": { "type": "array", "items": { "type": "object", "properties": {
                        "start": { "type": "string" }, "end": { "type": "string" } } } },
                    "gaps": { "type": "array", "items": { "type": "object", "properties": {
                        "start": { "type": "string" }, "end": { "type": "string" } } } },
                    "lastDate": { "type": ["string", "null"] },
                    "openConflicts": { "type": "integer" },
                },
            } })),
            "annotations": { "title": "Get import coverage", "readOnlyHint": true, "idempotentHint": true },
        }),
    ]
}

/// `None` when `name` isn't one of this module's tools.
pub async fn dispatch<A>(
    ctx: &ToolContext<'_, A>,
    name: &str,
    arguments: &Value,
) -> Option<ToolOutcome>
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    Some(match name {
        "list_household_people" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let doc = format!(
                "query McpHouseholdPeople($instanceId: ID!, $archived: Boolean!) {{ \
                 householdPeople(instanceId: $instanceId, includeArchived: $archived) \
                 {{ {PERSON_FIELDS} }} }}"
            );
            let archived = arguments
                .get("includeArchived")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            rename(
                ctx.run(
                    &doc,
                    json!({ "instanceId": instance_id, "archived": archived }),
                )
                .await,
                "householdPeople",
                "people",
            )
        }
        "create_household_person" => {
            let (Some(instance_id), Some(person_name), Some(kind)) = (
                string_arg(arguments, "instanceId"),
                string_arg(arguments, "name"),
                string_arg(arguments, "kind"),
            ) else {
                return Some(missing_argument("instanceId/name/kind"));
            };
            let doc = format!(
                "mutation McpCreateHouseholdPerson($instanceId: ID!, $input: HouseholdPersonInput!) \
                 {{ createHouseholdPerson(instanceId: $instanceId, input: $input) \
                 {{ {PERSON_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({ "instanceId": instance_id,
                            "input": { "name": person_name, "kind": kind } }),
                )
                .await,
                "createHouseholdPerson",
                "person",
            )
        }
        "update_household_person" => update_person(ctx, arguments).await,
        "list_household_accounts" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let doc = format!(
                "query McpHouseholdAccounts($instanceId: ID!, $closed: Boolean!) {{ \
                 householdAccounts(instanceId: $instanceId, includeClosed: $closed) \
                 {{ {ACCOUNT_FIELDS} }} }}"
            );
            let closed = arguments
                .get("includeClosed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            rename(
                ctx.run(&doc, json!({ "instanceId": instance_id, "closed": closed }))
                    .await,
                "householdAccounts",
                "accounts",
            )
        }
        "create_household_account" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let input = match account_input(arguments, &Value::Null) {
                Ok(i) => i,
                Err(outcome) => return Some(outcome),
            };
            let doc = format!(
                "mutation McpCreateHouseholdAccount($instanceId: ID!, $input: HouseholdAccountInput!) \
                 {{ createHouseholdAccount(instanceId: $instanceId, input: $input) \
                 {{ {ACCOUNT_FIELDS} }} }}"
            );
            rename(
                ctx.run(&doc, json!({ "instanceId": instance_id, "input": input }))
                    .await,
                "createHouseholdAccount",
                "account",
            )
        }
        "update_household_account" => update_account(ctx, arguments).await,
        "import_fx_rates" => {
            let (Some(instance_id), Some(csv)) = (
                string_arg(arguments, "instanceId"),
                string_arg(arguments, "csv"),
            ) else {
                return Some(missing_argument("instanceId/csv"));
            };
            let doc = "mutation McpImportFxRates($instanceId: ID!, $csv: String!) { \
                 importHouseholdFxRates(instanceId: $instanceId, csv: $csv) \
                 { pair imported skipped firstDate lastDate } }";
            rename(
                ctx.run(doc, json!({ "instanceId": instance_id, "csv": csv }))
                    .await,
                "importHouseholdFxRates",
                "result",
            )
        }
        "get_fx_rate" => {
            let (Some(instance_id), Some(date)) = (
                string_arg(arguments, "instanceId"),
                string_arg(arguments, "date"),
            ) else {
                return Some(missing_argument("instanceId/date"));
            };
            let doc = format!(
                "query McpFxRate($instanceId: ID!, $date: String!, $pair: String = \"AUDUSD\") {{ \
                 householdFxRate(instanceId: $instanceId, date: $date, pair: $pair) \
                 {{ {FX_RATE_FIELDS} }} }}"
            );
            let mut vars = json!({ "instanceId": instance_id, "date": date });
            if let Some(pair) = string_arg(arguments, "pair") {
                vars["pair"] = json!(pair);
            }
            rename(ctx.run(&doc, vars).await, "householdFxRate", "rate")
        }
        "list_fx_rates" => {
            let (Some(instance_id), Some(from), Some(to)) = (
                string_arg(arguments, "instanceId"),
                string_arg(arguments, "from"),
                string_arg(arguments, "to"),
            ) else {
                return Some(missing_argument("instanceId/from/to"));
            };
            let doc = format!(
                "query McpFxRates($instanceId: ID!, $from: String!, $to: String!, \
                 $pair: String = \"AUDUSD\") {{ \
                 householdFxRates(instanceId: $instanceId, from: $from, to: $to, pair: $pair) \
                 {{ {FX_RATE_FIELDS} }} }}"
            );
            let mut vars = json!({ "instanceId": instance_id, "from": from, "to": to });
            if let Some(pair) = string_arg(arguments, "pair") {
                vars["pair"] = json!(pair);
            }
            rename(ctx.run(&doc, vars).await, "householdFxRates", "rates")
        }
        "import_household_statement" => {
            let (Some(account_id), Some(filename), Some(content)) = (
                string_arg(arguments, "accountId"),
                string_arg(arguments, "filename"),
                string_arg(arguments, "content"),
            ) else {
                return Some(missing_argument("accountId/filename/content"));
            };
            let doc = format!(
                "mutation McpImportStatement($accountId: ID!, $filename: String!, \
                 $content: String!) {{ importHouseholdStatement(accountId: $accountId, \
                 filename: $filename, content: $content) {{ alreadyImported \
                 batch {{ {BATCH_FIELDS} }} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({ "accountId": account_id, "filename": filename, "content": content }),
                )
                .await,
                "importHouseholdStatement",
                "result",
            )
        }
        "list_household_imports" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let doc = format!(
                "query McpImports($instanceId: ID!, $accountId: ID) {{ \
                 householdImportBatches(instanceId: $instanceId, accountId: $accountId) \
                 {{ {BATCH_FIELDS} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "accountId": string_arg(arguments, "accountId"),
            });
            rename(
                ctx.run(&doc, vars).await,
                "householdImportBatches",
                "imports",
            )
        }
        "list_household_transactions" => {
            let (Some(instance_id), Some(from), Some(to)) = (
                string_arg(arguments, "instanceId"),
                string_arg(arguments, "from"),
                string_arg(arguments, "to"),
            ) else {
                return Some(missing_argument("instanceId/from/to"));
            };
            let doc = format!(
                "query McpTransactions($instanceId: ID!, $accountId: ID, $from: String!, \
                 $to: String!) {{ householdTransactions(instanceId: $instanceId, \
                 accountId: $accountId, from: $from, to: $to) {{ {TXN_FIELDS} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "accountId": string_arg(arguments, "accountId"),
                "from": from,
                "to": to,
            });
            rename(
                ctx.run(&doc, vars).await,
                "householdTransactions",
                "transactions",
            )
        }
        "list_household_conflicts" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let doc = format!(
                "query McpConflicts($instanceId: ID!, $includeResolved: Boolean!) {{ \
                 householdConflicts(instanceId: $instanceId, includeResolved: $includeResolved) \
                 {{ {CONFLICT_FIELDS} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "includeResolved": arguments.get("includeResolved").and_then(Value::as_bool).unwrap_or(false),
            });
            rename(ctx.run(&doc, vars).await, "householdConflicts", "conflicts")
        }
        "resolve_household_conflict" => {
            let (Some(id), Some(resolution)) = (
                string_arg(arguments, "id"),
                string_arg(arguments, "resolution"),
            ) else {
                return Some(missing_argument("id/resolution"));
            };
            let doc = format!(
                "mutation McpResolveConflict($id: ID!, $resolution: HouseholdConflictResolution!) \
                 {{ resolveHouseholdConflict(id: $id, resolution: $resolution) \
                 {{ {CONFLICT_FIELDS} }} }}"
            );
            rename(
                ctx.run(&doc, json!({ "id": id, "resolution": resolution }))
                    .await,
                "resolveHouseholdConflict",
                "conflict",
            )
        }
        "record_household_balance" => {
            let (Some(account_id), Some(date)) = (
                string_arg(arguments, "accountId"),
                string_arg(arguments, "date"),
            ) else {
                return Some(missing_argument("accountId/date"));
            };
            let Some(balance_cents) = arguments.get("balanceCents").and_then(Value::as_i64) else {
                return Some(missing_argument("balanceCents"));
            };
            let doc = format!(
                "mutation McpRecordBalance($accountId: ID!, $date: String!, $balanceCents: Int!, \
                 $note: String) {{ recordHouseholdBalance(accountId: $accountId, date: $date, \
                 balanceCents: $balanceCents, note: $note) {{ {BALANCE_CHECK_FIELDS} }} }}"
            );
            let vars = json!({
                "accountId": account_id,
                "date": date,
                "balanceCents": balance_cents,
                "note": string_arg(arguments, "note"),
            });
            rename(
                ctx.run(&doc, vars).await,
                "recordHouseholdBalance",
                "balanceCheck",
            )
        }
        "list_household_balance_checks" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let doc = format!(
                "query McpBalanceChecks($instanceId: ID!, $accountId: ID) {{ \
                 householdBalanceChecks(instanceId: $instanceId, accountId: $accountId) \
                 {{ {BALANCE_CHECK_FIELDS} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "accountId": string_arg(arguments, "accountId"),
            });
            rename(
                ctx.run(&doc, vars).await,
                "householdBalanceChecks",
                "balanceChecks",
            )
        }
        "remove_household_balance_check" => {
            let Some(id) = string_arg(arguments, "id") else {
                return Some(missing_argument("id"));
            };
            let doc = "mutation McpRemoveBalanceCheck($id: ID!) { \
                removeHouseholdBalanceCheck(id: $id) }";
            rename(
                ctx.run(doc, json!({ "id": id })).await,
                "removeHouseholdBalanceCheck",
                "removedId",
            )
        }
        "get_household_coverage" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let doc = "query McpCoverage($instanceId: ID!) { householdCoverage(instanceId: \
                $instanceId) { accountId accountName ranges { start end } gaps { start end } \
                lastDate openConflicts } }";
            rename(
                ctx.run(doc, json!({ "instanceId": instance_id })).await,
                "householdCoverage",
                "coverage",
            )
        }
        _ => return None,
    })
}

/// `HouseholdAccountInput` from the arguments, each missing one taken from
/// `current` (the row as `ACCOUNT_FIELDS` reads it; `Null` on create). An
/// empty string clears an optional field.
fn account_input(arguments: &Value, current: &Value) -> Result<Value, ToolOutcome> {
    let required = |field: &str| -> Result<Value, ToolOutcome> {
        match string_arg(arguments, field) {
            Some(s) => Ok(json!(s)),
            None if current[field].is_string() => Ok(current[field].clone()),
            None => Err(missing_argument(field)),
        }
    };
    let mut input = json!({
        "name": required("name")?,
        "institution": required("institution")?,
        "accountType": required("accountType")?,
    });
    for field in ACCOUNT_OPTIONAL_FIELDS {
        input[field] = match arguments.get(field).and_then(Value::as_str) {
            Some("") => Value::Null,
            Some(s) => json!(s),
            None => current[field].clone(),
        };
    }
    input["offsetsAccountId"] = match string_arg(arguments, "offsetsAccountId") {
        Some("") => Value::Null,
        Some(s) => json!(s),
        None => current["offsetsAccount"]["id"].clone(),
    };
    input["holderPersonIds"] = match arguments.get("holderPersonIds") {
        Some(Value::Array(ids)) => Value::Array(ids.clone()),
        Some(_) => return Err(missing_argument("holderPersonIds")),
        None => Value::Array(
            current["holders"]
                .as_array()
                .map(|hs| hs.iter().map(|h| h["id"].clone()).collect())
                .unwrap_or_default(),
        ),
    };
    Ok(input)
}

async fn update_person<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(id) = string_arg(arguments, "id") else {
        return missing_argument("id");
    };
    let read = format!(
        "query McpHouseholdPerson($id: ID!) {{ householdPerson(id: $id) {{ {PERSON_FIELDS} }} }}"
    );
    let current = match ctx.run(&read, json!({ "id": id })).await {
        Err(e) => return ToolOutcome::Error(e),
        Ok(data) if data["householdPerson"].is_null() => {
            return ToolOutcome::error(
                "Person not found (or you are not a member of their household)",
            );
        }
        Ok(mut data) => data["householdPerson"].take(),
    };
    let pick = |field: &str| {
        string_arg(arguments, field)
            .map(Value::from)
            .unwrap_or_else(|| current[field].clone())
    };
    let archived = arguments
        .get("archived")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| current["archived"].as_bool().unwrap_or(false));
    let doc = format!(
        "mutation McpUpdateHouseholdPerson($id: ID!, $input: HouseholdPersonInput!, \
         $archived: Boolean!) {{ updateHouseholdPerson(id: $id, input: $input, \
         archived: $archived) {{ {PERSON_FIELDS} }} }}"
    );
    rename(
        ctx.run(
            &doc,
            json!({ "id": id, "archived": archived,
                    "input": { "name": pick("name"), "kind": pick("kind") } }),
        )
        .await,
        "updateHouseholdPerson",
        "person",
    )
}

async fn update_account<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(id) = string_arg(arguments, "id") else {
        return missing_argument("id");
    };
    let read = format!(
        "query McpHouseholdAccount($id: ID!) {{ householdAccount(id: $id) {{ {ACCOUNT_FIELDS} }} }}"
    );
    let current = match ctx.run(&read, json!({ "id": id })).await {
        Err(e) => return ToolOutcome::Error(e),
        Ok(data) if data["householdAccount"].is_null() => {
            return ToolOutcome::error(
                "Account not found (or you are not a member of its household)",
            );
        }
        Ok(mut data) => data["householdAccount"].take(),
    };
    let input = match account_input(arguments, &current) {
        Ok(i) => i,
        Err(outcome) => return outcome,
    };
    let doc = format!(
        "mutation McpUpdateHouseholdAccount($id: ID!, $input: HouseholdAccountInput!) {{ \
         updateHouseholdAccount(id: $id, input: $input) {{ {ACCOUNT_FIELDS} }} }}"
    );
    rename(
        ctx.run(&doc, json!({ "id": id, "input": input })).await,
        "updateHouseholdAccount",
        "account",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_input_merges_clears_and_requires() {
        let current = json!({
            "name": "Everyday", "institution": "nab", "accountType": "TRANSACTION",
            "currency": "AUD", "accountNumber": "366080922", "openedOn": "2021-12-03",
            "closedOn": null, "notes": "debit cards",
            "holders": [{ "id": "p1", "name": "A" }, { "id": "p2", "name": "B" }],
            "offsetsAccount": { "id": "loan", "name": "Home loan" },
        });
        let merged = account_input(&json!({ "notes": "", "name": "Main" }), &current).unwrap();
        assert_eq!(merged["name"], "Main");
        assert_eq!(merged["notes"], Value::Null);
        assert_eq!(merged["accountNumber"], "366080922");
        assert_eq!(merged["offsetsAccountId"], "loan");
        assert_eq!(merged["holderPersonIds"], json!(["p1", "p2"]));

        let cleared = account_input(
            &json!({ "offsetsAccountId": "", "holderPersonIds": [] }),
            &current,
        )
        .unwrap();
        assert_eq!(cleared["offsetsAccountId"], Value::Null);
        assert_eq!(cleared["holderPersonIds"], json!([]));

        // Create: no current row, so the required fields must be given.
        assert!(account_input(&json!({ "name": "X" }), &Value::Null).is_err());
        let created = account_input(
            &json!({ "name": "X", "institution": "nab", "accountType": "SAVINGS" }),
            &Value::Null,
        )
        .unwrap();
        assert_eq!(created["holderPersonIds"], json!([]));
        assert_eq!(created["offsetsAccountId"], Value::Null);
    }
}
