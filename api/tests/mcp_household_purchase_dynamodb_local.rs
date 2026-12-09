//! Integration tests for the receipt-to-purchase tools against **DynamoDB
//! Local**, through the real schema and `mcp::handle_post` with real `mtoa_`
//! tokens. The statement, the receipts and the card endings are synthetic.
//!
//!   - `record_household_purchase`: the purchase, its receipt and the
//!     receipt's lines in one call; a repeat; the candidates stop; a bad
//!     receipt refused before anything is written; a later step failing
//!     with what was already recorded;
//!   - uploading a receipt file before its transaction exists, and the
//!     inline upload being a capped, renamed fallback;
//!   - `list_household_transactions`' filters and receipt counts,
//!     `list_household_receipts`' summary, card endings on accounts, and
//!     the categories query.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_purchase_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use base64::Engine;
use common::mcp::*;
use serde_json::{Value, json};
use toolbox::app::HasStorage;
use toolbox::db;
use toolbox::storage::Handler as _;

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
    account: String,
}

impl World {
    async fn call(&self, name: &str, mut arguments: Value) -> Result<Value, String> {
        arguments["instanceId"] = json!(self.instance);
        call_tool(&self.f, &self.token, name, arguments).await
    }

    async fn import(&self) {
        call_tool(
            &self.f,
            &self.token,
            "import_household_statement",
            json!({"accountId": self.account, "filename": "everyday.csv",
                   "content": format!("{HEADER}\n{EVERYDAY}")}),
        )
        .await
        .unwrap();
    }

    async fn transactions(&self, extra: Value) -> Vec<Value> {
        let mut args = json!({"from": "2026-01-01", "to": "2026-01-31"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.call("list_household_transactions", args)
            .await
            .unwrap()["transactions"]
            .as_array()
            .unwrap()
            .clone()
    }

    async fn provisional_count(&self) -> usize {
        self.call("list_household_provisional_transactions", json!({}))
            .await
            .unwrap()["provisional"]
            .as_array()
            .unwrap()
            .len()
    }
}

async fn world(slug: &str) -> Option<World> {
    let prefix = local_db_prefix().await?;
    let f = fixture(&prefix).await;
    let (instance, _) = make_instance(&f, slug, db::InstanceKind::Household).await;
    let member = make_user(&f, &format!("{slug}-member"), false).await;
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
    Some(World {
        f,
        instance,
        token,
        account,
    })
}

fn items() -> Value {
    json!([
        {"name": "Screws", "amountCents": 2500},
        {"name": "Drill bit", "amountCents": 1000},
        {"kind": "DISCOUNT", "name": "Member price", "amountCents": -200},
    ])
}

fn purchase(extra: Value) -> Value {
    let mut args = json!({"date": "2026-02-03", "amountCents": -3300,
                          "description": "Bunnings Warehouse", "currency": "AUD",
                          "sourceRef": "<order-77@example.test>"});
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    args
}

#[tokio::test]
async fn a_purchase_its_receipt_and_its_lines_are_one_call() {
    let Some(w) = world("purchase-one").await else {
        return;
    };
    // The file goes up first, with no transaction to name — and never
    // through the model.
    let upload = w
        .call(
            "create_household_receipt_upload",
            json!({"filename": "bunnings.jpg", "contentType": "image/jpeg"}),
        )
        .await
        .unwrap()["upload"]
        .clone();
    let key = upload["key"].as_str().unwrap();
    assert!(key.starts_with(&format!("household-receipts/{}/", w.instance)));
    w.f.app
        .storage()
        .put_bytes(key, b"\xff\xd8\xff fake jpeg", "image/jpeg")
        .await
        .unwrap();

    let receipt = json!({"key": key, "contentType": "image/jpeg", "text": "BUNNINGS TOTAL 33.00",
                         "merchantName": "Bunnings", "purchasedOn": "2026-02-03",
                         "totalCents": 3300, "currency": "AUD", "items": items()});
    let r = w
        .call(
            "record_household_purchase",
            purchase(json!({"receipt": receipt, "confidence": 80,
                            "enrichment": {"kind": "SPEND", "tags": ["garden"]}})),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(r["created"], true);
    assert_eq!(r["receiptAlreadyAttached"], false);
    let txn_id = r["transaction"]["id"].as_str().unwrap().to_string();
    assert_eq!(r["receipt"]["txnId"], txn_id);
    assert_eq!(r["receipt"]["hasFile"], true);
    assert_eq!(r["receipt"]["items"].as_array().unwrap().len(), 3);
    assert_eq!(r["receipt"]["items"][2]["kind"], "DISCOUNT");
    // The default is brief: just the id.
    assert!(r["transaction"].get("amountCents").is_none());

    // A repeat is the same transaction, the same receipt, and no second one.
    let again = w
        .call(
            "record_household_purchase",
            purchase(json!({"receipt": receipt})),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(again["created"], false);
    assert_eq!(again["alreadyExists"], true);
    assert_eq!(again["transaction"]["id"], txn_id);
    assert_eq!(again["receiptAlreadyAttached"], true);
    assert_eq!(again["receipt"]["id"], r["receipt"]["id"]);
    assert_eq!(again["receipt"]["items"].as_array().unwrap().len(), 3);
    let listed = w
        .call("list_household_receipts", json!({"txnIds": [txn_id]}))
        .await
        .unwrap()["receipts"]
        .clone();
    assert_eq!(listed.as_array().unwrap().len(), 1);

    // The summary says it has lines without carrying them.
    let summary = w
        .call(
            "list_household_receipts",
            json!({"txnIds": [txn_id], "summary": true}),
        )
        .await
        .unwrap()["receipts"][0]
        .clone();
    assert_eq!(summary["itemCount"], 3);
    assert!(summary.get("items").is_none());
    assert!(summary.get("text").is_none());
    assert_eq!(summary["totalCents"], 3300);
}

#[tokio::test]
async fn a_bad_receipt_is_refused_before_anything_is_written() {
    let Some(w) = world("purchase-bad").await else {
        return;
    };
    for (receipt, needle) in [
        (
            json!({"text": "t", "totalCents": 5000, "items": items()}),
            "add up to 3300",
        ),
        (
            json!({"text": "t", "items": items()}),
            "totalCents is required",
        ),
        (json!({"merchantName": "x"}), "needs a file"),
        (json!({"key": "k"}), "contentType is required"),
    ] {
        let err = w
            .call(
                "record_household_purchase",
                purchase(json!({"receipt": receipt})),
            )
            .await
            .unwrap_err();
        assert!(err.contains(needle), "{needle}: {err}");
    }
    // None of those left a transaction behind.
    assert_eq!(w.provisional_count().await, 0);

    // A step that fails after the purchase exists says what does exist: a
    // key outside this household is refused by the attach.
    let err = w
        .call(
            "record_household_purchase",
            purchase(
                json!({"receipt": {"key": "household-receipts/someone-else/a/x.jpg",
                                        "contentType": "image/jpeg"}}),
            ),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("was recorded, but attaching the receipt failed"),
        "{err}"
    );
    assert!(err.contains("attach_household_receipt"), "{err}");
    assert_eq!(w.provisional_count().await, 1);

    // Repeating with the receipt put right finishes the job on that same
    // transaction.
    let fixed = w
        .call(
            "record_household_purchase",
            purchase(
                json!({"receipt": {"text": "BUNNINGS 33.00", "totalCents": 3300,
                                        "items": items()}}),
            ),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(fixed["alreadyExists"], true);
    assert_eq!(fixed["receiptAlreadyAttached"], false);
    assert_eq!(fixed["receipt"]["items"].as_array().unwrap().len(), 3);
    assert_eq!(w.provisional_count().await, 1);
}

#[tokio::test]
async fn an_imported_look_alike_stops_the_purchase_and_its_receipt() {
    let Some(w) = world("purchase-candidates").await else {
        return;
    };
    w.import().await;
    let r = w
        .call(
            "record_household_purchase",
            json!({"accountId": w.account, "date": "2026-01-11", "amountCents": -3300,
                   "description": "Bunnings", "receipt": {"text": "BUNNINGS 33.00"}}),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(r["created"], false);
    assert!(r["transaction"].is_null());
    assert!(r["receipt"].is_null());
    assert_eq!(r["candidates"].as_array().unwrap().len(), 1);
    // Nothing was attached anywhere.
    let all = w.transactions(json!({})).await;
    assert!(all.iter().all(|t| t["receiptCount"] == 0));
}

#[tokio::test]
async fn the_inline_upload_is_a_capped_fallback_that_points_at_the_right_tool() {
    let Some(w) = world("purchase-inline").await else {
        return;
    };
    w.import().await;
    let txn = w.transactions(json!({})).await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let b64 = |len: usize| base64::engine::general_purpose::STANDARD.encode(vec![b'a'; len]);
    let args = |len: usize| {
        json!({"txnId": txn, "filename": "big.txt", "contentType": "text/plain",
               "contentBase64": b64(len), "text": "x"})
    };

    // Just over 1 MiB is refused, naming the way to do it.
    for tool in [
        "upload_household_receipt_inline",
        "upload_household_receipt",
    ] {
        let err = w.call(tool, args(1024 * 1024 + 3)).await.unwrap_err();
        assert!(err.contains("create_household_receipt_upload"), "{err}");
        assert!(err.contains("attach_household_receipt"), "{err}");
        assert!(err.contains("Nothing was uploaded"), "{err}");
    }
    // 1 MiB itself is accepted (under both names), and the tool says what it is.
    w.call("upload_household_receipt_inline", args(1024 * 1024))
        .await
        .unwrap();
    w.call("upload_household_receipt", args(10)).await.unwrap();
    let tools = rpc(&w.f, &w.token, "tools/list", json!({})).await["result"]["tools"].clone();
    let tools = tools.as_array().unwrap();
    let inline = tools
        .iter()
        .find(|t| t["name"] == "upload_household_receipt_inline")
        .unwrap();
    assert!(
        inline["description"]
            .as_str()
            .unwrap()
            .starts_with("FALLBACK ONLY")
    );
    assert!(
        !tools
            .iter()
            .any(|t| t["name"] == "upload_household_receipt")
    );
    let presigned = tools
        .iter()
        .find(|t| t["name"] == "create_household_receipt_upload")
        .unwrap();
    assert!(
        presigned["description"]
            .as_str()
            .unwrap()
            .starts_with("THE way")
    );
    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "record_household_purchase")
    );
}

#[tokio::test]
async fn transactions_are_found_by_amount_text_merchant_and_receipt() {
    let Some(w) = world("purchase-filter").await else {
        return;
    };
    w.import().await;
    let all = w.transactions(json!({})).await;
    assert_eq!(all.len(), 3);
    let id_of = |needle: &str| {
        all.iter()
            .find(|t| t["description"].as_str().unwrap().contains(needle))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (bunnings, woolies) = (id_of("BUNNINGS"), id_of("WOOLWORTHS"));
    let ids = |txns: Vec<Value>| -> Vec<String> {
        txns.iter()
            .map(|t| t["id"].as_str().unwrap().to_string())
            .collect()
    };

    // By amount: the magnitude, both bounds inclusive.
    assert_eq!(
        ids(w
            .transactions(json!({"minAmountCents": 3300, "maxAmountCents": 3300}))
            .await),
        vec![bunnings.clone()]
    );
    // The salary and the Woolworths purchase.
    assert_eq!(
        ids(w.transactions(json!({"minAmountCents": 5000})).await).len(),
        2
    );
    // By words, in any order and any case.
    assert_eq!(
        ids(w
            .transactions(json!({"descriptionContains": "sydney woolworths"}))
            .await),
        vec![woolies.clone()]
    );
    assert!(
        w.transactions(json!({"descriptionContains": "kmart"}))
            .await
            .is_empty()
    );

    // By receipt, and every transaction says how many it has.
    w.call(
        "attach_household_receipt",
        json!({"txnId": bunnings, "text": "BUNNINGS 33.00"}),
    )
    .await
    .unwrap();
    let with = w.transactions(json!({"hasReceipt": true})).await;
    assert_eq!(ids(with.clone()), vec![bunnings.clone()]);
    assert_eq!(with[0]["receiptCount"], 1);
    let without = w.transactions(json!({"hasReceipt": false})).await;
    assert_eq!(without.len(), 2);
    assert!(without.iter().all(|t| t["receiptCount"] == 0));

    // By merchant.
    let merchant = w
        .call("create_household_merchant", json!({"name": "Woolworths"}))
        .await
        .unwrap()["merchant"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    w.call(
        "confirm_household_enrichment",
        json!({"confirmations": [{"txnId": woolies, "merchantId": merchant}]}),
    )
    .await
    .unwrap();
    assert_eq!(
        ids(w.transactions(json!({"merchantId": merchant})).await),
        vec![woolies]
    );

    // Nonsense is refused rather than ignored.
    for bad in [
        json!({"minAmountCents": 10, "maxAmountCents": 5}),
        json!({"descriptionContains": "a b c d e f g h i"}),
    ] {
        let mut args = json!({"from": "2026-01-01", "to": "2026-01-31"});
        args.as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(w.call("list_household_transactions", args).await.is_err());
    }
}

#[tokio::test]
async fn a_card_ending_finds_its_account() {
    let Some(w) = world("purchase-cards").await else {
        return;
    };
    let apple = w
        .call(
            "create_household_account",
            json!({"name": "Apple Card", "institution": "apple", "accountType": "CREDIT_CARD",
                   "currency": "USD", "cardEndings": ["6600", "•••• 5037"]}),
        )
        .await
        .unwrap()["account"]
        .clone();
    assert_eq!(apple["cardEndings"], json!(["5037", "6600"]));
    let found = |ending: &'static str| {
        let w = &w;
        async move {
            w.call("list_household_accounts", json!({"cardEnding": ending}))
                .await
                .map(|v| v["accounts"].as_array().unwrap().clone())
        }
    };
    let hit = found("5037").await.unwrap();
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0]["id"], apple["id"]);
    assert_eq!(found("6600").await.unwrap().len(), 1);
    assert!(found("1234").await.unwrap().is_empty());
    assert!(found("12").await.is_err());

    // No other account may claim the same card; an update replaces the list
    // and an omitted list is kept.
    let clash = w
        .call(
            "update_household_account",
            json!({"id": w.account, "cardEndings": ["5037"]}),
        )
        .await
        .unwrap_err();
    assert!(clash.contains("already belongs"), "{clash}");
    let renamed = w
        .call(
            "update_household_account",
            json!({"id": apple["id"], "name": "Apple Card (Sam)"}),
        )
        .await
        .unwrap()["account"]
        .clone();
    assert_eq!(renamed["cardEndings"], json!(["5037", "6600"]));
    let trimmed = w
        .call(
            "update_household_account",
            json!({"id": apple["id"], "cardEndings": ["6600"]}),
        )
        .await
        .unwrap()["account"]
        .clone();
    assert_eq!(trimmed["cardEndings"], json!(["6600"]));
    assert!(found("5037").await.unwrap().is_empty());
    let cleared = w
        .call(
            "update_household_account",
            json!({"id": apple["id"], "cardEndings": []}),
        )
        .await
        .unwrap()["account"]
        .clone();
    assert_eq!(cleared["cardEndings"], json!([]));
}

#[tokio::test]
async fn categories_can_be_narrowed_by_a_query() {
    let Some(w) = world("purchase-categories").await else {
        return;
    };
    let call = |args: Value| {
        let w = &w;
        async move {
            w.call("list_household_categories", args).await.unwrap()["categories"]
                .as_array()
                .unwrap()
                .clone()
        }
    };
    let all = call(json!({})).await;
    let garden = call(json!({"query": "GARDEN"})).await;
    assert!(!garden.is_empty() && garden.len() < all.len());
    assert!(garden.iter().all(|c| {
        format!("{} {} {}", c["id"], c["group"], c["label"])
            .to_lowercase()
            .contains("garden")
    }));
    assert!(call(json!({"query": "zzzzqq"})).await.is_empty());
}
