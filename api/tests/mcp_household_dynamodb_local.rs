//! Integration tests for the MCP household tools against **DynamoDB Local**,
//! through `mcp::handle_post` with real `mtoa_` tokens:
//!
//!   - people and accounts: create, list, merge-update (an empty string
//!     clears), joint holders, an offset linked to its loan, closed accounts
//!     hidden by default;
//!   - validation reaches the caller: unknown holders, a duplicate account
//!     number, an offset that isn't a loan;
//!   - the boundaries: a superuser without a membership sees nothing (and
//!     someone else's account looks exactly like a missing one), and a finance
//!     instance is refused by the resolver's own kind check.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db;

struct World {
    f: Fixture,
    instance: String,
    member_token: String,
    outsider_token: String,
    finance_instance: String,
}

async fn world() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let f = fixture(&prefix).await;
    let (instance, _) = make_instance(&f, "mcp-hh", db::InstanceKind::Household).await;
    let (finance_instance, _) =
        make_instance(&f, "mcp-hh-finance", db::InstanceKind::Finance).await;
    let member = make_user(&f, "mcp-hh-member", false).await;
    let outsider = make_user(&f, "mcp-hh-outsider", true).await;
    add_member(&f, &member, &instance, false).await;
    add_member(&f, &member, &finance_instance, false).await;
    Some(World {
        member_token: access_token_for(&f, &member).await,
        outsider_token: access_token_for(&f, &outsider).await,
        f,
        instance,
        finance_instance,
    })
}

async fn call(w: &World, name: &str, args: Value) -> Result<Value, String> {
    call_tool(&w.f, &w.member_token, name, args).await
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

async fn person(w: &World, name: &str) -> String {
    let p = call(
        w,
        "create_household_person",
        json!({"instanceId": w.instance, "name": name, "kind": "ADULT"}),
    )
    .await
    .unwrap();
    id(&p["person"])
}

#[tokio::test]
async fn people_and_accounts_lifecycle() {
    let Some(w) = world().await else { return };
    let a = person(&w, "Alex").await;
    let b = person(&w, "Blair").await;

    let kid = call(
        &w,
        "create_household_person",
        json!({"instanceId": w.instance, "name": " Casey ", "kind": "CHILD"}),
    )
    .await
    .unwrap()["person"]
        .clone();
    assert_eq!(kid["name"], "Casey");
    let archived = call(
        &w,
        "update_household_person",
        json!({"id": id(&kid), "archived": true}),
    )
    .await
    .unwrap();
    assert_eq!(archived["person"]["name"], "Casey");
    assert_eq!(archived["person"]["kind"], "CHILD");
    let people = call(
        &w,
        "list_household_people",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    let names: Vec<&str> = people["people"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Alex", "Blair"]);

    let loan = call(
        &w,
        "create_household_account",
        json!({"instanceId": w.instance, "name": "Home loan", "institution": "NAB",
               "accountType": "MORTGAGE", "accountNumber": "36-668-6801",
               "holderPersonIds": [a, b]}),
    )
    .await
    .unwrap()["account"]
        .clone();
    assert_eq!(loan["institution"], "nab");
    assert_eq!(loan["currency"], "AUD");
    assert_eq!(loan["accountNumber"], "366686801");
    assert_eq!(loan["holders"].as_array().unwrap().len(), 2);

    let everyday = call(
        &w,
        "create_household_account",
        json!({"instanceId": w.instance, "name": "Everyday", "institution": "nab",
               "accountType": "TRANSACTION", "accountNumber": "366080922",
               "offsetsAccountId": id(&loan), "notes": "debit cards",
               "holderPersonIds": [a, b]}),
    )
    .await
    .unwrap()["account"]
        .clone();
    assert_eq!(everyday["offsetsAccount"]["name"], "Home loan");

    // Merge: only what's passed changes; "" clears; holders kept.
    let updated = call(
        &w,
        "update_household_account",
        json!({"id": id(&everyday), "notes": "", "openedOn": "2021-12-03"}),
    )
    .await
    .unwrap()["account"]
        .clone();
    assert_eq!(updated["notes"], Value::Null);
    assert_eq!(updated["openedOn"], "2021-12-03");
    assert_eq!(updated["accountNumber"], "366080922");
    assert_eq!(updated["offsetsAccount"]["id"], id(&loan));
    assert_eq!(updated["holders"].as_array().unwrap().len(), 2);

    // Closing hides it from the default list.
    call(
        &w,
        "update_household_account",
        json!({"id": id(&everyday), "closedOn": "2026-12-01"}),
    )
    .await
    .unwrap();
    let open = call(
        &w,
        "list_household_accounts",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    assert_eq!(open["accounts"].as_array().unwrap().len(), 1);
    let all = call(
        &w,
        "list_household_accounts",
        json!({"instanceId": w.instance, "includeClosed": true}),
    )
    .await
    .unwrap();
    assert_eq!(all["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(all["accounts"][1]["name"], "Everyday");
}

#[tokio::test]
async fn validation_errors_reach_the_caller() {
    let Some(w) = world().await else { return };
    let base = json!({"instanceId": w.instance, "name": "Savings", "institution": "nab",
                      "accountType": "SAVINGS", "accountNumber": "415236680"});
    let savings = call(&w, "create_household_account", base.clone())
        .await
        .unwrap()["account"]
        .clone();

    let duplicate = call(&w, "create_household_account", base.clone())
        .await
        .unwrap_err();
    assert!(duplicate.contains("already used"), "{duplicate}");

    let mut stranger = base.clone();
    stranger["accountNumber"] = json!("1");
    stranger["holderPersonIds"] = json!(["nobody"]);
    let err = call(&w, "create_household_account", stranger)
        .await
        .unwrap_err();
    assert!(err.contains("not a person"), "{err}");

    let mut not_a_loan = base.clone();
    not_a_loan["accountNumber"] = json!("2");
    not_a_loan["offsetsAccountId"] = json!(id(&savings));
    let err = call(&w, "create_household_account", not_a_loan)
        .await
        .unwrap_err();
    assert!(err.contains("not a mortgage or loan"), "{err}");
}

#[tokio::test]
async fn boundaries() {
    let Some(w) = world().await else { return };
    let acct = call(
        &w,
        "create_household_account",
        json!({"instanceId": w.instance, "name": "Offset", "institution": "nab",
               "accountType": "OFFSET"}),
    )
    .await
    .unwrap()["account"]
        .clone();

    // A superuser with no membership sees nothing, and someone else's account
    // reads exactly like a missing one.
    let o = &w.outsider_token;
    assert!(
        call_tool(
            &w.f,
            o,
            "list_household_accounts",
            json!({"instanceId": w.instance})
        )
        .await
        .is_err()
    );
    let hidden = call_tool(
        &w.f,
        o,
        "update_household_account",
        json!({"id": id(&acct), "name": "hijack"}),
    )
    .await
    .unwrap_err();
    let missing = call_tool(
        &w.f,
        o,
        "update_household_account",
        json!({"id": "no-such-account", "name": "hijack"}),
    )
    .await
    .unwrap_err();
    assert_eq!(hidden, missing);

    // A member of a finance instance can't use household tools on it.
    let err = call(
        &w,
        "create_household_person",
        json!({"instanceId": w.finance_instance, "name": "X", "kind": "ADULT"}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("expected kind"), "{err}");

    // And the tools are listed.
    let list = rpc(&w.f, &w.member_token, "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in [
        "list_household_people",
        "create_household_person",
        "update_household_person",
        "list_household_accounts",
        "create_household_account",
        "update_household_account",
    ] {
        assert!(names.contains(&expected), "{expected} missing");
    }
}

#[tokio::test]
async fn an_argument_of_the_wrong_type_is_refused_and_changes_nothing() {
    let Some(w) = world().await else { return };
    let sam = person(&w, "Sam").await;
    let i = &w.instance;
    let account = json!({"instanceId": i, "name": "Everyday", "institution": "nab",
                         "accountType": "TRANSACTION"});
    let account = call(&w, "create_household_account", account).await.unwrap();
    let account = id(&account["account"]);
    let entry = json!({"instanceId": i, "date": "2026-01-05", "amountCents": -500,
                       "currency": "AUD", "description": "Cafe"});
    let with = |more: Value| {
        let mut args = entry.clone();
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        args
    };
    let enter = "create_household_provisional_transaction";
    let buy = "record_household_purchase";
    for (tool, args, field) in [
        (enter, with(json!({"accountId": 5})), "accountId"),
        (enter, with(json!({"sourceRef": 5})), "sourceRef"),
        (enter, with(json!({"enrichment": "food"})), "enrichment"),
        (buy, with(json!({"accountId": 5})), "accountId"),
        (
            buy,
            with(json!({"receipt": {"text": "5.00", "contentType": 5}})),
            "receipt.contentType",
        ),
        (
            "update_household_person",
            json!({"id": sam, "name": "Sam", "archived": "yes"}),
            "archived",
        ),
        (
            "update_household_account",
            json!({"id": account, "closedOn": 20260101}),
            "closedOn",
        ),
        (
            "record_household_balance",
            json!({"accountId": account, "date": "2026-01-05", "balanceCents": 1, "note": 5}),
            "note",
        ),
        (
            "flag_household_follow_up",
            json!({"instanceId": i, "txnIds": ["x"], "note": 5}),
            "note",
        ),
        (
            "list_household_portfolio",
            json!({"instanceId": i, "personId": 5}),
            "personId",
        ),
        (
            "link_household_transfers",
            json!({"instanceId": i, "confidence": 90,
                   "pairs": [{"txnId": "a", "otherTxnId": "b", "confidence": "10"}]}),
            "confidence",
        ),
    ] {
        let refused = call(&w, tool, args).await.expect_err(tool);
        let expected = format!("\"{field}\" is the wrong type");
        assert!(refused.contains(&expected), "{tool}: {refused}");
    }
    let open = json!({"instanceId": i});
    let open = call(&w, "list_household_provisional_transactions", open)
        .await
        .unwrap();
    let checks = call(
        &w,
        "list_household_balance_checks",
        json!({"instanceId": i}),
    )
    .await
    .unwrap();
    let none = |v: &Value| v.as_object().unwrap().values().all(|l| *l == json!([]));
    assert!(none(&open) && none(&checks), "{open} {checks}");
}

#[tokio::test]
async fn schemas_say_what_the_household_tools_return() {
    let Some(w) = world().await else { return };
    let list = rpc(&w.f, &w.member_token, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let returns = |name: &str| {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        &tool["outputSchema"]["properties"]
    };
    let history = &returns("get_household_enrichment_history")["history"];
    assert_eq!(
        history["items"]["properties"]["action"]["enum"],
        json!([
            "PROPOSE",
            "CONFIRM",
            "FOLLOW_UP",
            "MATCH",
            "UNMATCH",
            "EDIT"
        ])
    );
    let txns = &returns("list_household_transactions")["transactions"];
    assert_eq!(
        txns["items"]["properties"]["accountId"]["type"],
        json!(["string", "null"])
    );
    let text = list.to_string();
    let slip = text.find("  ").or_else(|| text.find("an FINANCE"));
    assert_eq!(
        slip.map(|at| text[at - 40..].chars().take(120).collect::<String>()),
        None
    );
}
