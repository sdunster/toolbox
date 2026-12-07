//! Integration tests for the household spending summary against **DynamoDB
//! Local**, through the real schema and `mcp::handle_post` with real `mtoa_`
//! tokens. The statements are synthetic, in NAB's export shape.
//!
//!   - nothing counted until transactions have a kind, and the remainder
//!     reported;
//!   - spending net of a linked refund, a transfer left out, a split
//!     counted as its parts, an event left out of the baseline;
//!   - grouping, filters, refusals and an outsider.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_summary_dynamodb_local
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
03 Feb 26,-40.00,111111111,,EFTPOS DEBIT,WOOLWORTHS 1234 SYDNEY,9110.00,,,03 Feb 26
21 Jan 26,-200.00,111111111,,TRANSFER DEBIT,Transfer to savings,9150.00,,,21 Jan 26
20 Jan 26,30.00,111111111,,MISCELLANEOUS CREDIT,KMART 1234 REFUND,9350.00,,,20 Jan 26
12 Jan 26,-80.00,111111111,,EFTPOS DEBIT,KMART 1234 SYDNEY,9320.00,,,12 Jan 26
10 Jan 26,-100.00,111111111,,EFTPOS DEBIT,WOOLWORTHS 1234 SYDNEY,9400.00,,,10 Jan 26
09 Jan 26,-500.00,111111111,,EFTPOS DEBIT,QANTAS AIRWAYS,9500.00,,,09 Jan 26
05 Jan 26,10000.00,111111111,,SALARY,ACME PTY LTD,10000.00,,,05 Jan 26
";

/// The savings account, newest first.
const SAVINGS: &str = "\
22 Jan 26,200.00,222222222,,TRANSFER CREDIT,Transfer from everyday,200.00,,,22 Jan 26
";

struct World {
    f: Fixture,
    instance: String,
    token: String,
    outsider_token: String,
    /// Event name → id.
    events: std::collections::HashMap<String, String>,
    everyday: String,
    txns: Vec<Value>,
}

impl World {
    fn id(&self, needle: &str, date: &str) -> String {
        self.txns
            .iter()
            .find(|t| {
                t["description"].as_str().unwrap().contains(needle) && t["postedDate"] == date
            })
            .unwrap_or_else(|| panic!("no transaction matching {needle} on {date}"))["id"]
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
    for name in ["Japan 2026"] {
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
    let mut everyday = String::new();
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
        if name == "Everyday" {
            everyday = account;
        }
    }
    let txns = call_tool(
        &f,
        &token,
        "list_household_transactions",
        json!({"instanceId": instance, "from": "2026-01-01", "to": "2026-02-28"}),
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
        everyday,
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

async fn summary(w: &World, extra: Value) -> Result<Value, String> {
    let mut args = json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-02-28"});
    for (k, v) in extra.as_object().unwrap() {
        args[k] = v.clone();
    }
    call(w, "get_household_spending_summary", args)
        .await
        .map(|v| v["summary"].clone())
}

fn groups(s: &Value) -> Vec<(Option<String>, i64)> {
    s["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["key"].as_str().map(str::to_string),
                g["spendCents"].as_i64().unwrap(),
            )
        })
        .collect()
}

fn key(k: &str, cents: i64) -> (Option<String>, i64) {
    (Some(k.to_string()), cents)
}

#[tokio::test]
async fn spending_is_summarised_and_the_remainder_reported() {
    let Some(w) = world("mcp-hh-summary").await else {
        return;
    };
    // Before anything has a kind there is no spending, and all of it is
    // reported as unclassified.
    let empty = summary(&w, json!({})).await.unwrap();
    assert_eq!(empty["spendCents"], 0);
    assert_eq!(empty["groups"], json!([]));
    assert_eq!(empty["unclassified"]["count"], 8);
    assert_eq!(empty["unclassified"]["moneyInCents"], 1_023_000);
    assert_eq!(empty["unclassified"]["moneyOutCents"], 92_000);
    assert_eq!(empty["needsReviewCount"], 8);
    assert_eq!(empty["currency"], "AUD");

    let flights = w.id("QANTAS", "2026-01-09");
    let shop = w.id("WOOLWORTHS", "2026-01-10");
    let shop_feb = w.id("WOOLWORTHS", "2026-02-03");
    let kmart = w.id("KMART 1234 SYDNEY", "2026-01-12");
    let refund = w.id("KMART 1234 REFUND", "2026-01-20");
    let out = w.id("Transfer to savings", "2026-01-21");
    let into = w.id("Transfer from everyday", "2026-01-22");
    let salary = w.id("ACME", "2026-01-05");
    let merchant = call(
        &w,
        "create_household_merchant",
        json!({"instanceId": w.instance, "name": "Kmart"}),
    )
    .await
    .unwrap()["merchant"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    call(
        &w,
        "propose_household_enrichment",
        json!({"instanceId": w.instance, "proposals": [
            {"txnId": flights, "kind": "SPEND", "category": "travel.flights",
             "eventId": w.events["Japan 2026"], "confidence": 95},
            {"txnId": shop, "kind": "SPEND", "category": "food.groceries", "confidence": 95},
            {"txnId": shop_feb, "kind": "SPEND", "category": "food.groceries", "confidence": 95},
            {"txnId": kmart, "kind": "SPEND", "category": "shopping.other",
             "merchantId": merchant, "confidence": 95},
            {"txnId": salary, "kind": "INCOME", "category": "income.salary", "confidence": 95},
        ]}),
    )
    .await
    .unwrap();
    // The refund is linked, not categorised; the transfer is linked; the
    // January shop is split, part of it a gift.
    call(
        &w,
        "link_household_refund",
        json!({"instanceId": w.instance, "refundTxnId": refund, "purchaseTxnId": kmart,
               "confidence": 95}),
    )
    .await
    .unwrap();
    call(
        &w,
        "link_household_transfer",
        json!({"instanceId": w.instance, "txnId": out, "otherTxnId": into, "confidence": 95}),
    )
    .await
    .unwrap();
    call(
        &w,
        "split_household_transaction",
        json!({"instanceId": w.instance, "txnId": shop, "confidence": 95, "parts": [
            {"amountCents": -7000},
            {"amountCents": -3000, "category": "shopping.gifts"},
        ]}),
    )
    .await
    .unwrap();

    let s = summary(&w, json!({})).await.unwrap();
    // 500 flights + 100 shop + 40 shop + 80 Kmart − 30 refund; the transfer
    // and the salary aren't spending.
    assert_eq!(s["spendCents"], 69_000);
    assert_eq!(s["baselineSpendCents"], 19_000);
    assert_eq!(s["uncategorisedSpendCents"], 0);
    assert_eq!(s["unclassified"]["count"], 0);
    assert_eq!(s["needsReviewCount"], 0);
    assert_eq!(
        groups(&s),
        [
            key("travel.flights", 50_000),
            key("food.groceries", 11_000),
            key("shopping.other", 5_000),
            key("shopping.gifts", 3_000),
        ]
    );
    assert_eq!(s["groups"][0]["label"], "Travel: Flights");
    assert_eq!(s["groups"][0]["baselineSpendCents"], 0);
    let kind = |name: &str| {
        s["kinds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["kind"] == name)
            .unwrap_or_else(|| panic!("no {name}"))
            .clone()
    };
    assert_eq!(kind("TRANSFER")["moneyOutCents"], 20_000);
    assert_eq!(kind("TRANSFER")["moneyInCents"], 20_000);
    assert_eq!(kind("INCOME")["moneyInCents"], 1_000_000);
    assert_eq!(kind("REFUND")["moneyInCents"], 3_000);
    assert_eq!(kind("SPEND")["moneyOutCents"], 72_000);

    // The lines behind those figures, as the web's explore page reads
    // them: a split is its parts, the refund has its purchase's category
    // and merchant, and the spending lines add up to the summary.
    let lines = toolbox::graphql::household::spending_lines(
        &*w.f.app,
        &w.instance,
        "2026-01-01",
        "2026-02-28",
        None,
    )
    .await
    .unwrap();
    assert!(lines.unconverted.is_empty());
    assert_eq!(lines.lines.len(), 9);
    let spent: i64 = lines
        .lines
        .iter()
        .filter(|l| l.spending)
        .map(|l| -l.amount_cents)
        .sum();
    assert_eq!(spent, 69_000);
    let refund_line = lines
        .lines
        .iter()
        .find(|l| l.transaction.id.as_str() == refund)
        .unwrap();
    assert_eq!(refund_line.category.as_deref(), Some("shopping.other"));
    assert_eq!(
        refund_line.merchant_id.as_ref().map(|m| m.as_str()),
        Some(merchant.as_str())
    );
    assert_eq!(refund_line.amount_cents, 3_000);
    let gift = lines
        .lines
        .iter()
        .find(|l| l.category.as_deref() == Some("shopping.gifts"))
        .unwrap();
    assert_eq!((gift.part, gift.amount_cents), (Some(1), -3_000));
    assert_eq!(gift.transaction.id.as_str(), shop);
    assert!(
        lines
            .lines
            .iter()
            .filter(|l| l.event_id.is_some())
            .all(|l| l.transaction.id.as_str() == flights)
    );

    // Other groupings of the same spending.
    let by_group = summary(&w, json!({"groupBy": "CATEGORY_GROUP"}))
        .await
        .unwrap();
    assert_eq!(
        groups(&by_group),
        [
            key("travel", 50_000),
            key("food", 11_000),
            key("shopping", 8_000)
        ]
    );
    assert_eq!(by_group["groups"][2]["label"], "Shopping");
    let by_month = summary(&w, json!({"groupBy": "MONTH"})).await.unwrap();
    assert_eq!(
        groups(&by_month),
        [key("2026-01", 65_000), key("2026-02", 4_000)]
    );
    let by_merchant = summary(&w, json!({"groupBy": "MERCHANT"})).await.unwrap();
    assert_eq!(
        groups(&by_merchant),
        [(None, 64_000), key(&merchant, 5_000)]
    );
    assert_eq!(by_merchant["groups"][1]["label"], "Kmart");
    assert_eq!(by_merchant["groups"][0]["label"], "No merchant");
    let by_account = summary(&w, json!({"groupBy": "ACCOUNT"})).await.unwrap();
    assert_eq!(groups(&by_account), [key(&w.everyday, 69_000)]);
    assert_eq!(by_account["groups"][0]["label"], "Everyday");
    let by_event = summary(&w, json!({"groupBy": "EVENT"})).await.unwrap();
    assert_eq!(
        groups(&by_event),
        [key(&w.events["Japan 2026"], 50_000), (None, 19_000)]
    );
    assert_eq!(by_event["groups"][0]["label"], "Japan 2026");
    assert_eq!(by_event["groups"][1]["label"], "No event");

    // Filters narrow the spending; a shorter range leaves February out.
    let food = summary(&w, json!({"category": "food"})).await.unwrap();
    assert_eq!(food["spendCents"], 11_000);
    assert_eq!(
        kind("INCOME")["moneyInCents"],
        food["kinds"][2]["moneyInCents"]
    );
    let kmart_only = summary(&w, json!({"merchantId": merchant})).await.unwrap();
    assert_eq!(kmart_only["spendCents"], 5_000);
    let trip = summary(&w, json!({"eventId": w.events["Japan 2026"]}))
        .await
        .unwrap();
    assert_eq!(
        (
            trip["spendCents"].clone(),
            trip["baselineSpendCents"].clone()
        ),
        (json!(50_000), json!(0))
    );
    let january = call(
        &w,
        "get_household_spending_summary",
        json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap()["summary"]
        .clone();
    assert_eq!(january["spendCents"], 65_000);

    // Refusals, and an outsider.
    for (bad, needle) in [
        (json!({"category": "nope"}), "not a category"),
        (json!({"groupBy": "COLOUR"}), ""),
        (json!({"accountId": "nope"}), ""),
    ] {
        let err = summary(&w, bad).await.unwrap_err();
        assert!(err.contains(needle), "{needle}: {err}");
    }
    assert!(
        call(
            &w,
            "get_household_spending_summary",
            json!({"instanceId": w.instance, "from": "2026-02-01", "to": "2026-01-01"}),
        )
        .await
        .is_err()
    );
    assert!(
        call_tool(
            &w.f,
            &w.outsider_token,
            "get_household_spending_summary",
            json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31"}),
        )
        .await
        .is_err()
    );
}
