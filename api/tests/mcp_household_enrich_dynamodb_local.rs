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
    /// Event name → id.
    events: std::collections::HashMap<String, String>,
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
    // A transaction's event is one of the household's, by id.
    let mut events = std::collections::HashMap::new();
    for name in ["Party", "Trip"] {
        let created = call_tool(
            &f,
            &token,
            "create_household_event",
            json!({"instanceId": instance, "name": name}),
        )
        .await
        .unwrap();
        events.insert(
            name.to_string(),
            created["event"]["id"].as_str().unwrap().to_string(),
        );
    }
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
        events,
        txns,
    })
}

/// Calls a tool asking for whole transactions back (`verbose`), which most
/// assertions here read, unless the test says otherwise.
async fn call(w: &World, name: &str, mut args: Value) -> Result<Value, String> {
    if args.get("verbose").is_none() {
        args["verbose"] = json!(true);
    }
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
async fn events_are_records_a_transaction_names_by_id() {
    let Some(w) = world().await else { return };
    let groceries = w.txns[2].clone();

    let created = call(
        &w,
        "create_household_event",
        json!({"instanceId": w.instance, "name": " Japan 2026 ",
               "description": " 3-17 May 2026: flights, hotels, anything in yen "}),
    )
    .await
    .unwrap()["event"]
        .clone();
    assert_eq!(created["name"], "Japan 2026");
    assert_eq!(
        created["description"],
        "3-17 May 2026: flights, hotels, anything in yen"
    );
    assert_eq!(created["archived"], false);
    let id = created["id"].clone();
    let dup = call(
        &w,
        "create_household_event",
        json!({"instanceId": w.instance, "name": "JAPAN 2026"}),
    )
    .await
    .unwrap_err();
    assert!(dup.contains("already an event"), "{dup}");

    // Only an event of the household can be given to a transaction — by a
    // proposal, a confirmation or a rule. A name is not an id.
    for bad in ["nope", "Japan 2026"] {
        let err = propose(
            &w,
            json!([{"txnId": groceries, "eventId": bad, "confidence": 90}]),
        )
        .await
        .unwrap_err();
        assert!(err.contains("not an event of this household"), "{err}");
        let err = confirm(&w, json!([{"txnId": groceries, "eventId": bad}]))
            .await
            .unwrap_err();
        assert!(err.contains("not an event of this household"), "{err}");
    }
    let err = call(
        &w,
        "create_household_rule",
        json!({"instanceId": w.instance, "name": "Trips", "priority": 100,
               "match": {"descriptionContains": "woolworths"},
               "set": {"eventId": "nope"}}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("not an event of this household"), "{err}");
    let ok = propose(
        &w,
        json!([{"txnId": groceries, "eventId": id, "confidence": 90}]),
    )
    .await
    .unwrap();
    assert_eq!(ok[0]["applied"], json!(["EVENT"]));
    assert_eq!(ok[0]["transaction"]["eventId"], id);

    // A rename changes the event, not the transactions that carry its id.
    let renamed = call(
        &w,
        "update_household_event",
        json!({"instanceId": w.instance, "id": id, "name": "Japan trip"}),
    )
    .await
    .unwrap()["event"]
        .clone();
    assert_eq!(renamed["name"], "Japan trip");
    assert_eq!(renamed["description"], created["description"]);
    let taken = call(
        &w,
        "update_household_event",
        json!({"instanceId": w.instance, "id": id, "name": "party"}),
    )
    .await
    .unwrap_err();
    assert!(taken.contains("already an event"), "{taken}");

    // Only what is passed changes; a blank description removes it.
    let archived = call(
        &w,
        "update_household_event",
        json!({"instanceId": w.instance, "id": id, "archived": true}),
    )
    .await
    .unwrap()["event"]
        .clone();
    assert_eq!(archived["archived"], true);
    assert_eq!(archived["name"], "Japan trip");
    assert_eq!(archived["description"], created["description"]);
    let cleared = call(
        &w,
        "update_household_event",
        json!({"instanceId": w.instance, "id": id, "description": ""}),
    )
    .await
    .unwrap()["event"]
        .clone();
    assert_eq!(cleared["description"], Value::Null);
    assert_eq!(cleared["archived"], true);

    // Archived: hidden and no longer given out, but the transaction that
    // has it keeps it.
    let names = |v: &Value| -> Vec<String> {
        v["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_string())
            .collect()
    };
    let listed = call(
        &w,
        "list_household_events",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    assert_eq!(names(&listed), ["Party", "Trip"]);
    let all = call(
        &w,
        "list_household_events",
        json!({"instanceId": w.instance, "includeArchived": true}),
    )
    .await
    .unwrap();
    assert_eq!(names(&all), ["Japan trip", "Party", "Trip"]);
    let other = w.txns[0].clone();
    let err = propose(
        &w,
        json!([{"txnId": other, "eventId": id, "confidence": 90}]),
    )
    .await
    .unwrap_err();
    assert!(err.contains("archived"), "{err}");
    let kept = confirm(&w, json!([{"txnId": groceries}])).await.unwrap();
    assert_eq!(kept[0]["transaction"]["eventId"], id);

    let missing = call(
        &w,
        "update_household_event",
        json!({"instanceId": w.instance, "id": "nope", "archived": true}),
    )
    .await
    .unwrap_err();
    assert!(missing.contains("missing"), "{missing}");

    // An outsider can neither see nor add them.
    for (tool, args) in [
        ("list_household_events", json!({"instanceId": w.instance})),
        (
            "create_household_event",
            json!({"instanceId": w.instance, "name": "X"}),
        ),
        (
            "update_household_event",
            json!({"instanceId": w.instance, "id": id, "archived": false}),
        ),
    ] {
        assert!(
            call_tool(&w.f, &w.outsider_token, tool, args)
                .await
                .is_err(),
            "{tool}"
        );
    }
}

/// Rows written before events had ids named their event; `cli household
/// migrate-events` moves them onto the event's id.
#[tokio::test]
async fn names_stored_before_events_had_ids_are_migrated() {
    use toolbox::db::Handler as _;
    use toolbox::household::event::migrate_stored_names;
    let Some(w) = world().await else { return };
    let [salary, transfer, groceries, _notice] = &w.txns[..] else {
        panic!("expected four transactions, got {:?}", w.txns);
    };
    let db = w.f.db();
    // As they were stored: a known event under another case, one with no
    // record yet, and a confirmed one whose provenance must survive.
    for (id, json) in [
        (salary, r#"{"kind":"income","event":"PARTY"}"#),
        (transfer, r#"{"kind":"spend","event":"38 Hay Ave build"}"#),
        (
            groceries,
            r#"{"kind":"spend","event":"38 hay ave build",
                "prov":{"event":{"source":"human","confidence":100,"confirmed":true}}}"#,
        ),
    ] {
        let e: db::TxnEnrichment = serde_json::from_str(json).unwrap();
        assert!(
            db.rewrite_household_txn_enrichment(id, 0, &e)
                .await
                .unwrap()
        );
    }
    let instance = || async {
        db.get_instances(&[w.instance.as_str()])
            .await
            .unwrap()
            .into_iter()
            .next()
            .flatten()
            .unwrap()
    };

    let dry = migrate_stored_names(db, &instance().await, true)
        .await
        .unwrap();
    assert_eq!(dry.rewritten, 3);
    assert_eq!(instance().await.household_events.len(), 2);

    let done = migrate_stored_names(db, &instance().await, false)
        .await
        .unwrap();
    assert_eq!(done.rewritten, 3);
    let created: Vec<_> = done.names.iter().filter(|n| n.2).collect();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].0, "38 Hay Ave build");
    assert_eq!(created[0].3, 2);
    let build = created[0].1.clone();

    let read = call(
        &w,
        "get_household_transactions",
        json!({"instanceId": w.instance, "ids": [salary, transfer, groceries]}),
    )
    .await
    .unwrap();
    let by_id = |id: &String| {
        read["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == **id)
            .unwrap()
    };
    assert_eq!(by_id(salary)["eventId"], w.events["Party"]);
    assert_eq!(by_id(transfer)["eventId"], build);
    assert_eq!(by_id(groceries)["eventId"], build);
    assert_eq!(prov(by_id(groceries), "EVENT")["confirmed"], true);
    let listed = call(
        &w,
        "list_household_events",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    assert_eq!(listed["events"].as_array().unwrap().len(), 3);

    // Again: nothing left to do.
    let again = migrate_stored_names(db, &instance().await, false)
        .await
        .unwrap();
    assert_eq!(again, Default::default());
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
                "eventId": w.events["Party"], "confidence": 99}]),
    )
    .await
    .unwrap();
    assert_eq!(again[0]["skipped"], json!(["KIND", "CATEGORY"]));
    assert_eq!(again[0]["applied"], json!(["EVENT"]));
    assert_eq!(again[0]["transaction"]["kind"], "SPEND");
    assert_eq!(again[0]["transaction"]["category"], "food.alcohol");
    assert_eq!(again[0]["transaction"]["eventId"], w.events["Party"]);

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
        json!([{"txnId": salary, "eventId": w.events["Trip"], "clear": ["EVENT"]}]),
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

/// Rules: previewed, created, applied on demand and at import, in priority
/// order, outranking an AI client and never a person.
async fn follow_ups(w: &World) -> Vec<Value> {
    call(
        w,
        "list_household_follow_ups",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap()["transactions"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn transactions_are_read_by_id() {
    let Some(w) = world().await else {
        return;
    };
    let (a, b) = (w.txns[2].clone(), w.txns[0].clone());
    let got = call(
        &w,
        "get_household_transactions",
        json!({"instanceId": w.instance, "ids": [a, "no-such-id", b]}),
    )
    .await
    .unwrap();
    // In the order asked; an id the instance doesn't have is left out.
    let ids: Vec<&str> = got["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [a.as_str(), b.as_str()]);

    let too_many: Vec<String> = (0..101).map(|i| format!("x{i}")).collect();
    let err = call(
        &w,
        "get_household_transactions",
        json!({"instanceId": w.instance, "ids": too_many}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("at most 100"), "{err}");
}

#[tokio::test]
async fn follow_up_flags() {
    let Some(w) = world().await else {
        return;
    };
    let (salary, groceries) = (w.txns[0].clone(), w.txns[2].clone());
    assert!(follow_ups(&w).await.is_empty());
    assert_eq!(review(&w).await["followUps"], 0);

    propose(
        &w,
        json!([{"txnId": groceries, "kind": "SPEND", "category": "food.groceries",
                "confidence": 90}]),
    )
    .await
    .unwrap();

    // Flagging says nothing about the values: they stay as proposed, unconfirmed.
    let flagged = call(
        &w,
        "flag_household_follow_up",
        json!({"instanceId": w.instance, "txnIds": [groceries, salary], "note": " which shop? "}),
    )
    .await
    .unwrap();
    let t = &flagged["transactions"][0];
    assert_eq!(t["followUp"]["note"], "which shop?");
    assert_eq!(t["kind"], "SPEND");
    assert_eq!(prov(t, "KIND")["confirmed"], false);
    // A transaction with nothing proposed can be flagged too.
    assert!(flagged["transactions"][1]["kind"].is_null());

    let listed = follow_ups(&w).await;
    assert_eq!(listed.len(), 2);
    assert_eq!(review(&w).await["followUps"], 2);

    // Without `verbose`, a write returns ids only.
    let brief = call_tool(
        &w.f,
        &w.token,
        "flag_household_follow_up",
        json!({"instanceId": w.instance, "txnIds": [groceries], "note": "which shop?"}),
    )
    .await
    .unwrap();
    assert_eq!(brief["transactions"], json!([{"id": groceries}]));

    // A proposal and a confirmation both leave the flag alone.
    propose(
        &w,
        json!([{"txnId": groceries, "tags": ["weekly"], "confidence": 70}]),
    )
    .await
    .unwrap();
    let confirmed = confirm(&w, json!([{"txnId": groceries}])).await.unwrap();
    assert_eq!(
        confirmed[0]["transaction"]["followUp"]["note"],
        "which shop?"
    );

    // The history records the flag as its own action.
    let history = call(
        &w,
        "get_household_enrichment_history",
        json!({"txnId": groceries}),
    )
    .await
    .unwrap();
    assert!(
        history["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "FOLLOW_UP")
    );

    // Refusals: too long a note, an unknown transaction, an outsider.
    let long = "x".repeat(501);
    assert!(
        call(
            &w,
            "flag_household_follow_up",
            json!({"instanceId": w.instance, "txnIds": [salary], "note": long}),
        )
        .await
        .is_err()
    );
    assert!(
        call(
            &w,
            "clear_household_follow_up",
            json!({"instanceId": w.instance, "txnIds": [salary, "nope"]}),
        )
        .await
        .is_err()
    );
    for tool in [
        "list_household_follow_ups",
        "flag_household_follow_up",
        "clear_household_follow_up",
    ] {
        assert!(
            call_tool(
                &w.f,
                &w.outsider_token,
                tool,
                json!({"instanceId": w.instance, "txnIds": [salary]}),
            )
            .await
            .is_err(),
            "{tool}"
        );
    }
    assert_eq!(follow_ups(&w).await.len(), 2);

    // Clearing takes it off; clearing again is a no-op.
    for _ in 0..2 {
        let cleared = call(
            &w,
            "clear_household_follow_up",
            json!({"instanceId": w.instance, "txnIds": [groceries]}),
        )
        .await
        .unwrap();
        assert!(cleared["transactions"][0]["followUp"].is_null());
    }
    let left = follow_ups(&w).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["id"], salary.as_str());
}

#[tokio::test]
async fn rules_apply_on_demand_and_at_import() {
    let Some(w) = world().await else { return };
    let [salary, transfer, groceries, notice] = &w.txns[..] else {
        panic!("expected four transactions, got {:?}", w.txns);
    };
    let listed = call(
        &w,
        "list_household_rules",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    assert_eq!(listed["rules"], json!([]));

    // An AI guess on the groceries, and the user's decision on the salary.
    propose(
        &w,
        json!([{"txnId": groceries, "kind": "FEE", "category": "other.misc", "confidence": 90}]),
    )
    .await
    .unwrap();
    confirm(&w, json!([{"txnId": salary, "kind": "TAX"}]))
        .await
        .unwrap();

    let preview = call(
        &w,
        "preview_household_rule",
        json!({"instanceId": w.instance, "match": {"descriptionContains": "woolworths"}}),
    )
    .await
    .unwrap();
    assert_eq!(preview["matches"]["total"], 1);
    assert_eq!(preview["matches"]["transactions"][0]["id"], *groceries);

    let rule = |name: &str, priority: i64, m: Value, set: Value| {
        json!({"instanceId": w.instance, "name": name, "priority": priority,
               "match": m, "set": set})
    };
    let general = call(
        &w,
        "create_household_rule",
        rule(
            "Groceries",
            100,
            json!({"bankCategory": "groceries", "amountMaxCents": -1}),
            json!({"kind": "SPEND", "category": "food.groceries", "essential": true}),
        ),
    )
    .await
    .unwrap()["rule"]
        .clone();
    assert_eq!(general["match"]["bankCategory"], "GROCERIES");
    assert_eq!(general["set"]["category"], "food.groceries");
    let specific = call(
        &w,
        "create_household_rule",
        rule(
            "Woolworths is alcohol here",
            10,
            json!({"descriptionContains": " Woolworths  1234 "}),
            json!({"category": "food.alcohol"}),
        ),
    )
    .await
    .unwrap()["rule"]
        .clone();
    assert_eq!(specific["match"]["descriptionContains"], "WOOLWORTHS 1234");
    for (name, m, set) in [
        (
            "Notices",
            json!({"descriptionContains": "debit int rate"}),
            json!({"kind": "NOTICE"}),
        ),
        (
            "Salary",
            json!({"bankTxnType": "salary"}),
            json!({"kind": "INCOME"}),
        ),
    ] {
        call(&w, "create_household_rule", rule(name, 100, m, set))
            .await
            .unwrap();
    }
    // Creating rules changed nothing yet.
    assert_eq!(review(&w).await["total"], 2);

    let applied = call(
        &w,
        "apply_household_rules",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap()["applied"]
        .clone();
    assert_eq!(applied, json!({"checked": 4, "changed": 2, "more": false}));
    let again = call(
        &w,
        "apply_household_rules",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    assert_eq!(again["applied"]["changed"], 0);

    let listed = call(
        &w,
        "list_household_transactions",
        json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap();
    let by_id = |id: &str| {
        listed["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap()
            .clone()
    };
    // The rules replaced the AI's guess, the specific one winning its field.
    let g = by_id(groceries);
    assert_eq!(g["kind"], "SPEND");
    assert_eq!(g["category"], "food.alcohol");
    assert_eq!(g["essential"], true);
    assert_eq!(prov(&g, "CATEGORY")["source"], "RULE");
    assert_eq!(prov(&g, "CATEGORY")["ruleId"], specific["id"]);
    assert_eq!(prov(&g, "KIND")["ruleId"], general["id"]);
    assert_eq!(by_id(notice)["kind"], "NOTICE");
    // The user's decision on the salary stands, and the transfer matched nothing.
    assert_eq!(by_id(salary)["kind"], "TAX");
    assert_eq!(by_id(transfer)["kind"], Value::Null);
    assert_eq!(review(&w).await["total"], 1);

    // An AI client can't overwrite a rule's value.
    let later = propose(
        &w,
        json!([{"txnId": groceries, "kind": "FEE", "eventId": w.events["Party"], "confidence": 99}]),
    )
    .await
    .unwrap();
    assert_eq!(later[0]["skipped"], json!(["KIND"]));
    assert_eq!(later[0]["applied"], json!(["EVENT"]));
    let history = call(
        &w,
        "get_household_enrichment_history",
        json!({"txnId": groceries}),
    )
    .await
    .unwrap();
    assert!(
        history["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["source"] == "RULE" && h["action"] == "PROPOSE")
    );

    // A disabled rule stops applying; what it set stays.
    let mut off = rule(
        "Groceries",
        100,
        json!({"bankCategory": "groceries"}),
        json!({"kind": "SPEND"}),
    );
    off["id"] = general["id"].clone();
    off["disabled"] = json!(true);
    let updated = call(&w, "update_household_rule", off).await.unwrap();
    assert_eq!(updated["rule"]["disabled"], true);
    assert_eq!(updated["rule"]["set"]["category"], Value::Null);

    // A new import is enriched as it arrives: the salary rule and the
    // specific Woolworths rule hit, the disabled one doesn't.
    let account = by_id(salary)["accountId"].clone();
    let feb = "Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,\
Category,Merchant Name,Processed On
10 Feb 26,-50.00,123456789,,EFTPOS DEBIT,WOOLWORTHS 1234 SYDNEY,19050.00,Groceries,Woolworths,10 Feb 26
05 Feb 26,10000.00,123456789,,SALARY,ACME PTY LTD,19100.00,Income,,05 Feb 26
";
    call(
        &w,
        "import_household_statement",
        json!({"accountId": account, "filename": "feb.csv", "content": feb}),
    )
    .await
    .unwrap();
    let feb = call(
        &w,
        "list_household_transactions",
        json!({"instanceId": w.instance, "from": "2026-02-01", "to": "2026-02-28"}),
    )
    .await
    .unwrap();
    let feb = feb["transactions"].as_array().unwrap();
    assert_eq!(feb[0]["kind"], "INCOME");
    assert_eq!(prov(&feb[0], "KIND")["source"], "RULE");
    assert_eq!(feb[1]["category"], "food.alcohol");
    assert_eq!(feb[1]["kind"], Value::Null);

    // Refusals, and an outsider.
    for (bad, needle) in [
        (
            rule(
                "x",
                100,
                json!({"accountId": account}),
                json!({"kind": "SPEND"}),
            ),
            "too broad",
        ),
        (
            rule(
                "x",
                100,
                json!({"descriptionContains": "ab"}),
                json!({"kind": "SPEND"}),
            ),
            "at least 3",
        ),
        (
            rule("x", 100, json!({"bankCategory": "Fuel"}), json!({})),
            "at least one field",
        ),
        (
            rule(
                "x",
                100,
                json!({"bankCategory": "Fuel"}),
                json!({"category": "nope.nope"}),
            ),
            "not a category",
        ),
        (
            rule(
                "x",
                100,
                json!({"bankCategory": "Fuel"}),
                json!({"merchantId": "nope"}),
            ),
            "not a merchant",
        ),
        (
            rule(
                "x",
                100,
                json!({"bankCategory": "Fuel", "accountId": "nope"}),
                json!({"kind": "SPEND"}),
            ),
            "",
        ),
    ] {
        let err = call(&w, "create_household_rule", bad).await.unwrap_err();
        assert!(err.contains(needle), "{needle}: {err}");
    }
    for (tool, args) in [
        ("list_household_rules", json!({"instanceId": w.instance})),
        ("apply_household_rules", json!({"instanceId": w.instance})),
        (
            "preview_household_rule",
            json!({"instanceId": w.instance, "match": {"bankCategory": "Fuel"}}),
        ),
        (
            "create_household_rule",
            rule(
                "x",
                100,
                json!({"bankCategory": "Fuel"}),
                json!({"kind": "SPEND"}),
            ),
        ),
        (
            "update_household_rule",
            json!({"id": specific["id"], "name": "x",
                   "match": {"bankCategory": "Fuel"}, "set": {"kind": "SPEND"}}),
        ),
    ] {
        assert!(
            call_tool(&w.f, &w.outsider_token, tool, args)
                .await
                .is_err(),
            "{tool}"
        );
    }
}
