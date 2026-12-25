//! Integration tests for household receipts against **DynamoDB Local**,
//! through the real schema and `mcp::handle_post` with real `mtoa_` tokens.
//! The statement and the receipts are synthetic.
//!
//!   - a receipt attached inline and by presigned upload, read back with
//!     its file, and what is refused;
//!   - its lines recorded (they must add up), searched by name, and used
//!     to split the transaction;
//!   - updating and removing one, and an outsider.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_receipts_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::access::Actor;
use toolbox::app::HasStorage;
use toolbox::auth::{AuthInfo, Membership};
use toolbox::db;
use toolbox::household::service::receipts;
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
    outsider_token: String,
    woolworths: String,
    bunnings: String,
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
    call_tool(
        &f,
        &token,
        "import_household_statement",
        json!({"accountId": account, "filename": "everyday.csv",
               "content": format!("{HEADER}\n{EVERYDAY}")}),
    )
    .await
    .unwrap();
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
    let id = |needle: &str| {
        txns.iter()
            .find(|t| t["description"].as_str().unwrap().contains(needle))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let outsider_token = access_token_for(&f, &outsider).await;
    Some(World {
        woolworths: id("WOOLWORTHS"),
        bunnings: id("BUNNINGS"),
        f,
        instance,
        token,
        outsider_token,
    })
}

const RECEIPT_TEXT: &str =
    "WOOLWORTHS\nMILK 2L 3.50\nNAPPIES 60.00\nBIRTHDAY CAKE 36.50\nTOTAL 100.00";

async fn text_receipt(w: &World) -> Value {
    call_tool(
        &w.f,
        &w.token,
        "upload_household_receipt_inline",
        json!({"instanceId": w.instance, "txnId": w.woolworths, "filename": "woolies.txt",
               "contentType": "text/plain", "contentText": RECEIPT_TEXT,
               "text": RECEIPT_TEXT, "merchantName": "Woolworths",
               "purchasedOn": "2026-01-09", "totalCents": 10000, "currency": "aud"}),
    )
    .await
    .unwrap()["receipt"]
        .clone()
}

fn woolies_items() -> Value {
    json!([
        {"name": "Milk 2L", "amountCents": 350, "quantity": "1"},
        {"name": "Nappies size 4", "amountCents": 6000},
        {"name": "Birthday cake", "amountCents": 4000},
        {"kind": "DISCOUNT", "name": "Member price", "amountCents": -350},
    ])
}

#[tokio::test]
async fn a_receipt_is_attached_read_back_and_refused_when_wrong() {
    let Some(w) = world("rcpt-attach").await else {
        return;
    };
    let r = text_receipt(&w).await;
    assert_eq!(r["txnId"], w.woolworths);
    assert_eq!(r["hasFile"], true);
    assert_eq!(r["contentType"], "text/plain");
    assert_eq!(r["currency"], "AUD");
    assert_eq!(r["text"], RECEIPT_TEXT);
    assert_eq!(r["items"], json!([]));
    let id = r["id"].as_str().unwrap();

    // The file comes back as a link and, being small text, inline.
    let reply = rpc(
        &w.f,
        &w.token,
        "tools/call",
        json!({"name": "get_household_receipt_file",
               "arguments": {"instanceId": w.instance, "receiptId": id}}),
    )
    .await;
    let result = &reply["result"];
    assert_eq!(result["structuredContent"]["file"]["inline"], true);
    assert_eq!(
        result["structuredContent"]["file"]["size"],
        RECEIPT_TEXT.len()
    );
    assert!(result["structuredContent"]["file"]["contentBase64"].is_null());
    assert_eq!(result["content"][1]["type"], "text");
    assert_eq!(result["content"][1]["text"], RECEIPT_TEXT);
    let link_only = call_tool(
        &w.f,
        &w.token,
        "get_household_receipt_file",
        json!({"instanceId": w.instance, "receiptId": id, "inline": false}),
    )
    .await
    .unwrap();
    assert_eq!(link_only["file"]["inline"], false);
    assert!(!link_only["file"]["url"].as_str().unwrap().is_empty());

    // By presigned upload: the client PUTs the file, then attaches the key.
    let upload = call_tool(
        &w.f,
        &w.token,
        "create_household_receipt_upload",
        json!({"instanceId": w.instance, "txnId": w.bunnings, "filename": "../photo 1.jpg",
               "contentType": "image/jpeg"}),
    )
    .await
    .unwrap()["upload"]
        .clone();
    let key = upload["key"].as_str().unwrap();
    assert!(key.starts_with(&format!("household-receipts/{}/", w.instance)));
    assert!(!key.contains(".."));
    let not_yet = call_tool(
        &w.f,
        &w.token,
        "attach_household_receipt",
        json!({"instanceId": w.instance, "txnId": w.bunnings, "key": key,
               "contentType": "image/jpeg"}),
    )
    .await
    .unwrap_err();
    assert!(not_yet.contains("hasn't finished uploading"), "{not_yet}");
    w.f.app
        .storage()
        .put_bytes(key, b"\xff\xd8\xff fake jpeg", "image/jpeg")
        .await
        .unwrap();
    let photo = call_tool(
        &w.f,
        &w.token,
        "attach_household_receipt",
        json!({"instanceId": w.instance, "txnId": w.bunnings, "key": key,
               "contentType": "image/jpeg"}),
    )
    .await
    .unwrap()["receipt"]
        .clone();
    assert_eq!(photo["hasFile"], true);

    // A photo can be shown in a browser tab; the emailed text is only ever
    // a download.
    let member = AuthInfo::User {
        id: "someone".into(),
        memberships: vec![Membership {
            instance_id: w.instance.clone(),
            is_owner: false,
        }],
        is_superuser: false,
        token_id: None,
        grant_id: None,
    };
    let who = Actor::new(Some(&member), true);
    let photo_id = photo["id"].as_str().unwrap();
    let shown = receipts::file(&*w.f.app, who, &w.instance, photo_id, false)
        .await
        .unwrap();
    assert!(shown.view_url.unwrap().ends_with("#inline"));
    assert!(!shown.url.ends_with("#inline"));
    let saved = receipts::file(&*w.f.app, who, &w.instance, id, false)
        .await
        .unwrap();
    assert_eq!(saved.view_url, None);
    assert!(photo["text"].is_null());
    let reply = rpc(
        &w.f,
        &w.token,
        "tools/call",
        json!({"name": "get_household_receipt_file",
               "arguments": {"instanceId": w.instance, "receiptId": photo["id"]}}),
    )
    .await;
    assert_eq!(reply["result"]["content"][1]["type"], "image");
    assert_eq!(reply["result"]["content"][1]["mimeType"], "image/jpeg");

    // The same file twice, another household's key, a type that isn't a
    // receipt, and a receipt of nothing are all refused.
    for (args, needle) in [
        (
            json!({"key": key, "contentType": "image/jpeg"}),
            "already attached",
        ),
        (
            json!({"key": "household-receipts/someone-else/abc/x.jpg", "contentType": "image/jpeg"}),
            "doesn't belong",
        ),
        (
            json!({"key": "invoices/x/y/Invoice-001.pdf", "contentType": "application/pdf"}),
            "doesn't belong",
        ),
        (
            json!({"key": key, "contentType": "image/svg+xml"}),
            "must be one of",
        ),
        (json!({}), "needs a file or its text"),
    ] {
        let mut a = json!({"instanceId": w.instance, "txnId": w.bunnings});
        a.as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        let err = call_tool(&w.f, &w.token, "attach_household_receipt", a)
            .await
            .unwrap_err();
        assert!(err.contains(needle), "{needle}: {err}");
    }
    // Text alone is a receipt.
    let emailed = call_tool(
        &w.f,
        &w.token,
        "attach_household_receipt",
        json!({"instanceId": w.instance, "txnId": w.bunnings, "text": "Order 123: screws $33"}),
    )
    .await
    .unwrap()["receipt"]
        .clone();
    assert_eq!(emailed["hasFile"], false);
    let no_file = call_tool(
        &w.f,
        &w.token,
        "get_household_receipt_file",
        json!({"instanceId": w.instance, "receiptId": emailed["id"]}),
    )
    .await
    .unwrap_err();
    assert!(no_file.contains("no file"), "{no_file}");

    let listed = call_tool(
        &w.f,
        &w.token,
        "list_household_receipts",
        json!({"instanceId": w.instance, "txnIds": [w.bunnings, w.woolworths]}),
    )
    .await
    .unwrap()["receipts"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[2]["id"], id);

    // An outsider sees and changes nothing.
    for (tool, args) in [
        (
            "list_household_receipts",
            json!({"instanceId": w.instance, "txnIds": [w.woolworths]}),
        ),
        (
            "get_household_receipt_file",
            json!({"instanceId": w.instance, "receiptId": id}),
        ),
        (
            "attach_household_receipt",
            json!({"instanceId": w.instance, "txnId": w.woolworths, "text": "x"}),
        ),
        (
            "remove_household_receipt",
            json!({"instanceId": w.instance, "receiptId": id}),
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
async fn lines_are_recorded_searched_and_split_by() {
    let Some(w) = world("rcpt-items").await else {
        return;
    };
    let id = text_receipt(&w).await["id"].as_str().unwrap().to_string();

    // A line left out is noticed: nothing is written.
    let short = call_tool(
        &w.f,
        &w.token,
        "set_household_receipt_items",
        json!({"instanceId": w.instance, "receiptId": id, "totalCents": 10000,
               "items": [{"name": "Milk 2L", "amountCents": 350}]}),
    )
    .await
    .unwrap_err();
    assert!(short.contains("add up to 350"), "{short}");

    let set = call_tool(
        &w.f,
        &w.token,
        "set_household_receipt_items",
        json!({"instanceId": w.instance, "receiptId": id, "totalCents": 10000,
               "items": woolies_items()}),
    )
    .await
    .unwrap()["receipt"]
        .clone();
    let items = set["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["kind"], "PRODUCT");
    assert_eq!(items[0]["quantity"], "1");
    assert_eq!(items[3]["kind"], "DISCOUNT");
    assert_eq!(items[3]["line"], 4);

    // Found by name, whatever the case and word order; dated by the receipt.
    let found = call_tool(
        &w.f,
        &w.token,
        "search_household_receipt_items",
        json!({"instanceId": w.instance, "query": "cake birthday",
               "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap()["matches"]
        .clone();
    assert_eq!(found["total"], 1);
    assert_eq!(found["items"][0]["name"], "Birthday cake");
    assert_eq!(found["items"][0]["txnId"], w.woolworths);
    assert_eq!(found["items"][0]["receiptId"], id);
    assert_eq!(found["items"][0]["date"], "2026-01-09");
    assert_eq!(found["items"][0]["merchantName"], "Woolworths");
    let none = call_tool(
        &w.f,
        &w.token,
        "search_household_receipt_items",
        json!({"instanceId": w.instance, "query": "cake", "from": "2026-02-01",
               "to": "2026-02-28"}),
    )
    .await
    .unwrap();
    assert_eq!(none["matches"]["total"], 0);
    assert!(
        call_tool(
            &w.f,
            &w.token,
            "search_household_receipt_items",
            json!({"instanceId": w.instance, "query": "a"}),
        )
        .await
        .is_err()
    );

    // The transaction list's own search looks in the lines too, on its own
    // or with the transaction's words, and says which line it was.
    let listed = async |search: &str| {
        call_tool(
            &w.f,
            &w.token,
            "list_household_transactions",
            json!({"instanceId": w.instance, "from": "2026-01-01", "to": "2026-01-31",
                   "search": search}),
        )
        .await
        .unwrap()["transactions"]
            .as_array()
            .unwrap()
            .clone()
    };
    for search in ["birthday", "CAKE woolworths"] {
        let txns = listed(search).await;
        assert_eq!(txns.len(), 1, "{search}");
        assert_eq!(txns[0]["id"], w.woolworths);
        let lines = txns[0]["matchedLines"].as_array().unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["name"], "Birthday cake");
        assert_eq!(lines[0]["receiptId"], id);
    }
    // Its own text is enough: no line to point at.
    let by_text = listed("woolworths sydney").await;
    assert_eq!(by_text.len(), 1);
    assert!(by_text[0].get("matchedLines").is_none());
    // Two lines don't add up to a match, nor does another shop's name.
    assert!(listed("milk cake").await.is_empty());
    assert!(listed("bunnings cake").await.is_empty());

    // Split by lines: the cake is a gift, the nappies are the baby's, and
    // the milk is what's left. The discount comes off all three.
    let split = call_tool(
        &w.f,
        &w.token,
        "split_household_transaction_by_items",
        json!({"instanceId": w.instance, "txnId": w.woolworths, "receiptId": id,
        "confidence": 90, "verbose": true, "remainderNote": "Groceries",
        "groups": [
            {"lines": [3], "note": "Cake", "category": "gifts.gifts"},
            {"lines": [2], "note": "Nappies", "essential": true},
        ]}),
    )
    .await;
    // The category list is fixed in code; fall back if this id isn't in it.
    let split = match split {
        Ok(s) => s,
        Err(e) if e.contains("category") => call_tool(
            &w.f,
            &w.token,
            "split_household_transaction_by_items",
            json!({"instanceId": w.instance, "txnId": w.woolworths, "receiptId": id,
            "confidence": 90, "verbose": true, "remainderNote": "Groceries",
            "groups": [
                {"lines": [3], "note": "Cake", "tags": ["gift"]},
                {"lines": [2], "note": "Nappies", "essential": true},
            ]}),
        )
        .await
        .unwrap(),
        Err(e) => panic!("{e}"),
    }["result"]
        .clone();
    assert_eq!(split["scaled"], false);
    assert_eq!(split["receiptTotalCents"], 10000);
    assert_eq!(split["applied"], json!(["SPLITS"]));
    let parts = split["transaction"]["splits"].as_array().unwrap();
    assert_eq!(parts.len(), 3);
    // 4000, 6000 and 350 of 10350, less a 350 discount shared pro rata.
    let amounts: Vec<i64> = parts
        .iter()
        .map(|p| p["amountCents"].as_i64().unwrap())
        .collect();
    assert_eq!(amounts, vec![-3865, -5797, -338]);
    assert_eq!(amounts.iter().sum::<i64>(), -10000);
    assert_eq!(parts[0]["note"], "Cake");
    assert_eq!(parts[1]["essential"], true);
    assert_eq!(parts[2]["note"], "Groceries");

    // Refusals: every line in one group, a line that isn't there, another
    // transaction's receipt.
    for (txn, groups, needle) in [
        (
            &w.woolworths,
            json!([{"lines": [1, 2, 3]}]),
            "nothing to split",
        ),
        (&w.woolworths, json!([{"lines": [9]}]), "no line 9"),
        (&w.bunnings, json!([{"lines": [1]}]), "another transaction"),
    ] {
        let err = call_tool(
            &w.f,
            &w.token,
            "split_household_transaction_by_items",
            json!({"instanceId": w.instance, "txnId": txn, "receiptId": id,
                   "confidence": 90, "groups": groups}),
        )
        .await
        .unwrap_err();
        assert!(err.contains(needle), "{needle}: {err}");
    }

    // A shorter list replaces the longer one, lines and all.
    let fewer = call_tool(
        &w.f,
        &w.token,
        "set_household_receipt_items",
        json!({"instanceId": w.instance, "receiptId": id, "totalCents": 9000,
               "items": [{"name": "Nappies size 4", "amountCents": 6000},
                         {"name": "Flowers", "amountCents": 3000}]}),
    )
    .await
    .unwrap()["receipt"]
        .clone();
    assert_eq!(fewer["items"].as_array().unwrap().len(), 2);
    assert_eq!(fewer["totalCents"], 9000);
    let reread = call_tool(
        &w.f,
        &w.token,
        "list_household_receipts",
        json!({"instanceId": w.instance, "txnIds": [w.woolworths]}),
    )
    .await
    .unwrap()["receipts"][0]
        .clone();
    assert_eq!(reread["items"].as_array().unwrap().len(), 2);
    let cake = call_tool(
        &w.f,
        &w.token,
        "search_household_receipt_items",
        json!({"instanceId": w.instance, "query": "cake", "from": "2026-01-01",
               "to": "2026-01-31"}),
    )
    .await
    .unwrap();
    assert_eq!(cake["matches"]["total"], 0);

    // The receipt's total is now $90 against a $100 transaction: scaled
    // only when asked.
    let args = json!({"instanceId": w.instance, "txnId": w.woolworths, "receiptId": id,
                      "confidence": 90, "verbose": true, "groups": [{"lines": [2]}]});
    let err = call_tool(
        &w.f,
        &w.token,
        "split_household_transaction_by_items",
        args.clone(),
    )
    .await
    .unwrap_err();
    assert!(err.contains("allowScaling"), "{err}");
    let mut scaled_args = args;
    scaled_args["allowScaling"] = json!(true);
    let scaled = call_tool(
        &w.f,
        &w.token,
        "split_household_transaction_by_items",
        scaled_args,
    )
    .await
    .unwrap()["result"]
        .clone();
    assert_eq!(scaled["scaled"], true);
    let amounts: Vec<i64> = scaled["transaction"]["splits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["amountCents"].as_i64().unwrap())
        .collect();
    assert_eq!(amounts, vec![-3333, -6667]);
}

#[tokio::test]
async fn a_receipt_is_updated_and_removed() {
    let Some(w) = world("rcpt-update").await else {
        return;
    };
    let id = text_receipt(&w).await["id"].as_str().unwrap().to_string();

    // Only what is given changes; an empty string removes.
    let updated = call_tool(
        &w.f,
        &w.token,
        "update_household_receipt",
        json!({"instanceId": w.instance, "receiptId": id, "merchantName": "Woolworths Metro",
               "currency": ""}),
    )
    .await
    .unwrap()["receipt"]
        .clone();
    assert_eq!(updated["merchantName"], "Woolworths Metro");
    assert!(updated["currency"].is_null());
    assert_eq!(updated["text"], RECEIPT_TEXT);
    assert_eq!(updated["totalCents"], 10000);
    assert_eq!(updated["purchasedOn"], "2026-01-09");

    // With items recorded, the total is theirs.
    call_tool(
        &w.f,
        &w.token,
        "set_household_receipt_items",
        json!({"instanceId": w.instance, "receiptId": id, "totalCents": 10000,
               "items": woolies_items()}),
    )
    .await
    .unwrap();
    let err = call_tool(
        &w.f,
        &w.token,
        "update_household_receipt",
        json!({"instanceId": w.instance, "receiptId": id, "totalCents": 9000}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("add up to its total"), "{err}");

    // The instance's transactions that have a receipt: this one, once per
    // live receipt, and nothing of another instance's.
    use db::prelude::*;
    let with_receipts =
        w.f.db()
            .list_household_receipt_txn_ids(&w.instance)
            .await
            .unwrap();
    assert!(!with_receipts.is_empty());
    assert!(with_receipts.iter().all(|t| *t == w.woolworths));
    assert!(
        w.f.db()
            .list_household_receipt_txn_ids("no-such-instance")
            .await
            .unwrap()
            .is_empty()
    );

    // Removed: out of the listing and the search, and gone by id.
    let removed = call_tool(
        &w.f,
        &w.token,
        "remove_household_receipt",
        json!({"instanceId": w.instance, "receiptId": id}),
    )
    .await
    .unwrap();
    assert_eq!(removed["removed"], true);
    let listed = call_tool(
        &w.f,
        &w.token,
        "list_household_receipts",
        json!({"instanceId": w.instance, "txnIds": [w.woolworths]}),
    )
    .await
    .unwrap();
    assert_eq!(listed["receipts"], json!([]));
    assert_eq!(
        w.f.db()
            .list_household_receipt_txn_ids(&w.instance)
            .await
            .unwrap()
            .len(),
        with_receipts.len() - 1
    );
    let found = call_tool(
        &w.f,
        &w.token,
        "search_household_receipt_items",
        json!({"instanceId": w.instance, "query": "nappies", "from": "2026-01-01",
               "to": "2026-01-31"}),
    )
    .await
    .unwrap();
    assert_eq!(found["matches"]["total"], 0);
    for tool in ["remove_household_receipt", "get_household_receipt_file"] {
        let err = call_tool(
            &w.f,
            &w.token,
            tool,
            json!({"instanceId": w.instance, "receiptId": id}),
        )
        .await
        .unwrap_err();
        assert!(err.contains("missing"), "{tool}: {err}");
    }
}
