//! Integration tests for household statement imports against **DynamoDB
//! Local**, through the real schema and `mcp::handle_post` with real `mtoa_`
//! tokens. Every file is synthetic, built in NAB's exact export shape.
//!
//!   - an import, its repeat (`alreadyImported`), and an overlapping file
//!     (only the new days are added, identical same-day rows kept apart);
//!   - reconciliation against the transactions either side: OK for a file
//!     that carries on from the last, MISMATCH (and a conflict) after a gap;
//!     and the coverage that leaves;
//!   - conflicts: a reworded row (CHANGED, held back, then superseded), a
//!     stored row missing from a later file (MISSING_IN_EXPORT, ignored),
//!     resolutions a kind refuses, and no second resolution;
//!   - balance checks: a recorded balance that agrees, one that doesn't,
//!     replacing it, a day no import covers, a future day, and removal;
//!   - not-yet-processed rows left out, and the range stopping short of them;
//!   - refusals that write nothing: another account's number, a broken
//!     running balance, a non-NAB account, an outsider.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_import_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db;

const NUMBER: &str = "123456789";

struct World {
    f: Fixture,
    instance: String,
    account: String,
    member_token: String,
    outsider_token: String,
}

async fn world() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let f = fixture(&prefix).await;
    let (instance, _) = make_instance(&f, "mcp-hh-import", db::InstanceKind::Household).await;
    let member = make_user(&f, "mcp-hh-import-member", false).await;
    let outsider = make_user(&f, "mcp-hh-import-outsider", false).await;
    add_member(&f, &member, &instance, false).await;
    let member_token = access_token_for(&f, &member).await;
    let account = call_tool(
        &f,
        &member_token,
        "create_household_account",
        json!({"instanceId": instance, "name": "Everyday", "institution": "nab",
               "accountType": "TRANSACTION", "accountNumber": NUMBER}),
    )
    .await
    .unwrap()["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    Some(World {
        outsider_token: access_token_for(&f, &outsider).await,
        f,
        instance,
        account,
        member_token,
    })
}

async fn call(w: &World, name: &str, args: Value) -> Result<Value, String> {
    call_tool(&w.f, &w.member_token, name, args).await
}

/// One row, oldest-first input: (`DD Mon YY`, cents, details, processed).
type Row<'a> = (&'a str, i64, &'a str, bool);

/// A NAB export of `rows` (given oldest first), newest first, with the
/// running balance chained from `opening`.
fn nab_csv(number: &str, opening: i64, rows: &[Row]) -> String {
    let mut bal = opening;
    let mut lines: Vec<String> = rows
        .iter()
        .map(|(date, cents, details, processed)| {
            bal += cents;
            format!(
                "{date},{},{number},,TRANSFER,{details},{},,,{}",
                money(*cents),
                money(bal),
                if *processed { date } else { "" }
            )
        })
        .collect();
    lines.reverse();
    format!(
        "Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,\
         Merchant Name,Processed On\n{}\n",
        lines.join("\n")
    )
}

fn money(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    format!("{sign}{}.{:02}", cents.abs() / 100, cents.abs() % 100)
}

async fn import(w: &World, filename: &str, content: &str) -> Result<Value, String> {
    call(
        w,
        "import_household_statement",
        json!({"accountId": w.account, "filename": filename, "content": content}),
    )
    .await
    .map(|v| v["result"].clone())
}

async fn transactions(w: &World) -> Vec<Value> {
    call(
        w,
        "list_household_transactions",
        json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-12-31"}),
    )
    .await
    .unwrap()["transactions"]
        .as_array()
        .unwrap()
        .clone()
}

const JAN: [Row; 3] = [
    ("05 Jan 26", 10_000, "PAY", true),
    ("09 Jan 26", -450, "COFFEE", true),
    ("09 Jan 26", -450, "COFFEE", true),
];
const FEB: [Row; 2] = [
    ("02 Feb 26", -2_000, "GROCERIES", true),
    ("20 Feb 26", 300, "REFUND", true),
];

#[tokio::test]
async fn import_repeat_and_overlap() {
    let Some(w) = world().await else { return };
    let jan = nab_csv(NUMBER, 0, &JAN);
    let first = import(&w, "jan.csv", &jan).await.unwrap();
    let batch = &first["batch"];
    assert_eq!(first["alreadyImported"], false);
    assert_eq!(
        batch["insertedCount"], 3,
        "identical same-day rows both kept"
    );
    assert_eq!(batch["existingCount"], 0);
    assert_eq!(batch["rangeStart"], "2026-01-05");
    assert_eq!(batch["rangeEnd"], "2026-01-09");
    assert_eq!(batch["openingBalanceCents"], 0);
    assert_eq!(batch["closingBalanceCents"], 9_100);
    assert_eq!(batch["reconciliation"], "UNCHECKED");
    assert_eq!(batch["complete"], true);

    let again = import(&w, "jan-again.csv", &jan).await.unwrap();
    assert_eq!(again["alreadyImported"], true);
    assert_eq!(again["batch"]["id"], batch["id"]);

    // Jan + Feb in one file: only Feb is new.
    let both: Vec<Row> = JAN.iter().chain(FEB.iter()).copied().collect();
    let overlap = import(&w, "jan-feb.csv", &nab_csv(NUMBER, 0, &both))
        .await
        .unwrap();
    assert_eq!(overlap["batch"]["insertedCount"], 2);
    assert_eq!(overlap["batch"]["existingCount"], 3);

    let txns = transactions(&w).await;
    let amounts: Vec<i64> = txns
        .iter()
        .map(|t| t["amountCents"].as_i64().unwrap())
        .collect();
    assert_eq!(amounts, [10_000, -450, -450, -2_000, 300]);
    assert_eq!(txns[4]["balanceAfterCents"], 7_400);
    assert_eq!(txns[0]["description"], "PAY");

    // A file carrying on from the last balance reconciles; one after a gap
    // (its opening balance skips money) doesn't, but is still imported.
    let mar = nab_csv(NUMBER, 7_400, &[("03 Mar 26", -100, "BUS", true)]);
    let ok = import(&w, "mar.csv", &mar).await.unwrap();
    assert_eq!(ok["batch"]["reconciliation"], "OK");
    let may = nab_csv(NUMBER, 5_000, &[("04 May 26", -100, "BUS", true)]);
    let gap = import(&w, "may.csv", &may).await.unwrap();
    assert_eq!(gap["batch"]["reconciliation"], "MISMATCH");
    assert_eq!(gap["batch"]["conflictCount"], 1);
    assert!(
        gap["batch"]["reconciliationDetail"]
            .as_str()
            .unwrap()
            .contains("opens at 50.00"),
        "{}",
        gap["batch"]
    );

    let imports = call(
        &w,
        "list_household_imports",
        json!({"instanceId": w.instance, "accountId": w.account}),
    )
    .await
    .unwrap();
    let names: Vec<&str> = imports["imports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["filename"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 4);
    assert!(names.contains(&"jan.csv") && names.contains(&"may.csv"));

    let coverage = call(
        &w,
        "get_household_coverage",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    let c = &coverage["coverage"][0];
    assert_eq!(
        c["ranges"],
        json!([
            {"start": "2026-01-05", "end": "2026-02-20"},
            {"start": "2026-03-03", "end": "2026-03-03"},
            {"start": "2026-05-04", "end": "2026-05-04"},
        ])
    );
    assert_eq!(
        c["gaps"],
        json!([
            {"start": "2026-02-21", "end": "2026-03-02"},
            {"start": "2026-03-04", "end": "2026-05-03"},
        ])
    );
    assert_eq!(c["lastDate"], "2026-05-04");
    assert_eq!(c["openConflicts"], 1);

    let checklist = call(
        &w,
        "get_household_import_checklist",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    let k = &checklist["checklist"];
    let today = toolbox::finance::today_utc();
    assert_eq!(k["asOf"], today.as_str());
    assert_eq!(k["dueAfterDays"], 7);
    let i = &k["items"][0];
    assert_eq!(i["accountName"], "Everyday");
    assert_eq!(i["status"], "DUE");
    assert_eq!(i["lastDate"], "2026-05-04");
    assert_eq!(i["exportFrom"], "2026-04-27");
    assert_eq!(i["exportTo"], today.as_str());
    assert_eq!(i["fileFormat"], "CSV");
    assert_eq!(i["runningBalance"], true);
    assert_eq!(i["balanceCheckDue"], false);
    assert_eq!(i["gaps"], c["gaps"]);
    assert_eq!(i["openConflicts"], 1);
    assert_eq!(k["openConflicts"], 1);
    assert!(k["dueCount"].as_i64().unwrap() >= 1);

    let err = call(
        &w,
        "get_household_import_checklist",
        json!({"instanceId": w.instance, "dueAfterDays": 400}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("dueAfterDays"), "{err}");
}

async fn conflicts(w: &World, include_resolved: bool) -> Vec<Value> {
    call(
        w,
        "list_household_conflicts",
        json!({"instanceId": w.instance, "includeResolved": include_resolved}),
    )
    .await
    .unwrap()["conflicts"]
        .as_array()
        .unwrap()
        .clone()
}

async fn resolve(w: &World, id: &Value, resolution: &str) -> Result<Value, String> {
    call(
        w,
        "resolve_household_conflict",
        json!({"id": id, "resolution": resolution}),
    )
    .await
}

#[tokio::test]
async fn conflicts_are_raised_and_resolved() {
    let Some(w) = world().await else { return };
    let both: Vec<Row> = JAN.iter().chain(FEB.iter()).copied().collect();
    import(&w, "jan-feb.csv", &nab_csv(NUMBER, 0, &both))
        .await
        .unwrap();

    // NAB rewords a description: the new row is held, not doubled.
    let reworded = nab_csv(NUMBER, 0, &both).replace("GROCERIES", "GROCERIES PTY");
    let out = import(&w, "reworded.csv", &reworded).await.unwrap();
    assert_eq!(out["batch"]["insertedCount"], 0);
    assert_eq!(out["batch"]["existingCount"], 4);
    assert_eq!(out["batch"]["conflictCount"], 1);
    assert_eq!(transactions(&w).await.len(), 5);
    let open = conflicts(&w, false).await;
    assert_eq!(open.len(), 1);
    let changed = &open[0];
    assert_eq!(changed["kind"], "CHANGED");
    assert_eq!(changed["postedDate"], "2026-02-02");
    assert_eq!(
        changed["existingTransactions"][0]["description"],
        "GROCERIES"
    );
    assert_eq!(changed["heldRows"][0]["description"], "GROCERIES PTY");

    let resolved = resolve(&w, &changed["id"], "SUPERSEDE").await.unwrap();
    assert_eq!(resolved["conflict"]["resolution"], "SUPERSEDE");
    let descriptions: Vec<String> = transactions(&w)
        .await
        .iter()
        .map(|t| t["description"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(descriptions.len(), 5);
    assert!(descriptions.contains(&"GROCERIES PTY".to_string()));
    assert!(!descriptions.contains(&"GROCERIES".to_string()));
    let again = resolve(&w, &changed["id"], "IGNORE").await.unwrap_err();
    assert!(again.contains("already resolved"), "{again}");

    // A later January export with only one of the two coffees: the stored
    // second coffee is missing from it, and so its closing balance no longer
    // meets February's. Nothing is deleted.
    let one_coffee = nab_csv(NUMBER, 0, &JAN[..2]);
    let out = import(&w, "one-coffee.csv", &one_coffee).await.unwrap();
    assert_eq!(out["batch"]["conflictCount"], 2);
    assert_eq!(out["batch"]["reconciliation"], "MISMATCH");
    let open = conflicts(&w, false).await;
    let kinds: Vec<&str> = open.iter().map(|c| c["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds.len(), 2);
    assert!(kinds.contains(&"MISSING_IN_EXPORT") && kinds.contains(&"BALANCE_MISMATCH"));
    let balance = open
        .iter()
        .find(|c| c["kind"] == "BALANCE_MISMATCH")
        .unwrap();
    let refused = resolve(&w, &balance["id"], "SUPERSEDE").await.unwrap_err();
    assert!(refused.contains("can't resolve"), "{refused}");
    resolve(&w, &balance["id"], "IGNORE").await.unwrap();
    let missing = open
        .iter()
        .find(|c| c["kind"] == "MISSING_IN_EXPORT")
        .unwrap();
    assert_eq!(missing["kind"], "MISSING_IN_EXPORT");
    assert_eq!(missing["heldRows"], json!([]));
    assert_eq!(missing["existingTransactions"][0]["description"], "COFFEE");
    let refused = resolve(&w, &missing["id"], "INSERT").await.unwrap_err();
    assert!(refused.contains("can't resolve"), "{refused}");
    resolve(&w, &missing["id"], "IGNORE").await.unwrap();
    assert_eq!(transactions(&w).await.len(), 5);

    assert!(conflicts(&w, false).await.is_empty());
    assert_eq!(conflicts(&w, true).await.len(), 3);

    // An outsider can't resolve (or see) one.
    let err = call_tool(
        &w.f,
        &w.outsider_token,
        "resolve_household_conflict",
        json!({"id": missing["id"], "resolution": "IGNORE"}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("missing"), "{err}");
}

#[tokio::test]
async fn unprocessed_rows_are_left_out() {
    let Some(w) = world().await else { return };
    let rows = [
        ("05 Jan 26", 10_000, "PAY", true),
        ("07 Jan 26", -100, "BUS", true),
        ("07 Jan 26", -200, "PENDING", false),
        ("08 Jan 26", -300, "LATER", true),
    ];
    let out = import(&w, "pending.csv", &nab_csv(NUMBER, 0, &rows))
        .await
        .unwrap();
    let b = &out["batch"];
    assert_eq!(b["insertedCount"], 1, "{b}");
    assert_eq!(b["rangeEnd"], "2026-01-06");
    assert_eq!(b["excluded"].as_array().unwrap().len(), 3);
    assert_eq!(b["rowCount"], 4);
}

#[tokio::test]
async fn refusals_write_nothing() {
    let Some(w) = world().await else { return };
    let other = nab_csv("987654321", 0, &JAN);
    let err = import(&w, "other.csv", &other).await.unwrap_err();
    assert!(err.contains("is for account 987654321"), "{err}");

    let broken = nab_csv(NUMBER, 0, &JAN).replace("91.00", "92.00");
    let err = import(&w, "broken.csv", &broken).await.unwrap_err();
    assert!(err.contains("running balance"), "{err}");

    let err = import(&w, "notes.csv", "hello\n").await.unwrap_err();
    assert!(err.contains("unrecognised"), "{err}");

    let chase = call(
        &w,
        "create_household_account",
        json!({"instanceId": w.instance, "name": "US", "institution": "chase",
               "accountType": "TRANSACTION", "currency": "USD"}),
    )
    .await
    .unwrap()["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let err = call(
        &w,
        "import_household_statement",
        json!({"accountId": chase, "filename": "x.csv", "content": nab_csv(NUMBER, 0, &JAN)}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("is a chase account"), "{err}");

    // An outsider's attempt reads exactly like a missing account.
    let args = |id: &str| json!({"accountId": id, "filename": "x.csv", "content": "x"});
    let hidden = call_tool(
        &w.f,
        &w.outsider_token,
        "import_household_statement",
        args(&w.account),
    )
    .await
    .unwrap_err();
    let missing = call_tool(
        &w.f,
        &w.outsider_token,
        "import_household_statement",
        args("no-such-account"),
    )
    .await
    .unwrap_err();
    assert_eq!(
        hidden.replace(&w.account, "ID"),
        missing.replace("no-such-account", "ID")
    );

    assert!(transactions(&w).await.is_empty());
    let imports = call(
        &w,
        "list_household_imports",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    assert_eq!(imports["imports"], json!([]));
}

async fn record_balance(w: &World, date: &str, cents: i64) -> Result<Value, String> {
    call(
        w,
        "record_household_balance",
        json!({"accountId": w.account, "date": date, "balanceCents": cents, "note": " statement "}),
    )
    .await
    .map(|v| v["balanceCheck"].clone())
}

async fn balance_checks(w: &World) -> Vec<Value> {
    call(
        w,
        "list_household_balance_checks",
        json!({"instanceId": w.instance, "accountId": w.account}),
    )
    .await
    .unwrap()["balanceChecks"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn balance_checks_follow_the_transactions() {
    let Some(w) = world().await else { return };
    // Nothing imported: nothing to compare with.
    let early = record_balance(&w, "2026-01-31", 9_100).await.unwrap();
    assert_eq!(early["status"], "UNCHECKED");
    assert_eq!(early["note"], "statement");

    let both: Vec<Row> = JAN.iter().chain(FEB.iter()).copied().collect();
    import(&w, "jan-feb.csv", &nab_csv(NUMBER, 0, &both))
        .await
        .unwrap();

    // The same check now agrees, without being recorded again.
    let listed = balance_checks(&w).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["status"], "OK");
    assert_eq!(listed[0]["expectedCents"], 9_100);
    assert_eq!(listed[0]["differenceCents"], 0);

    let wrong = record_balance(&w, "2026-02-02", 7_000).await.unwrap();
    assert_eq!(wrong["status"], "MISMATCH");
    assert_eq!(wrong["expectedCents"], 7_100);
    assert_eq!(wrong["differenceCents"], -100);
    assert!(wrong["detail"].as_str().unwrap().contains("71.00"));

    // Recording the day again replaces it.
    let fixed = record_balance(&w, "2026-02-02", 7_100).await.unwrap();
    assert_eq!(fixed["status"], "OK");
    assert_eq!(fixed["id"], wrong["id"]);

    // After the last imported day: not called wrong.
    let later = record_balance(&w, "2026-03-15", 1).await.unwrap();
    assert_eq!(later["status"], "UNCHECKED");
    assert!(later["detail"].as_str().unwrap().contains("2026-03-15"));

    let err = record_balance(&w, "2099-01-01", 1).await.unwrap_err();
    assert!(err.contains("future"), "{err}");

    let dates: Vec<String> = balance_checks(&w)
        .await
        .iter()
        .map(|c| c["date"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(dates, ["2026-01-31", "2026-02-02", "2026-03-15"]);

    // An outsider can neither record nor remove one.
    assert!(
        call_tool(
            &w.f,
            &w.outsider_token,
            "record_household_balance",
            json!({"accountId": w.account, "date": "2026-01-31", "balanceCents": 1}),
        )
        .await
        .is_err()
    );
    assert!(
        call_tool(
            &w.f,
            &w.outsider_token,
            "remove_household_balance_check",
            json!({"id": later["id"]}),
        )
        .await
        .is_err()
    );

    let removed = call(
        &w,
        "remove_household_balance_check",
        json!({"id": later["id"]}),
    )
    .await
    .unwrap();
    assert_eq!(removed["removedId"], later["id"]);
    assert_eq!(balance_checks(&w).await.len(), 2);
    assert_eq!(transactions(&w).await.len(), 5);
}
