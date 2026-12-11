//! Integration tests for provisional household transactions against
//! **DynamoDB Local**, through the real schema and `mcp::handle_post` with
//! real `mtoa_` tokens. The statement and the receipt are synthetic.
//!
//!   - a purchase entered from its receipt counts as spending, and the
//!     same source twice is one transaction;
//!   - once its bank transaction is imported the two are suggested,
//!     matched (values and receipt move across, counted once), unmatched;
//!   - voiding, what is refused, and an outsider.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_provisional_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db;

const HEADER: &str = "Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,\
Category,Merchant Name,Processed On";

const EVERYDAY: &str = "\
12 Jan 26,-33.00,111111111,,EFTPOS DEBIT,BUNNINGS 5678 SYDNEY,9867.00,,,12 Jan 26
10 Jan 26,-100.00,111111111,,EFTPOS DEBIT,WOOLWORTHS 1234 SYDNEY,9900.00,,,10 Jan 26
05 Jan 26,10000.00,111111111,,SALARY,ACME PTY LTD,10000.00,,,05 Jan 26
";

struct World {
    f: Fixture,
    instance: String,
    token: String,
    outsider_token: String,
    account: String,
}

impl World {
    async fn call(&self, name: &str, mut arguments: Value) -> Result<Value, String> {
        arguments["instanceId"] = json!(self.instance);
        call_tool(&self.f, &self.token, name, arguments).await
    }

    async fn summary(&self) -> Value {
        self.call(
            "get_household_spending_summary",
            json!({"from": "2026-01-01", "to": "2026-01-31"}),
        )
        .await
        .unwrap()["summary"]
            .clone()
    }

    async fn import(&self) -> Value {
        call_tool(
            &self.f,
            &self.token,
            "import_household_statement",
            json!({"accountId": self.account, "filename": "everyday.csv",
                   "content": format!("{HEADER}\n{EVERYDAY}")}),
        )
        .await
        .unwrap()["result"]
            .clone()
    }

    async fn bunnings(&self) -> Value {
        self.call(
            "create_household_provisional_transaction",
            json!({"accountId": self.account, "date": "2026-01-11", "amountCents": -3300,
                   "description": "Bunnings Warehouse", "sourceRef": "<receipt-1@example.test>",
                   "enrichment": {"kind": "SPEND", "category": "food.groceries"},
                   "confidence": 90, "verbose": true}),
        )
        .await
        .unwrap()["result"]
            .clone()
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
    let account = call_tool(
        &f,
        &token,
        "create_household_account",
        json!({"instanceId": instance, "name": "Everyday", "institution": "nab",
               "accountType": "TRANSACTION", "accountNumber": "111111111"}),
    )
    .await
    .unwrap()["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let outsider_token = access_token_for(&f, &outsider).await;
    Some(World {
        f,
        instance,
        token,
        outsider_token,
        account,
    })
}

#[tokio::test]
async fn a_purchase_is_entered_from_its_receipt_and_counted() {
    let Some(w) = world("prov-create").await else {
        return;
    };
    let r = w.bunnings().await;
    assert_eq!(r["created"], true);
    assert_eq!(r["alreadyExists"], false);
    let t = &r["transaction"];
    assert_eq!(t["provisional"], true);
    assert_eq!(t["manual"], true);
    assert_eq!(t["batchId"], Value::Null);
    assert_eq!(t["accountId"], w.account);
    assert_eq!(t["kind"], "SPEND");
    assert_eq!(t["provenance"][0]["source"], "LLM");
    let id = t["id"].as_str().unwrap().to_string();

    // The same source again is the same transaction.
    let again = w.bunnings().await;
    assert_eq!(again["created"], false);
    assert_eq!(again["alreadyExists"], true);
    assert_eq!(again["transaction"]["id"], id);

    // It is spending, and said to be provisional.
    let s = w.summary().await;
    assert_eq!(s["spendCents"], 3300);
    assert_eq!(s["provisionalSpendCents"], 3300);
    assert_eq!(s["provisionalCount"], 1);

    // Listed with the account's transactions, though no bank said it.
    let listed = w
        .call(
            "list_household_transactions",
            json!({"accountId": w.account, "from": "2026-01-01", "to": "2026-01-31"}),
        )
        .await
        .unwrap();
    assert_eq!(listed["transactions"].as_array().unwrap().len(), 1);
    let review = w
        .call("list_household_needs_review", json!({}))
        .await
        .unwrap();
    assert_eq!(review["review"]["provisional"], 1);
    assert_eq!(review["review"]["staleProvisional"], 0);

    // It takes enrichment and a receipt like any other.
    w.call(
        "propose_household_enrichment",
        json!({"proposals": [{"txnId": id, "confidence": 85, "tags": ["garden"]}]}),
    )
    .await
    .unwrap();
    w.call(
        "upload_household_receipt_inline",
        json!({"txnId": id, "filename": "r.txt", "contentType": "text/plain",
               "contentText": "BUNNINGS\nTOTAL 33.00", "text": "BUNNINGS\nTOTAL 33.00"}),
    )
    .await
    .unwrap();

    // Refused: a zero amount, a future date, another household's account.
    for bad in [
        json!({"accountId": w.account, "date": "2026-01-11", "amountCents": 0,
               "description": "x"}),
        json!({"accountId": w.account, "date": "2999-01-01", "amountCents": -1,
               "description": "x"}),
        json!({"accountId": "nope", "date": "2026-01-11", "amountCents": -1,
               "description": "x"}),
        json!({"accountId": w.account, "date": "2026-01-11", "amountCents": -1,
               "description": "x", "enrichment": {"kind": "SPEND"}}),
    ] {
        assert!(
            w.call("create_household_provisional_transaction", bad.clone())
                .await
                .is_err(),
            "{bad}"
        );
    }
    assert!(
        call_tool(
            &w.f,
            &w.outsider_token,
            "list_household_provisional_transactions",
            json!({"instanceId": w.instance}),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn a_purchase_may_be_entered_without_its_account() {
    let Some(w) = world("prov-no-account").await else {
        return;
    };
    let enter = |currency: Option<&str>| {
        let mut args = json!({"date": "2026-01-11", "amountCents": -3300,
               "description": "Bunnings Warehouse", "verbose": true,
               "enrichment": {"kind": "SPEND"}, "confidence": 90});
        if let Some(c) = currency {
            args["currency"] = json!(c);
        }
        w.call("create_household_provisional_transaction", args)
    };
    // Without an account there is no currency to default to.
    let refused = enter(None).await.unwrap_err();
    assert!(refused.contains("currency"), "{refused}");
    let r = enter(Some("AUD")).await.unwrap()["result"].clone();
    assert_eq!(r["created"], true);
    let p = r["transaction"]["id"].as_str().unwrap().to_string();
    assert_eq!(r["transaction"]["accountId"], Value::Null);
    assert_eq!(r["transaction"]["provisional"], true);

    // Counted, but in no account's listing.
    assert_eq!(w.summary().await["provisionalSpendCents"], 3300);
    let listed = w
        .call(
            "list_household_transactions",
            json!({"accountId": w.account, "from": "2026-01-01", "to": "2026-01-31"}),
        )
        .await
        .unwrap();
    assert!(listed["transactions"].as_array().unwrap().is_empty());

    // Importing any account suggests it; matching gives it that account.
    let imported = w.import().await;
    let suggestions = imported["provisionalSuggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1);
    assert_eq!(suggestions[0]["provisional"]["id"], p);
    let bank = suggestions[0]["transaction"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let waiting = w
        .call("list_household_provisional_transactions", json!({}))
        .await
        .unwrap();
    assert_eq!(waiting["provisional"][0]["candidates"][0]["id"], bank);
    let m = w
        .call(
            "match_household_provisional_transaction",
            json!({"provisionalTxnId": p, "txnId": bank, "confidence": 95, "verbose": true}),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(m["changed"], true);
    assert_eq!(m["transaction"]["accountId"], w.account);
    assert_eq!(w.summary().await["provisionalCount"], 0);
}

#[tokio::test]
async fn it_is_matched_to_its_bank_transaction_and_counted_once() {
    let Some(w) = world("prov-match").await else {
        return;
    };
    let p = w.bunnings().await["transaction"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    w.call(
        "upload_household_receipt_inline",
        json!({"txnId": p, "filename": "r.txt", "contentType": "text/plain",
               "contentText": "BUNNINGS\nTOTAL 33.00", "text": "BUNNINGS\nTOTAL 33.00"}),
    )
    .await
    .unwrap();

    // The import suggests the pair and matches nothing.
    let imported = w.import().await;
    let suggestions = imported["provisionalSuggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1);
    assert_eq!(suggestions[0]["provisional"]["id"], p);
    assert_eq!(suggestions[0]["daysApart"], 1);
    let bank = suggestions[0]["transaction"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let listed = w
        .call("list_household_provisional_transactions", json!({}))
        .await
        .unwrap();
    let item = &listed["provisional"][0];
    assert_eq!(item["transaction"]["id"], p);
    assert_eq!(item["candidates"][0]["id"], bank);
    let woolworths = w
        .call(
            "list_household_transactions",
            json!({"from": "2026-01-10", "to": "2026-01-10"}),
        )
        .await
        .unwrap()["transactions"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // A purchase that is already imported isn't entered again.
    let dup = w
        .call(
            "create_household_provisional_transaction",
            json!({"accountId": w.account, "date": "2026-01-09", "amountCents": -10000,
                   "description": "Woolworths"}),
        )
        .await
        .unwrap();
    assert_eq!(dup["result"]["created"], false);
    assert_eq!(dup["result"]["transaction"], Value::Null);
    assert_eq!(dup["result"]["candidates"][0]["id"], woolworths);

    // A different amount only when asked; never the wrong way round.
    let wrong = w
        .call(
            "match_household_provisional_transaction",
            json!({"provisionalTxnId": p, "txnId": woolworths, "confidence": 90}),
        )
        .await
        .unwrap_err();
    assert!(wrong.contains("allowAmountDifference"), "{wrong}");
    assert!(
        w.call(
            "match_household_provisional_transaction",
            json!({"provisionalTxnId": bank, "txnId": p, "confidence": 90}),
        )
        .await
        .is_err()
    );

    let m = w
        .call(
            "match_household_provisional_transaction",
            json!({"provisionalTxnId": p, "txnId": bank, "confidence": 95, "verbose": true}),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(m["changed"], true);
    assert_eq!(m["taken"], json!(["KIND", "CATEGORY"]));
    assert_eq!(m["receiptsMoved"], 1);
    assert_eq!(m["transaction"]["id"], bank);
    assert_eq!(m["transaction"]["kind"], "SPEND");
    assert_eq!(m["transaction"]["postedDate"], "2026-01-12");
    assert_eq!(m["transaction"]["provisionalMatch"]["provisionalTxnId"], p);
    assert_eq!(m["provisional"]["provisional"], false);
    assert_eq!(m["provisional"]["matchedTxnId"], bank);
    // Again: nothing to do.
    let again = w
        .call(
            "match_household_provisional_transaction",
            json!({"provisionalTxnId": p, "txnId": bank, "confidence": 95}),
        )
        .await
        .unwrap();
    assert_eq!(again["result"]["changed"], false);

    // Counted once, on the bank's date, with the receipt.
    let s = w.summary().await;
    assert_eq!(s["spendCents"], 3300);
    assert_eq!(s["provisionalSpendCents"], 0);
    assert_eq!(s["provisionalCount"], 0);
    let receipts = w
        .call("list_household_receipts", json!({"txnIds": [bank, p]}))
        .await
        .unwrap();
    let receipts = receipts["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["txnId"], bank);
    let history = call_tool(
        &w.f,
        &w.token,
        "get_household_enrichment_history",
        json!({"txnId": bank}),
    )
    .await
    .unwrap();
    assert_eq!(history["history"][0]["action"], "MATCH");
    assert!(
        w.call("list_household_provisional_transactions", json!({}))
            .await
            .unwrap()["provisional"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // A matched one can't be voided or enriched.
    assert!(
        w.call(
            "void_household_provisional_transaction",
            json!({"txnId": p})
        )
        .await
        .is_err()
    );

    // Undone: the bank's row is as it was, the provisional one open again.
    let u = w
        .call(
            "unmatch_household_provisional_transaction",
            json!({"provisionalTxnId": p, "verbose": true}),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(u["changed"], true);
    assert_eq!(u["transaction"]["kind"], Value::Null);
    assert_eq!(u["transaction"]["provisionalMatch"], Value::Null);
    assert_eq!(u["provisional"]["provisional"], true);
    assert_eq!(u["receiptsMoved"], 1);
    let receipts = w
        .call("list_household_receipts", json!({"txnIds": [bank, p]}))
        .await
        .unwrap();
    assert_eq!(receipts["receipts"][0]["txnId"], p);
    assert_eq!(w.summary().await["provisionalSpendCents"], 3300);

    // Given up on: out of the totals, kept, and not matchable.
    let v = w
        .call(
            "void_household_provisional_transaction",
            json!({"txnId": p, "reason": "entered twice", "verbose": true}),
        )
        .await
        .unwrap();
    assert_eq!(v["transaction"]["provisional"], false);
    assert_eq!(v["transaction"]["voidReason"], "entered twice");
    assert_eq!(w.summary().await["spendCents"], 0);
    assert!(
        w.call(
            "match_household_provisional_transaction",
            json!({"provisionalTxnId": p, "txnId": bank, "confidence": 90}),
        )
        .await
        .is_err()
    );
    assert!(
        w.call(
            "void_household_provisional_transaction",
            json!({"txnId": bank})
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn a_wrong_figure_is_corrected_in_place_not_voided() {
    let Some(w) = world("prov-update").await else {
        return;
    };
    // The mistake this exists for: an AUD receipt entered on a USD card
    // without a currency, which defaults to the card's.
    let usd = w
        .call(
            "create_household_account",
            json!({"name": "Apple Card", "institution": "apple",
                   "accountType": "CREDIT_CARD", "currency": "USD"}),
        )
        .await
        .unwrap()["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = w
        .call(
            "create_household_provisional_transaction",
            json!({"accountId": usd, "date": "2026-01-30", "amountCents": -20510,
                   "description": "Kmart", "sourceRef": "<kmart-1@example.test>",
                   "enrichment": {"kind": "SPEND", "category": "food.groceries"},
                   "confidence": 90, "verbose": true}),
        )
        .await
        .unwrap()["result"]
        .clone();
    let id = r["transaction"]["id"].as_str().unwrap().to_string();
    assert_eq!(r["transaction"]["currency"], "USD");
    w.call(
        "upload_household_receipt_inline",
        json!({"txnId": id, "filename": "r.txt", "contentType": "text/plain",
               "contentText": "KMART\nTOTAL 205.10", "text": "KMART\nTOTAL 205.10"}),
    )
    .await
    .unwrap();
    // No USD rate is loaded, so it can't be priced yet.
    assert_eq!(w.summary().await["spendCents"], 0);

    // Fixed in place: still open, same id, same meaning, now counted.
    let fixed = w
        .call(
            "update_household_provisional_transaction",
            json!({"txnId": id, "currency": "aud", "verbose": true}),
        )
        .await
        .unwrap()["transaction"]
        .clone();
    assert_eq!(fixed["id"], id);
    assert_eq!(fixed["currency"], "AUD");
    assert_eq!(fixed["amountCents"], -20510);
    assert_eq!(fixed["provisional"], true);
    assert_eq!(fixed["kind"], "SPEND");
    assert_eq!(fixed["category"], "food.groceries");
    let s = w.summary().await;
    assert_eq!(s["spendCents"], 20510);
    assert_eq!(s["provisionalCount"], 1);
    let receipts = w
        .call("list_household_receipts", json!({"txnIds": [id]}))
        .await
        .unwrap();
    assert_eq!(receipts["receipts"].as_array().unwrap().len(), 1);

    // The edit is in its history, and the receipt's source still finds it.
    let history = w
        .call("get_household_enrichment_history", json!({"txnId": id}))
        .await
        .unwrap();
    let actions: Vec<&str> = history["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"EDIT"), "{actions:?}");
    let again = w
        .call(
            "create_household_provisional_transaction",
            json!({"accountId": usd, "date": "2026-01-30", "amountCents": -20510,
                   "description": "Kmart", "sourceRef": "<kmart-1@example.test>"}),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(again["alreadyExists"], true);
    assert_eq!(again["transaction"]["id"], id);

    // Several fields at once; the date moves where it is listed.
    let moved = w
        .call(
            "update_household_provisional_transaction",
            json!({"txnId": id, "date": "2026-01-29", "amountCents": -20000,
                   "description": "Kmart Bondi", "accountId": w.account, "verbose": true}),
        )
        .await
        .unwrap()["transaction"]
        .clone();
    assert_eq!(moved["postedDate"], "2026-01-29");
    assert_eq!(moved["amountCents"], -20000);
    assert_eq!(moved["description"], "Kmart Bondi");
    assert_eq!(moved["accountId"], w.account);
    assert_eq!(moved["currency"], "AUD");
    let listed = w
        .call("list_household_provisional_transactions", json!({}))
        .await
        .unwrap();
    let rows = listed["provisional"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["transaction"]["postedDate"], "2026-01-29");
    assert_eq!(w.summary().await["spendCents"], 20000);

    // Repeating it changes nothing.
    w.call(
        "update_household_provisional_transaction",
        json!({"txnId": id, "amountCents": -20000}),
    )
    .await
    .unwrap();

    // Refused: nothing to change, a bad value, another household's account,
    // an outsider, an imported transaction, a voided one.
    for bad in [
        json!({"txnId": id}),
        json!({"txnId": id, "amountCents": 0}),
        json!({"txnId": id, "currency": "dollars"}),
        json!({"txnId": id, "date": "2999-01-01"}),
        json!({"txnId": id, "accountId": "nope"}),
        json!({"txnId": "nope", "amountCents": -1}),
    ] {
        assert!(
            w.call("update_household_provisional_transaction", bad.clone())
                .await
                .is_err(),
            "{bad}"
        );
    }
    assert!(
        call_tool(
            &w.f,
            &w.outsider_token,
            "update_household_provisional_transaction",
            json!({"instanceId": w.instance, "txnId": id, "amountCents": -1}),
        )
        .await
        .is_err()
    );
    w.import().await;
    let bank = w
        .call(
            "list_household_transactions",
            json!({"accountId": w.account, "from": "2026-01-12", "to": "2026-01-12"}),
        )
        .await
        .unwrap()["transactions"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        w.call(
            "update_household_provisional_transaction",
            json!({"txnId": bank, "amountCents": -1}),
        )
        .await
        .is_err()
    );
    w.call(
        "void_household_provisional_transaction",
        json!({"txnId": id}),
    )
    .await
    .unwrap();
    assert!(
        w.call(
            "update_household_provisional_transaction",
            json!({"txnId": id, "currency": "AUD"}),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn what_needs_attention_is_counted_and_listed() {
    let Some(w) = world("prov-issues").await else {
        return;
    };
    let range = json!({"from": "2026-01-01", "to": "2026-01-31"});
    let counts = |v: &Value| -> std::collections::HashMap<String, i64> {
        v["counts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["issue"].as_str().unwrap().to_string(),
                    c["count"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    w.import().await;
    let c = counts(
        &w.call("get_household_issue_counts", range.clone())
            .await
            .unwrap(),
    );
    assert_eq!(c.len(), 10, "every issue is listed");
    assert_eq!(c["NO_KIND"], 3);
    assert_eq!(c["MISSING_RECEIPT"], 0);

    // $100 of electronics with no receipt, and a year's insurance unspread
    // entered by hand.
    let listed = w
        .call("list_household_transactions", range.clone())
        .await
        .unwrap();
    let woolworths = listed["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["description"].as_str().unwrap().contains("WOOLWORTHS"))
        .unwrap()["id"]
        .clone();
    w.call(
        "propose_household_enrichment",
        json!({"proposals": [{"txnId": woolworths, "confidence": 90, "kind": "SPEND",
                              "category": "shopping.electronics"}]}),
    )
    .await
    .unwrap();
    w.call(
        "create_household_provisional_transaction",
        json!({"accountId": w.account, "date": "2026-01-20", "amountCents": -25000,
               "description": "Home insurance", "sourceRef": "<ins@example.test>",
               "enrichment": {"kind": "SPEND", "category": "insurance.home"},
               "confidence": 90}),
    )
    .await
    .unwrap();
    let c = counts(
        &w.call("get_household_issue_counts", range.clone())
            .await
            .unwrap(),
    );
    assert_eq!(c["NO_KIND"], 2);
    assert_eq!(c["MISSING_RECEIPT"], 1);
    assert_eq!(c["NOT_SPREAD"], 1);
    assert_eq!(c["PROVISIONAL"], 1);

    let mut args = range.clone();
    args["issue"] = json!("MISSING_RECEIPT");
    let missing = w.call("list_household_transactions", args).await.unwrap();
    let missing = missing["transactions"].as_array().unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0]["id"], woolworths);

    // A tag dismisses it.
    w.call(
        "propose_household_enrichment",
        json!({"proposals": [{"txnId": woolworths, "confidence": 90,
                              "tags": ["no-receipt"]}]}),
    )
    .await
    .unwrap();
    let c = counts(&w.call("get_household_issue_counts", range).await.unwrap());
    assert_eq!(c["MISSING_RECEIPT"], 0);
}
