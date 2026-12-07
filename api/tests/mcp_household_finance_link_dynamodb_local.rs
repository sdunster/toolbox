//! Integration tests for linking a household transaction to a finance
//! record, against **DynamoDB Local**, through the real schema and
//! `mcp::handle_post` with real `mtoa_` tokens. The statement is synthetic,
//! in NAB's export shape.
//!
//!   - an invoice payment and an expense are linked, shown, and nothing
//!     changes in the finance instance;
//!   - a record in a finance instance the caller isn't in is not found,
//!     like one that doesn't exist;
//!   - a confirmed link is kept, and a person's clear removes it.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_finance_link_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db::{self, Handler as _};

const STATEMENT: &str = "\
Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,Merchant Name,Processed On
06 Jan 26,-55.00,111111111,,EFTPOS DEBIT,FICTIONAL HARDWARE,1045.00,,,06 Jan 26
05 Jan 26,1100.00,111111111,,TRANSFER CREDIT,ACME PTY LTD INV 001,1100.00,,,05 Jan 26
";

struct Finance {
    instance: String,
    invoice: String,
    draft: String,
    expense: String,
}

/// A finance instance with a finalized invoice, a draft one and an
/// expense, made by `token`'s user.
async fn finance(f: &Fixture, slug: &str, user: &str) -> Finance {
    let (instance, _) = make_instance(f, slug, db::InstanceKind::Finance).await;
    add_member(f, user, &instance, true).await;
    f.db()
        .update_instance(
            &instance,
            db::InstanceUpdateShape::SetFinanceSettings {
                business_name: Some("Fictional Trading Co"),
                business_abn: None,
                business_address: None,
                business_phone: None,
                business_email: None,
                payment_details: None,
                gst_registered: true,
                currency: None,
                payment_terms_days: None,
            },
        )
        .await
        .unwrap();
    let token = access_token_for(f, user).await;
    let id = |v: &Value, key: &str| v[key]["id"].as_str().unwrap().to_string();
    let client = id(
        &call_tool(
            f,
            &token,
            "create_client",
            json!({"instanceId": instance, "name": "Acme Pty Ltd"}),
        )
        .await
        .unwrap(),
        "client",
    );
    let project = id(
        &call_tool(
            f,
            &token,
            "create_project",
            json!({"instanceId": instance, "name": "Job", "clientId": client}),
        )
        .await
        .unwrap(),
        "project",
    );
    let mut invoices = Vec::new();
    for _ in 0..2 {
        let item = id(
            &call_tool(
                f,
                &token,
                "create_billable_item",
                json!({"projectId": project, "date": "2026-01-02", "description": "Consulting",
                       "quantity": "1", "unitPriceCents": 100_000}),
            )
            .await
            .unwrap(),
            "item",
        );
        invoices.push(id(
            &call_tool(
                f,
                &token,
                "create_invoice",
                json!({"projectId": project, "itemIds": [item]}),
            )
            .await
            .unwrap(),
            "invoice",
        ));
    }
    call_tool(
        f,
        &token,
        "finalize_invoice",
        json!({"invoiceId": invoices[0], "issueDate": "2026-01-02"}),
    )
    .await
    .unwrap();
    let expense = id(
        &call_tool(
            f,
            &token,
            "create_expense",
            json!({"instanceId": instance, "date": "2026-01-06", "category": "MATERIALS",
                   "supplier": "Fictional Hardware", "amountCents": 5_500, "gstCents": 500}),
        )
        .await
        .unwrap(),
        "expense",
    );
    Finance {
        instance,
        invoice: invoices[0].clone(),
        draft: invoices[1].clone(),
        expense,
    }
}

#[tokio::test]
async fn a_transaction_links_to_an_invoice_payment_or_an_expense() {
    let Some(prefix) = local_db_prefix().await else {
        return;
    };
    let f = fixture(&prefix).await;
    let (household, _) = make_instance(&f, "mcp-hh-fin", db::InstanceKind::Household).await;
    let member = make_user(&f, "mcp-hh-fin-member", false).await;
    let stranger = make_user(&f, "mcp-hh-fin-stranger", true).await;
    add_member(&f, &member, &household, false).await;
    let mine = finance(&f, "mcp-hh-fin-books", &member).await;
    let theirs = finance(&f, "mcp-hh-fin-other", &stranger).await;
    let token = access_token_for(&f, &member).await;
    // Whole transactions back (`verbose`): the assertions below read them.
    let call = async |name: &str, mut args: Value| {
        args["verbose"] = json!(true);
        call_tool(&f, &token, name, args).await
    };

    let account = call(
        "create_household_account",
        json!({"instanceId": household, "name": "Everyday", "institution": "nab",
               "accountType": "TRANSACTION", "accountNumber": "111111111"}),
    )
    .await
    .unwrap()["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    call(
        "import_household_statement",
        json!({"accountId": account, "filename": "jan.csv", "content": STATEMENT}),
    )
    .await
    .unwrap();
    let txns = call(
        "list_household_transactions",
        json!({"instanceId": household, "from": "2026-01-01", "to": "2026-01-31"}),
    )
    .await
    .unwrap()["transactions"]
        .clone();
    let find = |needle: &str| {
        txns.as_array()
            .unwrap()
            .iter()
            .find(|t| t["description"].as_str().unwrap().contains(needle))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (paid, bought) = (find("ACME"), find("HARDWARE"));
    let link = |txn: &str, kind: &str, record: &str| {
        json!({"instanceId": household, "txnId": txn, "kind": kind, "recordId": record,
               "confidence": 90})
    };

    // The payment is linked to the invoice: ids only, unconfirmed.
    let linked = call(
        "link_household_finance_record",
        link(&paid, "INVOICE_PAYMENT", &mine.invoice),
    )
    .await
    .unwrap()["result"]
        .clone();
    assert_eq!(linked["applied"], json!(["FINANCE"]));
    assert_eq!(
        linked["transaction"]["financeLink"],
        json!({"instanceId": mine.instance, "kind": "INVOICE_PAYMENT", "recordId": mine.invoice})
    );
    assert_eq!(linked["transaction"]["kind"], Value::Null);
    let prov = &linked["transaction"]["provenance"][0];
    assert_eq!(
        (&prov["field"], &prov["source"], &prov["confirmed"]),
        (&json!("FINANCE"), &json!("LLM"), &json!(false))
    );
    // Linking again writes nothing; the invoice itself is untouched.
    let again = call(
        "link_household_finance_record",
        link(&paid, "INVOICE_PAYMENT", &mine.invoice),
    )
    .await
    .unwrap()["result"]
        .clone();
    assert_eq!(again["applied"], json!([]));
    let invoice = call("get_invoice", json!({"invoiceId": mine.invoice}))
        .await
        .unwrap();
    assert_eq!(invoice["invoice"]["payments"], json!([]));

    // An expense links to money out.
    let expense = call(
        "link_household_finance_record",
        link(&bought, "EXPENSE", &mine.expense),
    )
    .await
    .unwrap()["result"]
        .clone();
    assert_eq!(expense["transaction"]["financeLink"]["kind"], "EXPENSE");

    // Refused: the wrong direction, a draft invoice, the wrong kind of id.
    for (args, needle) in [
        (link(&bought, "INVOICE_PAYMENT", &mine.invoice), "money in"),
        (link(&paid, "EXPENSE", &mine.expense), "money out"),
        (link(&paid, "INVOICE_PAYMENT", &mine.draft), "finalized"),
        (link(&paid, "INVOICE_PAYMENT", &mine.expense), "missing"),
        (link(&paid, "INVOICE_PAYMENT", "nope"), "missing"),
        // A finance instance the caller isn't in looks the same as nothing.
        (link(&paid, "INVOICE_PAYMENT", &theirs.invoice), "missing"),
        (link(&bought, "EXPENSE", &theirs.expense), "missing"),
    ] {
        let err = call("link_household_finance_record", args)
            .await
            .unwrap_err();
        assert!(err.to_lowercase().contains(needle), "{needle}: {err}");
    }
    // A superuser with no household membership can't link at all.
    let stranger_token = access_token_for(&f, &stranger).await;
    assert!(
        call_tool(
            &f,
            &stranger_token,
            "link_household_finance_record",
            link(&paid, "INVOICE_PAYMENT", &theirs.invoice),
        )
        .await
        .is_err()
    );

    // Confirmed, the link is kept against another proposal...
    call(
        "confirm_household_enrichment",
        json!({"instanceId": household, "confirmations": [{"txnId": bought}]}),
    )
    .await
    .unwrap();
    let other = call(
        "create_expense",
        json!({"instanceId": mine.instance, "date": "2026-01-06", "category": "MATERIALS",
               "supplier": "Another", "amountCents": 5_500}),
    )
    .await
    .unwrap()["expense"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let skipped = call(
        "link_household_finance_record",
        link(&bought, "EXPENSE", &other),
    )
    .await
    .unwrap()["result"]
        .clone();
    assert_eq!(skipped["skipped"], json!(["FINANCE"]));
    assert_eq!(
        skipped["transaction"]["financeLink"]["recordId"],
        json!(mine.expense)
    );
    // ...until a person clears it.
    let cleared = call(
        "confirm_household_enrichment",
        json!({"instanceId": household, "confirmations": [{"txnId": bought, "clear": ["FINANCE"]}]}),
    )
    .await
    .unwrap();
    assert_eq!(
        cleared["results"][0]["transaction"]["financeLink"],
        Value::Null
    );

    let list = rpc(&f, &token, "tools/list", json!({})).await;
    assert!(
        list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "link_household_finance_record")
    );
}
