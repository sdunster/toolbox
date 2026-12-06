//! Integration tests for household enrichment against **DynamoDB Local**,
//! through the real schema and `mcp::handle_post` with real `mtoa_` tokens.
//! The statement is synthetic, in NAB's export shape.
//!
//!   - the category list, and merchants (unique names, rename);
//!   - the review queue shrinking as proposals land, by confidence;
//!   - a proposal never overwriting what a person confirmed (`skipped`);
//!   - a confirmation setting, clearing and confirming, and its history;
//!   - refusals that write nothing: an unknown category, another
//!     household's merchant or person, a duplicate, an outsider.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_enrich_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db;

const CSV: &str = "Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,\
Category,Merchant Name,Processed On
12 Jan 26,.00,123456789,,MISCELLANEOUS CREDIT,YOUR DEBIT INT RATE IS 6.64%,9100.00,,,12 Jan 26
09 Jan 26,-450.00,123456789,,EFTPOS DEBIT,WOOLWORTHS 1234 SYDNEY,9100.00,Groceries,Woolworths,09 Jan 26
09 Jan 26,-450.00,123456789,,TRANSFER DEBIT,ONLINE X123 Linked Acc Trns,9550.00,,,09 Jan 26
05 Jan 26,10000.00,123456789,,SALARY,ACME PTY LTD,10000.00,Income,,05 Jan 26
";

struct World {
    f: Fixture,
    instance: String,
    token: String,
    outsider_token: String,
    /// Oldest first: salary, transfer, groceries, notice.
    txns: Vec<String>,
}

async fn world() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let f = fixture(&prefix).await;
    let (instance, _) = make_instance(&f, "mcp-hh-enrich", db::InstanceKind::Household).await;
    let member = make_user(&f, "mcp-hh-enrich-member", false).await;
    let outsider = make_user(&f, "mcp-hh-enrich-outsider", false).await;
    add_member(&f, &member, &instance, false).await;
    let token = access_token_for(&f, &member).await;
    let account = call_tool(
        &f,
        &token,
        "create_household_account",
        json!({"instanceId": instance, "name": "Everyday", "institution": "nab",
               "accountType": "TRANSACTION", "accountNumber": "123456789"}),
    )
    .await
    .unwrap()["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    call_tool(
        &f,
        &token,
        "import_household_statement",
        json!({"accountId": account, "filename": "jan.csv", "content": CSV}),
    )
    .await
    .unwrap();
    let listed = call_tool(
        &f,
        &token,
        "list_household_transactions",
        json!({"instanceId": instance, "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap();
    let txns = listed["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect();
    Some(World {
        outsider_token: access_token_for(&f, &outsider).await,
        f,
        instance,
        token,
        txns,
    })
}

async fn call(w: &World, name: &str, args: Value) -> Result<Value, String> {
    call_tool(&w.f, &w.token, name, args).await
}

async fn propose(w: &World, proposals: Value) -> Result<Vec<Value>, String> {
    call(
        w,
        "propose_household_enrichment",
        json!({"instanceId": w.instance, "proposals": proposals}),
    )
    .await
    .map(|v| v["results"].as_array().unwrap().clone())
}

async fn confirm(w: &World, confirmations: Value) -> Result<Vec<Value>, String> {
    call(
        w,
        "confirm_household_enrichment",
        json!({"instanceId": w.instance, "confirmations": confirmations}),
    )
    .await
    .map(|v| v["results"].as_array().unwrap().clone())
}

async fn review(w: &World) -> Value {
    call(
        w,
        "list_household_needs_review",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap()["review"]
        .clone()
}

fn prov<'a>(txn: &'a Value, field: &str) -> &'a Value {
    txn["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["field"] == field)
        .unwrap_or(&Value::Null)
}

#[tokio::test]
async fn categories_and_merchants() {
    let Some(w) = world().await else { return };
    let cats = call(&w, "list_household_categories", json!({}))
        .await
        .unwrap();
    let cats = cats["categories"].as_array().unwrap();
    assert!(
        cats.iter().any(|c| c["id"] == "food.groceries"
            && c["group"] == "Food"
            && c["label"] == "Groceries")
    );

    let woolies = call(
        &w,
        "create_household_merchant",
        json!({"instanceId": w.instance, "name": " Woolworths "}),
    )
    .await
    .unwrap()["merchant"]
        .clone();
    assert_eq!(woolies["name"], "Woolworths");
    let dup = call(
        &w,
        "create_household_merchant",
        json!({"instanceId": w.instance, "name": "WOOLWORTHS"}),
    )
    .await
    .unwrap_err();
    assert!(dup.contains("already a merchant"), "{dup}");
    let renamed = call(
        &w,
        "update_household_merchant",
        json!({"id": woolies["id"], "name": "Woolworths Group"}),
    )
    .await
    .unwrap();
    assert_eq!(renamed["merchant"]["name"], "Woolworths Group");
    let listed = call(
        &w,
        "list_household_merchants",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    assert_eq!(listed["merchants"].as_array().unwrap().len(), 1);

    // An outsider can neither see nor rename them.
    for (tool, args) in [
        (
            "list_household_merchants",
            json!({"instanceId": w.instance}),
        ),
        (
            "update_household_merchant",
            json!({"id": woolies["id"], "name": "X"}),
        ),
    ] {
        assert!(
            call_tool(&w.f, &w.outsider_token, tool, args)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn propose_review_and_confirm() {
    let Some(w) = world().await else { return };
    let [salary, transfer, groceries, notice] = &w.txns[..] else {
        panic!("expected four transactions, got {:?}", w.txns);
    };
    let queue = review(&w).await;
    assert_eq!(queue["total"], 4);
    assert_eq!(queue["openConflicts"], 0);
    assert_eq!(queue["items"][0]["reason"], "NO_KIND");
    assert_eq!(queue["items"][0]["transaction"]["id"], *salary);

    let merchant = call(
        &w,
        "create_household_merchant",
        json!({"instanceId": w.instance, "name": "Woolworths"}),
    )
    .await
    .unwrap()["merchant"]["id"]
        .clone();

    let results = propose(
        &w,
        json!([
            {"txnId": salary, "kind": "INCOME", "category": "income.salary", "confidence": 95},
            {"txnId": notice, "kind": "NOTICE", "confidence": 100},
            {"txnId": groceries, "kind": "SPEND", "category": "Food.Groceries",
             "merchantId": merchant, "tags": [" Weekly Shop "], "essential": true,
             "confidence": 60},
        ]),
    )
    .await
    .unwrap();
    assert_eq!(results.len(), 3);
    let g = &results[2];
    assert_eq!(
        g["applied"],
        json!(["KIND", "CATEGORY", "MERCHANT", "TAGS", "ESSENTIAL"])
    );
    assert_eq!(g["skipped"], json!([]));
    assert_eq!(g["transaction"]["category"], "food.groceries");
    assert_eq!(g["transaction"]["tags"], json!(["weekly shop"]));
    assert_eq!(g["transaction"]["merchantId"], merchant);
    // The bank's own facts are untouched.
    assert_eq!(g["transaction"]["amountCents"], -45_000);
    assert_eq!(g["transaction"]["bankCategory"], "Groceries");
    let p = prov(&g["transaction"], "CATEGORY");
    assert_eq!(p["source"], "LLM");
    assert_eq!(p["confidence"], 60);
    assert_eq!(p["confirmed"], false);

    // The transfer has no kind; the groceries were a low-confidence guess.
    let queue = review(&w).await;
    assert_eq!(queue["total"], 2);
    let reasons: Vec<(&str, &str)> = queue["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["transaction"]["id"].as_str().unwrap(),
                i["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(reasons.contains(&(transfer.as_str(), "NO_KIND")));
    assert!(reasons.contains(&(groceries.as_str(), "LOW_CONFIDENCE")));

    // The user: the groceries are right except the category, and not
    // essential after all; the transfer is a transfer.
    let confirmed = confirm(
        &w,
        json!([
            {"txnId": groceries, "category": "food.alcohol", "clear": ["ESSENTIAL"]},
            {"txnId": transfer, "kind": "TRANSFER"},
        ]),
    )
    .await
    .unwrap();
    let g = &confirmed[0];
    assert_eq!(
        g["applied"],
        json!(["KIND", "CATEGORY", "MERCHANT", "TAGS", "ESSENTIAL"])
    );
    assert_eq!(g["transaction"]["category"], "food.alcohol");
    assert_eq!(g["transaction"]["essential"], Value::Null);
    assert_eq!(prov(&g["transaction"], "CATEGORY")["source"], "HUMAN");
    assert_eq!(prov(&g["transaction"], "KIND")["source"], "LLM");
    assert_eq!(prov(&g["transaction"], "KIND")["confirmed"], true);
    assert_eq!(review(&w).await["total"], 0);

    // A later proposal can't touch what the user decided, but can add to it.
    let again = propose(
        &w,
        json!([{"txnId": groceries, "kind": "FEE", "category": "other.misc",
                "event": "Party", "confidence": 99}]),
    )
    .await
    .unwrap();
    assert_eq!(again[0]["skipped"], json!(["KIND", "CATEGORY"]));
    assert_eq!(again[0]["applied"], json!(["EVENT"]));
    assert_eq!(again[0]["transaction"]["kind"], "SPEND");
    assert_eq!(again[0]["transaction"]["category"], "food.alcohol");
    assert_eq!(again[0]["transaction"]["event"], "Party");

    // Confirming with nothing new to confirm writes no history.
    confirm(&w, json!([{"txnId": transfer}])).await.unwrap();
    let history = call(
        &w,
        "get_household_enrichment_history",
        json!({"txnId": transfer}),
    )
    .await
    .unwrap();
    assert_eq!(history["history"].as_array().unwrap().len(), 1);

    let history = call(
        &w,
        "get_household_enrichment_history",
        json!({"txnId": groceries}),
    )
    .await
    .unwrap();
    let history = history["history"].as_array().unwrap();
    assert_eq!(history.len(), 3);
    let actions: Vec<&str> = history
        .iter()
        .map(|h| h["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"CONFIRM"));
    assert_eq!(actions.iter().filter(|a| **a == "PROPOSE").count(), 2);
    let first = history
        .iter()
        .find(|h| h["confidence"] == 60)
        .expect("the first proposal");
    assert_eq!(first["source"], "LLM");
    assert_eq!(first["after"]["category"], "food.groceries");

    // The listing carries the enrichment too.
    let listed = call(
        &w,
        "list_household_transactions",
        json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap();
    assert_eq!(listed["transactions"][0]["kind"], "INCOME");
}

#[tokio::test]
async fn refusals_write_nothing() {
    let Some(w) = world().await else { return };
    let salary = &w.txns[0];
    let groceries = &w.txns[2];

    // One bad entry refuses the whole batch.
    let err = propose(
        &w,
        json!([
            {"txnId": salary, "kind": "INCOME", "confidence": 90},
            {"txnId": groceries, "category": "food.nope", "confidence": 90},
        ]),
    )
    .await
    .unwrap_err();
    assert!(err.contains("not a category"), "{err}");
    assert_eq!(review(&w).await["total"], 4);

    for (bad, needle) in [
        (
            json!([{"txnId": salary, "kind": "INCOME", "confidence": 101}]),
            "confidence",
        ),
        (json!([{"txnId": salary, "confidence": 90}]), "no fields"),
        (
            json!([{"txnId": salary, "kind": "INCOME", "confidence": 90},
                   {"txnId": salary, "kind": "SPEND", "confidence": 90}]),
            "twice",
        ),
        (
            json!([{"txnId": salary, "merchantId": "nope", "confidence": 90}]),
            "not a merchant",
        ),
        (
            json!([{"txnId": salary, "beneficiaryPersonId": "nope", "confidence": 90}]),
            "not a person",
        ),
        (
            json!([{"txnId": "missing", "kind": "SPEND", "confidence": 90}]),
            "",
        ),
    ] {
        let err = propose(&w, bad).await.unwrap_err();
        assert!(err.contains(needle), "{needle}: {err}");
    }
    let err = confirm(
        &w,
        json!([{"txnId": salary, "event": "Trip", "clear": ["EVENT"]}]),
    )
    .await
    .unwrap_err();
    assert!(err.contains("both set and cleared"), "{err}");

    // An outsider can neither propose, confirm, read the queue nor the history.
    for (tool, args) in [
        (
            "propose_household_enrichment",
            json!({"instanceId": w.instance,
                   "proposals": [{"txnId": salary, "kind": "INCOME", "confidence": 90}]}),
        ),
        (
            "confirm_household_enrichment",
            json!({"instanceId": w.instance, "confirmations": [{"txnId": salary}]}),
        ),
        (
            "list_household_needs_review",
            json!({"instanceId": w.instance}),
        ),
        ("get_household_enrichment_history", json!({"txnId": salary})),
    ] {
        assert!(
            call_tool(&w.f, &w.outsider_token, tool, args)
                .await
                .is_err(),
            "{tool}"
        );
    }
    assert_eq!(review(&w).await["total"], 4);
}
