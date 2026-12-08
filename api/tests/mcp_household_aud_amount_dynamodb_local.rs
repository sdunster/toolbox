//! Integration tests for a transaction's exact AUD amount against
//! **DynamoDB Local**, through the real schema and `mcp::handle_post` with
//! real `mtoa_` tokens. The statement is synthetic, in Apple Card's OFX
//! shape: a USD card, with no exchange rates loaded.
//!
//!   - `set_household_aud_amounts` sets it as a proposal, one write per
//!     transaction, a refused one reported without stopping the rest;
//!   - the spending summary counts the exact amount where no rate exists;
//!   - a confirmed amount is left alone, and a person's `clear` removes it;
//!   - a purchase entered in AUD and matched to its USD transaction gives
//!     it the receipt's amount.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_aud_amount_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db;

const ACCOUNT_NUMBER: &str = "0a1b2c3d-4e5f-6071-829";

/// Synthetic, in Apple's shape: newest first, unclosed leaves.
fn statement() -> String {
    format!(
        "OFXHEADER:100\nDATA:OFXSGML\nVERSION:102\nSECURITY:NONE\nENCODING:USASCII\n\
CHARSET:1252\nCOMPRESSION:NONE\nOLDFILEUID:NONE\nNEWFILEUID:NONE\n\n\
<OFX><SIGNONMSGSRSV1><SONRS><STATUS><CODE>0<SEVERITY>INFO</STATUS>\
<DTSERVER>20260307120000[0:GMT]<LANGUAGE>ENG<FI><ORG>Apple Card<FID>18940</FI></SONRS></SIGNONMSGSRSV1>\
<CREDITCARDMSGSRSV1><CCSTMTTRNRS><TRNUID>0<STATUS><CODE>0<SEVERITY>INFO</STATUS><CCSTMTRS><CURDEF>USD\
<CCACCTFROM><ACCTID>{ACCOUNT_NUMBER}</CCACCTFROM><BANKTRANLIST>\
<DTSTART>20260301120000[0:GMT]<DTEND>20260305120000[0:GMT]\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260305120000[0:GMT]<TRNAMT>-12.50<FITID>aaaa-0003<NAME>FISH AND CHIPS MAIN ST EXAMPLETOWN 2000 AUS</STMTTRN>\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260303120000[0:GMT]<TRNAMT>-21.45<FITID>aaaa-0002<NAME>EXAMPLE HARDWARE EXAMPLETOWN 2000 AUS</STMTTRN>\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260301120000[0:GMT]<TRNAMT>-4.00<FITID>aaaa-0001<NAME>EXAMPLE CAFE</STMTTRN>\
</BANKTRANLIST><LEDGERBAL><BALAMT>-37.95<DTASOF>20260305120000[0:GMT]</LEDGERBAL>\
<AVAILBAL><BALAMT>962.05<DTASOF>20260305120000[0:GMT]</AVAILBAL></CCSTMTRS></CCSTMTTRNRS></CREDITCARDMSGSRSV1></OFX>\n"
    )
}

struct World {
    f: Fixture,
    instance: String,
    token: String,
    outsider_token: String,
    account: String,
    txns: Vec<Value>,
}

impl World {
    fn id(&self, needle: &str) -> String {
        self.txns
            .iter()
            .find(|t| t["description"].as_str().unwrap().contains(needle))
            .unwrap_or_else(|| panic!("no transaction like {needle}"))["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        call_tool(&self.f, &self.token, name, args).await
    }

    async fn txn(&self, id: &str) -> Value {
        self.call(
            "get_household_transactions",
            json!({"instanceId": self.instance, "ids": [id]}),
        )
        .await
        .unwrap()["transactions"][0]
            .clone()
    }

    async fn summary(&self) -> Value {
        self.call(
            "get_household_spending_summary",
            json!({"instanceId": self.instance, "from": "2026-03-01", "to": "2026-03-31"}),
        )
        .await
        .unwrap()["summary"]
            .clone()
    }

    async fn set(&self, amounts: Value) -> Value {
        self.call(
            "set_household_aud_amounts",
            json!({"instanceId": self.instance, "confidence": 90, "amounts": amounts}),
        )
        .await
        .unwrap()["amounts"]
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
        json!({"instanceId": instance, "name": "Apple Card", "institution": "apple",
               "accountType": "CREDIT_CARD", "currency": "USD",
               "accountNumber": ACCOUNT_NUMBER}),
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
        json!({"accountId": account, "filename": "card.ofx", "content": statement()}),
    )
    .await
    .unwrap();
    let txns = call_tool(
        &f,
        &token,
        "list_household_transactions",
        json!({"instanceId": instance, "from": "2026-03-01", "to": "2026-03-31"}),
    )
    .await
    .unwrap()["transactions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(txns.len(), 3);
    Some(World {
        outsider_token: access_token_for(&f, &outsider).await,
        f,
        instance,
        token,
        account,
        txns,
    })
}

#[tokio::test]
async fn an_exact_aud_amount_is_proposed_counted_confirmed_and_cleared() {
    let Some(w) = world("aud-amount").await else {
        return;
    };
    let fish = w.id("FISH AND CHIPS");
    let cafe = w.id("EXAMPLE CAFE");
    w.call(
        "propose_household_enrichment",
        json!({"instanceId": w.instance, "proposals": [
            {"txnId": fish, "kind": "SPEND", "category": "food.eating_out", "confidence": 95},
            {"txnId": cafe, "kind": "SPEND", "category": "food.eating_out", "confidence": 95},
        ]}),
    )
    .await
    .unwrap();

    // No rates are loaded: nothing in USD can be counted.
    let s = w.summary().await;
    assert_eq!(s["spendCents"], 0);
    assert_eq!(s["unconverted"][0]["count"], 3);

    // One is set, and the ones refused don't stop it.
    let out = w
        .set(json!([
            {"txnId": fish, "audCents": 1937},
            {"txnId": "no-such-transaction", "audCents": 100},
            {"txnId": cafe, "audCents": -620},
            {"txnId": cafe, "audCents": 0, "confidence": 50},
        ]))
        .await;
    assert_eq!(
        (
            &out["set"],
            &out["unchanged"],
            &out["skipped"],
            &out["failed"]
        ),
        (&json!(1), &json!(0), &json!(0), &json!(3))
    );
    assert_eq!(out["results"][0]["outcome"], "SET");
    assert_eq!(out["results"][0]["error"], Value::Null);
    for i in 1..4 {
        assert_eq!(out["results"][i]["outcome"], Value::Null);
        assert!(out["results"][i]["error"].is_string(), "{out}");
    }
    let t = w.txn(&fish).await;
    assert_eq!(t["audCents"], 1937);
    assert_eq!(t["amountCents"], -1250);
    let prov = t["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["field"] == "AUD_AMOUNT")
        .unwrap();
    assert_eq!(
        (&prov["source"], &prov["confidence"], &prov["confirmed"]),
        (&json!("LLM"), &json!(90), &json!(false))
    );
    assert_eq!(w.txn(&cafe).await["audCents"], Value::Null);

    // The receipt's amount is counted where no rate could be.
    let s = w.summary().await;
    assert_eq!(s["spendCents"], 1937);
    assert_eq!(s["unconverted"][0]["count"], 2);

    // The same again writes nothing; another figure replaces a proposal.
    assert_eq!(
        w.set(json!([{"txnId": fish, "audCents": 1937}])).await["unchanged"],
        1
    );
    assert_eq!(
        w.set(json!([{"txnId": fish, "audCents": 1940}])).await["set"],
        1
    );

    // Confirmed with everything else, it is the person's: left alone.
    w.call(
        "confirm_household_enrichment",
        json!({"instanceId": w.instance, "confirmations": [{"txnId": fish}]}),
    )
    .await
    .unwrap();
    let out = w.set(json!([{"txnId": fish, "audCents": 9999}])).await;
    assert_eq!(out["skipped"], 1);
    assert_eq!(out["results"][0]["outcome"], "SKIPPED");
    assert_eq!(w.txn(&fish).await["audCents"], 1940);

    // Only a person's clear removes it.
    let cleared = w
        .call(
            "confirm_household_enrichment",
            json!({"instanceId": w.instance, "verbose": true, "confirmations": [
                {"txnId": fish, "clear": ["AUD_AMOUNT"]},
            ]}),
        )
        .await
        .unwrap();
    assert_eq!(
        cleared["results"][0]["transaction"]["audCents"],
        Value::Null
    );
    assert_eq!(w.summary().await["spendCents"], 0);

    // An outsider sets nothing.
    let refused = call_tool(
        &w.f,
        &w.outsider_token,
        "set_household_aud_amounts",
        json!({"instanceId": w.instance, "confidence": 90,
               "amounts": [{"txnId": cafe, "audCents": 620}]}),
    )
    .await;
    assert!(
        refused.is_err() || refused.unwrap()["amounts"]["failed"] == 1,
        "an outsider's amount went through"
    );
    assert_eq!(w.txn(&cafe).await["audCents"], Value::Null);

    // The list's shape is checked before anything is written.
    for bad in [
        json!([]),
        json!([{"txnId": cafe}]),
        json!([{"audCents": 620}]),
    ] {
        assert!(
            w.call(
                "set_household_aud_amounts",
                json!({"instanceId": w.instance, "confidence": 90, "amounts": bad}),
            )
            .await
            .is_err()
        );
    }
    assert!(
        w.call(
            "set_household_aud_amounts",
            json!({"instanceId": w.instance, "amounts": [{"txnId": cafe, "audCents": 620}]}),
        )
        .await
        .is_err(),
        "no confidence anywhere"
    );
}

#[tokio::test]
async fn an_aud_receipt_matched_to_a_usd_transaction_gives_it_its_amount() {
    let Some(w) = world("aud-match").await else {
        return;
    };
    let hardware = w.id("EXAMPLE HARDWARE");
    // Bought for A$33.00; the card later shows US$21.45.
    let created = w
        .call(
            "create_household_provisional_transaction",
            json!({"instanceId": w.instance, "accountId": w.account,
                   "date": "2026-03-02", "amountCents": -3300,
                   "currency": "AUD", "description": "Example Hardware",
                   "sourceRef": "<receipt-aud@example.test>",
                   "enrichment": {"kind": "SPEND", "category": "food.groceries"},
                   "confidence": 90, "verbose": true}),
        )
        .await
        .unwrap()["result"]
        .clone();
    assert_eq!(created["created"], true, "{created}");
    let provisional = created["transaction"]["id"].as_str().unwrap().to_string();

    let matched = w
        .call(
            "match_household_provisional_transaction",
            json!({"instanceId": w.instance, "provisionalTxnId": provisional,
                   "txnId": hardware, "confidence": 85,
                   "allowAmountDifference": true, "verbose": true}),
        )
        .await
        .unwrap();
    let result = matched
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    assert!(
        result["taken"]
            .as_array()
            .unwrap()
            .contains(&json!("AUD_AMOUNT")),
        "{result}"
    );
    let t = w.txn(&hardware).await;
    assert_eq!(
        (&t["amountCents"], &t["currency"]),
        (&json!(-2145), &json!("USD"))
    );
    assert_eq!(t["audCents"], 3300);
    // Counted once, at what the receipt says.
    assert_eq!(w.summary().await["spendCents"], 3300);
}
