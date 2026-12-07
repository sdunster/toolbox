//! Integration tests for household links against **DynamoDB Local**, through
//! the real schema and `mcp::handle_post` with real `mtoa_` tokens. The
//! statements are synthetic, in NAB's export shape.
//!
//!   - transfer suggestions, and linking a pair: both sides written
//!     together, the kind pinned until unlinked, idempotent;
//!   - a refund linked to its purchase, and what a purchase can take;
//!   - a split proposed, reviewed, confirmed and cleared;
//!   - refusals that write nothing, and an outsider.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_links_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db;

const HEADER: &str = "Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,\
Category,Merchant Name,Processed On";

/// The everyday account, newest first.
const EVERYDAY: &str = "\
21 Jan 26,-200.00,111111111,,TRANSFER DEBIT,Transfer to savings,9150.00,,,21 Jan 26
20 Jan 26,30.00,111111111,,MISCELLANEOUS CREDIT,KMART 1234 REFUND,9350.00,,,20 Jan 26
12 Jan 26,-80.00,111111111,,EFTPOS DEBIT,KMART 1234 SYDNEY,9320.00,,,12 Jan 26
10 Jan 26,-100.00,111111111,,EFTPOS DEBIT,WOOLWORTHS 1234 SYDNEY,9400.00,,,10 Jan 26
09 Jan 26,-500.00,111111111,,TRANSFER DEBIT,ONLINE X0001234567 Linked Acc Trns,9500.00,,,09 Jan 26
05 Jan 26,10000.00,111111111,,SALARY,ACME PTY LTD,10000.00,,,05 Jan 26
";

/// The savings account, newest first.
const SAVINGS: &str = "\
22 Jan 26,200.00,222222222,,TRANSFER CREDIT,Transfer from everyday,700.00,,,22 Jan 26
09 Jan 26,500.00,222222222,,TRANSFER CREDIT,ONLINE X0001234567 Linked Acc Trns,500.00,,,09 Jan 26
";

struct World {
    f: Fixture,
    instance: String,
    token: String,
    outsider_token: String,
    /// Event name → id.
    events: std::collections::HashMap<String, String>,
    txns: Vec<Value>,
}

impl World {
    /// The id of the transaction in `account` ("111…"/"222…" by its first
    /// digit) whose description contains `needle`.
    fn id(&self, needle: &str, positive: bool) -> String {
        self.txns
            .iter()
            .find(|t| {
                t["description"].as_str().unwrap().contains(needle)
                    && (t["amountCents"].as_i64().unwrap() > 0) == positive
            })
            .unwrap_or_else(|| panic!("no transaction matching {needle}"))["id"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

async fn world(slug: &str) -> Option<World> {
    let prefix = local_db_prefix().await?;
    let f = fixture(&prefix).await;
    let (instance, _) = make_instance(&f, slug, db::InstanceKind::Household).await;
    let member = make_user(&f, &format!("{slug}-member"), false).await;
    let outsider = make_user(&f, &format!("{slug}-outsider"), false).await;
    add_member(&f, &member, &instance, false).await;
    let token = access_token_for(&f, &member).await;
    // A transaction's event is one of the household's, by id.
    let mut events = std::collections::HashMap::new();
    for name in ["Trip"] {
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
    for (name, number, rows) in [
        ("Everyday", "111111111", EVERYDAY),
        ("Savings", "222222222", SAVINGS),
    ] {
        let account = call_tool(
            &f,
            &token,
            "create_household_account",
            json!({"instanceId": instance, "name": name, "institution": "nab",
                   "accountType": "TRANSACTION", "accountNumber": number}),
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
            json!({"accountId": account, "filename": format!("{name}.csv"),
                   "content": format!("{HEADER}\n{rows}")}),
        )
        .await
        .unwrap();
    }
    let txns = call_tool(
        &f,
        &token,
        "list_household_transactions",
        json!({"instanceId": instance, "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap()["transactions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(txns.len(), 8);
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

async fn suggestions(w: &World) -> Value {
    call(
        w,
        "suggest_household_transfers",
        json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap()["suggestions"]
        .clone()
}

async fn link_transfer(w: &World, a: &str, b: &str, confidence: i64) -> Result<Value, String> {
    call(
        w,
        "link_household_transfer",
        json!({"instanceId": w.instance, "txnId": a, "otherTxnId": b, "confidence": confidence}),
    )
    .await
    .map(|v| v["link"].clone())
}

async fn unlink(w: &World, txn: &str, link: &str) -> Result<Value, String> {
    call(
        w,
        "unlink_household_transaction",
        json!({"instanceId": w.instance, "txnId": txn, "link": link}),
    )
    .await
    .map(|v| v["link"].clone())
}

async fn confirm(w: &World, confirmation: Value) -> Result<Value, String> {
    call(
        w,
        "confirm_household_enrichment",
        json!({"instanceId": w.instance, "confirmations": [confirmation]}),
    )
    .await
    .map(|v| v["results"][0].clone())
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
async fn transfers_are_suggested_linked_and_unlinked() {
    let Some(w) = world("mcp-hh-links-transfer").await else {
        return;
    };
    let out = w.id("ONLINE X0001234567", false);
    let into = w.id("ONLINE X0001234567", true);
    let later_out = w.id("Transfer to savings", false);
    let later_in = w.id("Transfer from everyday", true);

    // Two pairs: the one sharing a reference, and the one a day apart.
    let found = suggestions(&w).await;
    assert_eq!(found["total"], 2);
    let first = &found["suggestions"][0];
    assert_eq!(first["fromTransaction"]["id"], out.as_str());
    assert_eq!(first["toTransaction"]["id"], into.as_str());
    assert_eq!(first["sharedReference"], "X0001234567");
    assert_eq!(first["daysApart"], 0);
    assert_eq!(first["alternatives"], 0);
    let second = &found["suggestions"][1];
    assert_eq!(second["fromTransaction"]["id"], later_out.as_str());
    assert_eq!(second["toTransaction"]["id"], later_in.as_str());
    assert_eq!(second["daysApart"], 1);
    assert_eq!(second["sharedReference"], Value::Null);

    // Linking writes both sides: each names the other and is a transfer.
    let linked = link_transfer(&w, &out, &into, 95).await.unwrap();
    assert_eq!(linked["changed"], true);
    let (a, b) = (&linked["transactions"][0], &linked["transactions"][1]);
    assert_eq!(a["transferTxnId"], into.as_str());
    assert_eq!(b["transferTxnId"], out.as_str());
    for t in [a, b] {
        assert_eq!(t["kind"], "TRANSFER");
        assert_eq!(t["category"], "transfer.internal");
        let p = prov(t, "TRANSFER");
        assert_eq!(p["source"], "LLM");
        assert_eq!(p["confidence"], 95);
        assert_eq!(p["confirmed"], false);
    }
    // The same pair again, either way round, writes nothing.
    assert_eq!(
        link_transfer(&w, &into, &out, 50).await.unwrap()["changed"],
        false
    );
    // It no longer shows up as a suggestion.
    assert_eq!(suggestions(&w).await["total"], 1);

    // A linked side can't be linked elsewhere, and its kind is pinned.
    let err = link_transfer(&w, &out, &later_in, 90).await.unwrap_err();
    assert!(
        err.contains("differ") || err.contains("already linked"),
        "{err}"
    );
    let err = link_transfer(&w, &later_out, &into, 90).await.unwrap_err();
    assert!(
        err.contains("differ") || err.contains("already linked"),
        "{err}"
    );
    let proposed = call(
        &w,
        "propose_household_enrichment",
        json!({"instanceId": w.instance, "proposals": [
            {"txnId": out, "kind": "SPEND", "eventId": w.events["Trip"], "confidence": 99}]}),
    )
    .await
    .unwrap()["results"][0]
        .clone();
    assert_eq!(proposed["skipped"], json!(["KIND"]));
    assert_eq!(proposed["transaction"]["kind"], "TRANSFER");
    let err = confirm(&w, json!({"txnId": out, "kind": "SPEND"}))
        .await
        .unwrap_err();
    assert!(err.contains("unlink"), "{err}");
    let err = confirm(&w, json!({"txnId": out, "clear": ["TRANSFER"]}))
        .await
        .unwrap_err();
    assert!(err.contains("unlinking"), "{err}");

    // Confirming the transaction confirms its link too.
    let confirmed = confirm(&w, json!({"txnId": out})).await.unwrap();
    assert_eq!(
        prov(&confirmed["transaction"], "TRANSFER")["confirmed"],
        true
    );

    // What isn't a transfer is refused: the same account, unequal amounts.
    let salary = w.id("ACME", true);
    assert!(link_transfer(&w, &later_out, &salary, 90).await.is_err());
    assert!(link_transfer(&w, &later_out, &into, 90).await.is_err());
    assert!(link_transfer(&w, &later_out, "nope", 90).await.is_err());
    assert!(link_transfer(&w, &later_out, &later_in, 101).await.is_err());

    // Unlinking clears both sides and keeps the kind; again changes nothing.
    let unlinked = unlink(&w, &into, "TRANSFER").await.unwrap();
    assert_eq!(unlinked["changed"], true);
    for t in unlinked["transactions"].as_array().unwrap() {
        assert_eq!(t["transferTxnId"], Value::Null);
        assert_eq!(t["kind"], "TRANSFER");
        assert_eq!(prov(t, "TRANSFER"), &Value::Null);
    }
    assert_eq!(
        unlink(&w, &into, "TRANSFER").await.unwrap()["changed"],
        false
    );
    // Each change is in the history, the unlink as a person's.
    let history = call(
        &w,
        "get_household_enrichment_history",
        json!({"txnId": into}),
    )
    .await
    .unwrap()["history"]
        .clone();
    let history = history.as_array().unwrap();
    assert_eq!(history.len(), 2);
    let by = |source: &str| history.iter().find(|h| h["source"] == source).unwrap();
    assert_eq!(by("HUMAN")["fields"], json!(["TRANSFER"]));
    assert_eq!(by("HUMAN")["linksAfter"]["transferTxnId"], Value::Null);
    assert_eq!(by("LLM")["linksAfter"]["transferTxnId"], out.as_str());
    // Once unlinked the kind can change again.
    confirm(&w, json!({"txnId": into, "kind": "INCOME"}))
        .await
        .unwrap();

    // An outsider can do none of it.
    for (tool, args) in [
        (
            "suggest_household_transfers",
            json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31"}),
        ),
        (
            "link_household_transfer",
            json!({"instanceId": w.instance, "txnId": later_out, "otherTxnId": later_in,
                   "confidence": 90}),
        ),
        (
            "link_household_refund",
            json!({"instanceId": w.instance, "refundTxnId": later_in,
                   "purchaseTxnId": later_out, "confidence": 90}),
        ),
        (
            "unlink_household_transaction",
            json!({"instanceId": w.instance, "txnId": out, "link": "TRANSFER"}),
        ),
        (
            "split_household_transaction",
            json!({"instanceId": w.instance, "txnId": later_out, "confidence": 90,
                   "parts": [{"amountCents": -10000}, {"amountCents": -10000}]}),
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

#[tokio::test]
async fn refunds_link_to_their_purchase() {
    let Some(w) = world("mcp-hh-links-refund").await else {
        return;
    };
    let purchase = w.id("KMART 1234 SYDNEY", false);
    let refund = w.id("KMART 1234 REFUND", true);
    let too_big = w.id("Transfer from everyday", true);
    let link = |r: String, p: String| {
        let w = &w;
        async move {
            call(
                w,
                "link_household_refund",
                json!({"instanceId": w.instance, "refundTxnId": r, "purchaseTxnId": p,
                       "confidence": 70}),
            )
            .await
            .map(|v| v["link"].clone())
        }
    };

    let linked = link(refund.clone(), purchase.clone()).await.unwrap();
    assert_eq!(linked["changed"], true);
    let (r, p) = (&linked["transactions"][0], &linked["transactions"][1]);
    assert_eq!(r["refundOfTxnId"], purchase.as_str());
    assert_eq!(r["kind"], "REFUND");
    assert_eq!(prov(r, "REFUND")["confidence"], 70);
    assert_eq!(p["refundedByTxnIds"], json!([refund]));
    assert_eq!(p["kind"], Value::Null);
    assert_eq!(
        link(refund.clone(), purchase.clone()).await.unwrap()["changed"],
        false
    );
    // At confidence 70 the refund waits in the review queue.
    let review = call(
        &w,
        "list_household_needs_review",
        json!({"instanceId": w.instance, "limit": 200}),
    )
    .await
    .unwrap()["review"]
        .clone();
    assert!(
        review["items"].as_array().unwrap().iter().any(|i| {
            i["transaction"]["id"] == refund.as_str() && i["reason"] == "LOW_CONFIDENCE"
        })
    );

    // More than the purchase, the wrong way round, or before it: refused.
    let err = link(too_big.clone(), purchase.clone()).await.unwrap_err();
    assert!(err.contains("more than"), "{err}");
    assert!(link(purchase.clone(), refund.clone()).await.is_err());
    let woolworths = w.id("WOOLWORTHS", false);
    let err = link(refund.clone(), woolworths).await.unwrap_err();
    assert!(err.contains("already a refund"), "{err}");

    // Unlinking names the refund, and takes it off the purchase.
    let err = unlink(&w, &purchase, "REFUND").await.unwrap_err();
    assert!(err.contains("name the refund"), "{err}");
    let unlinked = unlink(&w, &refund, "REFUND").await.unwrap();
    assert_eq!(unlinked["changed"], true);
    assert_eq!(unlinked["transactions"][0]["refundOfTxnId"], Value::Null);
    assert_eq!(unlinked["transactions"][1]["refundedByTxnIds"], json!([]));
}

#[tokio::test]
async fn a_split_is_proposed_confirmed_and_cleared() {
    let Some(w) = world("mcp-hh-links-split").await else {
        return;
    };
    let shop = w.id("WOOLWORTHS", false);
    let split = |parts: Value, confidence: i64| {
        let (w, shop) = (&w, shop.clone());
        async move {
            call(
                w,
                "split_household_transaction",
                json!({"instanceId": w.instance, "txnId": shop, "parts": parts,
                       "confidence": confidence}),
            )
            .await
            .map(|v| v["result"].clone())
        }
    };
    let parts = json!([
        {"amountCents": -7000, "category": "food.groceries", "note": "The shop"},
        {"amountCents": -3000, "category": "shopping.gifts", "kind": "SPEND"},
    ]);

    let done = split(parts.clone(), 60).await.unwrap();
    assert_eq!(done["applied"], json!(["SPLITS"]));
    let t = &done["transaction"];
    assert_eq!(t["splits"][0]["amountCents"], -7000);
    assert_eq!(t["splits"][0]["note"], "The shop");
    assert_eq!(t["splits"][1]["category"], "shopping.gifts");
    assert_eq!(t["splits"][1]["kind"], "SPEND");
    assert_eq!(t["splits"][0]["kind"], Value::Null);
    assert_eq!(prov(t, "SPLITS")["confidence"], 60);
    // The same again writes nothing.
    assert_eq!(
        split(parts.clone(), 60).await.unwrap()["applied"],
        json!([])
    );

    // Parts must add up, share the sign, and name real categories.
    for (bad, needle) in [
        (
            json!([{"amountCents": -7000}, {"amountCents": -2000}]),
            "add up",
        ),
        (
            json!([{"amountCents": -11000}, {"amountCents": 1000}]),
            "signed like",
        ),
        (json!([{"amountCents": -10000}]), "2 to 20"),
        (
            json!([{"amountCents": -7000, "category": "nope"}, {"amountCents": -3000}]),
            "part 1",
        ),
        (
            json!([{"amountCents": -7000, "merchantId": "nope"}, {"amountCents": -3000}]),
            "merchant",
        ),
    ] {
        let err = split(bad, 60).await.unwrap_err();
        assert!(err.contains(needle), "{needle}: {err}");
    }

    // Once confirmed, a proposal leaves it alone.
    confirm(&w, json!({"txnId": shop, "kind": "SPEND"}))
        .await
        .unwrap();
    let other = json!([{"amountCents": -5000}, {"amountCents": -5000}]);
    let skipped = split(other.clone(), 99).await.unwrap();
    assert_eq!(skipped["skipped"], json!(["SPLITS"]));
    assert_eq!(skipped["transaction"]["splits"][0]["amountCents"], -7000);

    // A person clears it; then it can be split afresh.
    let cleared = confirm(&w, json!({"txnId": shop, "clear": ["SPLITS"]}))
        .await
        .unwrap();
    assert_eq!(cleared["transaction"]["splits"], json!([]));
    assert_eq!(
        split(other, 99).await.unwrap()["applied"],
        json!(["SPLITS"])
    );

    // A split transaction can't become a transfer, nor a transfer be split.
    let out = w.id("Transfer to savings", false);
    let into = w.id("Transfer from everyday", true);
    link_transfer(&w, &out, &into, 90).await.unwrap();
    let err = call(
        &w,
        "split_household_transaction",
        json!({"instanceId": w.instance, "txnId": out, "confidence": 90,
               "parts": [{"amountCents": -10000}, {"amountCents": -10000}]}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("transfer"), "{err}");
}

#[tokio::test]
async fn transfers_link_in_bulk_and_replies_are_brief_by_default() {
    let Some(w) = world("mcp-hh-links-bulk").await else {
        return;
    };
    let out = w.id("ONLINE X0001234567", false);
    let into = w.id("ONLINE X0001234567", true);
    let later_out = w.id("Transfer to savings", false);
    let later_in = w.id("Transfer from everyday", true);

    // Suggestions show enough of each side to judge the pair, not the row.
    let brief = call(
        &w,
        "suggest_household_transfers",
        json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31",
               "verbose": false}),
    )
    .await
    .unwrap();
    let side = &brief["suggestions"]["suggestions"][0]["fromTransaction"];
    assert_eq!(side["id"], out.as_str());
    assert!(side["description"].is_string());
    assert!(side.get("provenance").is_none());

    // Three pairs: two good ones, and one whose first side the first pair
    // has just linked. It is refused on its own; the others stand.
    let bulk = |pairs: Value| {
        call(
            &w,
            "link_household_transfers",
            json!({"instanceId": w.instance, "confidence": 95, "pairs": pairs}),
        )
    };
    let links = bulk(json!([
        {"txnId": out, "otherTxnId": into},
        {"txnId": later_out, "otherTxnId": later_in, "confidence": 70},
        {"txnId": out, "otherTxnId": later_in},
    ]))
    .await
    .unwrap()["links"]
        .clone();
    assert_eq!(links["linked"], 2);
    assert_eq!(links["unchanged"], 0);
    assert_eq!(links["failed"], 1);
    assert_eq!(links["results"][0]["changed"], true);
    assert_eq!(links["results"][0]["error"], Value::Null);
    assert_eq!(links["results"][2]["changed"], Value::Null);
    assert!(links["results"][2]["error"].is_string());

    // The call is safe to repeat.
    let again = bulk(json!([{"txnId": out, "otherTxnId": into}]))
        .await
        .unwrap()["links"]
        .clone();
    assert_eq!(again["linked"], 0);
    assert_eq!(again["unchanged"], 1);

    // Each pair kept its own confidence, or took the call's.
    let listed = call(
        &w,
        "list_household_transactions",
        json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap();
    let txn = |id: &str| {
        listed["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(txn(&out)["transferTxnId"], into.as_str());
    assert_eq!(prov(&txn(&out), "TRANSFER")["confidence"], 95);
    assert_eq!(prov(&txn(&later_in), "TRANSFER")["confidence"], 70);

    // A pair with no confidence anywhere is refused before anything is linked.
    assert!(
        call(
            &w,
            "link_household_transfers",
            json!({"instanceId": w.instance, "pairs": [{"txnId": out, "otherTxnId": into}]}),
        )
        .await
        .is_err()
    );

    // A write names the transaction it changed and no more, unless asked.
    let proposed = call(
        &w,
        "propose_household_enrichment",
        json!({"instanceId": w.instance, "verbose": false,
               "proposals": [{"txnId": out, "tags": ["moved"], "confidence": 90}]}),
    )
    .await
    .unwrap()["results"][0]
        .clone();
    assert_eq!(proposed["applied"], json!(["TAGS"]));
    assert_eq!(proposed["transaction"], json!({"id": out}));
    let relinked = call(
        &w,
        "link_household_transfer",
        json!({"instanceId": w.instance, "txnId": out, "otherTxnId": into, "confidence": 95,
               "verbose": false}),
    )
    .await
    .unwrap()["link"]
        .clone();
    assert_eq!(relinked["changed"], false);
    assert_eq!(relinked["transactions"][0], json!({"id": out}));
}
