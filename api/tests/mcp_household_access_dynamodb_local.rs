//! Who may use the MCP household tools that call `household::service`
//! themselves (investments, provisional transactions, receipts and
//! `record_household_purchase`), for **every one of them**, against **DynamoDB
//! Local** through `mcp::handle_post` with real `mtoa_` tokens:
//!
//!   - a read-only connection can use exactly the tools annotated
//!     `readOnlyHint`, and every other refuses it with nothing written and no
//!     file stored;
//!   - someone in another household, a superuser without a membership and a
//!     connection limited to another household are refused by every tool, which
//!     answers for a record they can't see as for one that isn't there;
//!   - a support or finance instance is refused;
//!   - a member who isn't in a linked finance instance learns nothing of the
//!     linked record but its id.
//!
//! A new tool needs an entry in [`arguments`]; the tests fail without.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_access_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use aws_sdk_dynamodb::types::AttributeValue;
use common::access::{self, Family};
use common::mcp::*;
use serde_json::{Value, json};
use toolbox::app::HasStorage as _;
use toolbox::db;
use toolbox::mcp::household;
use toolbox::storage::Handler as _;

const STATEMENT: &str = "\
Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,Merchant Name,Processed On
18 Jan 26,-90.00,111111111,,EFTPOS DEBIT,GARDEN WORLD,9777.00,,,18 Jan 26
12 Jan 26,-33.00,111111111,,EFTPOS DEBIT,HARDWARE HUT,9867.00,,,12 Jan 26
10 Jan 26,-100.00,111111111,,EFTPOS DEBIT,CORNER SHOP,9900.00,,,10 Jan 26
05 Jan 26,10000.00,111111111,,SALARY,ACME PTY LTD,10000.00,,,05 Jan 26
";

/// A household with something for each tool to work on, and its owner, who
/// has another household, a finance and a support instance too.
struct World {
    f: Fixture,
    /// The household.
    instance: String,
    elsewhere: String,
    finance: String,
    support: String,
    owner: String,
    /// Everything else the tools are given, by name.
    ids: HashMap<&'static str, String>,
}

impl World {
    fn id(&self, name: &str) -> &str {
        &self.ids[name]
    }
}

/// Makes a [`World`]'s records, all in its household.
struct Maker<'a> {
    f: &'a Fixture,
    token: String,
    instance: &'a str,
}

impl Maker<'_> {
    async fn call(&self, tool: &str, mut args: Value) -> Value {
        if args.get("instanceId").is_none() {
            args["instanceId"] = json!(self.instance);
        }
        let answer = call_tool(self.f, &self.token, tool, args).await;
        answer.unwrap_or_else(|e| panic!("{tool}: {e}"))
    }

    /// The id of what `tool` made, found at `at` in its answer.
    async fn make(&self, tool: &str, at: &str, args: Value) -> String {
        let answer = self.call(tool, args).await;
        answer.pointer(at).unwrap().as_str().unwrap().to_string()
    }

    async fn provisional(&self, date: &str, cents: i64) -> String {
        let args = json!({
            "date": date, "amountCents": cents, "currency": "AUD", "description": "Shop",
            "createAnyway": true,
        });
        let tool = "create_household_provisional_transaction";
        self.make(tool, "/result/transaction/id", args).await
    }

    async fn holding(&self, symbol: &str, person: &str) -> String {
        let args = json!({ "symbol": symbol, "name": symbol, "ownerPersonIds": [person] });
        let tool = "create_household_holding";
        self.make(tool, "/holding/id", args).await
    }

    async fn receipt(&self, txn: &str) -> String {
        let args = json!({ "txnId": txn, "text": "Thanks for shopping" });
        let tool = "attach_household_receipt";
        self.make(tool, "/receipt/id", args).await
    }
}

async fn world() -> Option<World> {
    use db::InstanceKind::{Finance, Household, Support};
    let f = fixture(&local_db_prefix().await?).await;
    let owner = make_user(&f, "mcp-hh-owner", false).await;
    let mut instances = vec![];
    for kind in [Household, Household, Finance, Support] {
        let (instance, _) = make_instance(&f, "mcp-hh-access", kind).await;
        add_member(&f, &owner, &instance, true).await;
        instances.push(instance);
    }
    let [instance, elsewhere, finance, support] = instances.try_into().unwrap();
    let m = Maker {
        f: &f,
        token: access_token_for(&f, &owner).await,
        instance: &instance,
    };
    let mut ids = HashMap::new();

    let person = json!({ "name": "Sam", "kind": "ADULT" });
    let person = m
        .make("create_household_person", "/person/id", person)
        .await;
    let holding = m.holding("VAS.AX", &person).await;
    ids.insert("empty holding", m.holding("OLD.AX", &person).await);
    for (name, date) in [("event", "2025-08-01"), ("wrong event", "2025-09-01")] {
        let buy = json!({
            "holdingId": holding, "kind": "BUY", "date": date, "units": "10", "unitPrice": "90",
        });
        let tool = "add_household_holding_events";
        m.call(tool, json!({ "events": [buy] })).await;
        let shown = m.call("get_household_holding", json!({ "holdingId": holding }));
        let events = shown.await["holding"]["events"].take();
        let event = events
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["date"] == date);
        ids.insert(name, event.unwrap()["id"].as_str().unwrap().to_string());
    }
    ids.insert("person", person);
    ids.insert("holding", holding);

    let account = json!({
        "name": "Everyday", "institution": "nab", "accountType": "TRANSACTION",
        "accountNumber": "111111111",
    });
    let account = m.make("create_household_account", "/account/id", account);
    let statement = json!({
        "accountId": account.await, "filename": "e.csv", "content": STATEMENT,
    });
    m.call("import_household_statement", statement).await;
    let imported = json!({ "from": "2026-01-01", "to": "2026-01-31" });
    let imported = m.call("list_household_transactions", imported).await;
    for (name, description) in [
        ("garden", "GARDEN WORLD"),
        ("hardware", "HARDWARE HUT"),
        ("shop", "CORNER SHOP"),
    ] {
        let mut txns = imported["transactions"].as_array().unwrap().iter();
        let txn = txns.find(|t| t["description"].as_str().unwrap().contains(description));
        ids.insert(name, txn.unwrap()["id"].as_str().unwrap().to_string());
    }

    ids.insert("open", m.provisional("2026-01-18", -9000).await);
    ids.insert("wrong", m.provisional("2026-02-20", -500).await);
    ids.insert("mistake", m.provisional("2026-02-21", -600).await);
    ids.insert("matched", m.provisional("2026-01-10", -10000).await);
    let pair = json!({
        "provisionalTxnId": ids["matched"], "txnId": ids["shop"], "confidence": 90,
    });
    m.call("match_household_provisional_transaction", pair)
        .await;

    for (name, txn) in [
        ("receipt", "hardware"),
        ("extra receipt", "hardware"),
        ("itemised receipt", "wrong"),
    ] {
        ids.insert(name, m.receipt(&ids[txn]).await);
    }
    let items = json!({
        "receiptId": ids["itemised receipt"], "totalCents": 500,
        "items": [{ "name": "Milk", "amountCents": 300 }, { "name": "Bread", "amountCents": 200 }],
    });
    m.call("set_household_receipt_items", items).await;
    let key = format!("household-receipts/{instance}/{}/photo.jpg", unique("file"));
    let photo = f
        .app
        .storage()
        .put_bytes(&key, b"not a photo", "image/jpeg");
    photo.await.unwrap();
    let photo = json!({ "txnId": ids["garden"], "key": key, "contentType": "image/jpeg" });
    let photo = m.make("attach_household_receipt", "/receipt/id", photo);
    ids.insert("photo", photo.await);

    Some(World {
        instance,
        elsewhere,
        finance,
        support,
        owner,
        ids,
        f,
    })
}

/// Arguments `tool` would accept from the owner. Each that writes has records
/// of its own, so that they can all be called one after another.
fn arguments(w: &World, tool: &str) -> Value {
    let instance = &w.instance;
    let buy = json!({
        "holdingId": w.id("holding"), "kind": "BUY", "date": "2025-10-01", "units": "5",
        "unitPrice": "100",
    });
    let mut args = match tool {
        "get_household_holding" => return json!({ "holdingId": w.id("holding") }),
        "update_household_holding" => {
            return json!({
                "holdingId": w.id("holding"), "symbol": "VAS.AX", "name": "Renamed",
                "ownerPersonIds": [w.id("person")],
            });
        }
        "delete_household_holding" => return json!({ "holdingId": w.id("empty holding") }),
        "remove_household_holding_event" => {
            return json!({ "holdingId": w.id("holding"), "eventId": w.id("wrong event") });
        }
        "update_household_holding_event" => {
            let mut args = buy;
            args["eventId"] = json!(w.id("event"));
            return args;
        }
        "list_household_portfolio" | "list_household_provisional_transactions" => json!({}),
        "create_household_holding" => json!({
            "symbol": "NEW.AX", "name": "New", "ownerPersonIds": [w.id("person")],
        }),
        "add_household_holding_events" => json!({ "events": [buy] }),
        "set_household_prices" => json!({
            "prices": [{ "symbol": "VAS.AX", "date": "2025-12-01", "unitPrice": "101" }],
        }),
        "get_household_investment_tax_year" | "get_household_investment_workbook_url" => {
            json!({ "financialYear": 2025 })
        }
        "create_household_provisional_transaction" => json!({
            "date": "2026-03-01", "amountCents": -1200, "currency": "AUD", "description": "Cafe",
        }),
        "match_household_provisional_transaction" => json!({
            "provisionalTxnId": w.id("open"), "txnId": w.id("garden"), "confidence": 90,
        }),
        "unmatch_household_provisional_transaction" => {
            json!({ "provisionalTxnId": w.id("matched") })
        }
        "update_household_provisional_transaction" => {
            json!({ "txnId": w.id("wrong"), "description": "Corrected" })
        }
        "void_household_provisional_transaction" => json!({ "txnId": w.id("mistake") }),
        "list_household_receipts" => json!({ "txnIds": [w.id("hardware")] }),
        "get_household_receipt_file" => json!({ "receiptId": w.id("photo") }),
        "create_household_receipt_upload" => json!({
            "txnId": w.id("hardware"), "filename": "a.pdf", "contentType": "application/pdf",
        }),
        "attach_household_receipt" => json!({ "txnId": w.id("hardware"), "text": "Thanks" }),
        "upload_household_receipt_inline" | "upload_household_receipt" => json!({
            "txnId": w.id("hardware"), "filename": "a.txt", "contentType": "text/plain",
            "contentText": "Thanks",
        }),
        "update_household_receipt" => {
            json!({ "receiptId": w.id("receipt"), "merchantName": "Hardware Hut" })
        }
        "remove_household_receipt" => json!({ "receiptId": w.id("extra receipt") }),
        "set_household_receipt_items" => json!({
            "receiptId": w.id("receipt"), "totalCents": 3300,
            "items": [{ "name": "Screws", "amountCents": 3300 }],
        }),
        "search_household_receipt_items" => json!({ "query": "milk" }),
        "split_household_transaction_by_items" => json!({
            "txnId": w.id("wrong"), "receiptId": w.id("itemised receipt"), "confidence": 80,
            "groups": [{ "lines": [1], "note": "Milk" }],
        }),
        "record_household_purchase" => json!({
            "date": "2026-03-02", "amountCents": -700, "currency": "AUD", "description": "Deli",
            "receipt": {
                "text": "Cheese 7.00", "totalCents": 700,
                "items": [{ "name": "Cheese", "amountCents": 700 }],
            },
        }),
        _ => panic!("say how to call {tool}"),
    };
    args["instanceId"] = json!(instance);
    args
}

/// Every tool here, the name one used to have included.
fn family<'a>(w: &'a World, arguments: &'a dyn Fn(&str) -> Value) -> Family<'a> {
    let mut tools = access::names(household::tools());
    assert_eq!(tools.len(), 28);
    tools.push(("upload_household_receipt".to_string(), false));
    Family {
        f: &w.f,
        tools,
        arguments,
    }
}

/// The household's rows a tool here could write, by table and id, and the
/// receipt files it has.
#[derive(Debug, PartialEq)]
struct Stored {
    rows: BTreeMap<String, String>,
    files: Vec<String>,
}

async fn stored(instance: &str) -> Stored {
    let client = toolbox::local_dev::dynamodb_client().await;
    let prefix = local_db_prefix().await.unwrap();
    let mut rows = BTreeMap::new();
    for (table, index) in [
        ("txn", "instance_id-posted_key-index"),
        ("receipt", "instance_id-index"),
        ("receipt_item", "instance_id-date_key-index"),
        ("holding", "instance_id-index"),
    ] {
        let found = client
            .query()
            .table_name(format!("{prefix}_household_{table}"))
            .index_name(index)
            .key_condition_expression("instance_id = :i")
            .expression_attribute_values(":i", AttributeValue::S(instance.to_string()))
            .send()
            .await
            .unwrap();
        for row in found.items() {
            let fields: BTreeMap<_, _> = row.iter().collect();
            let id = row["id"].as_s().unwrap();
            rows.insert(format!("{table} {id}"), format!("{fields:?}"));
        }
    }
    let root = std::env::var(toolbox::mockstorage::DIR_VAR)
        .unwrap_or_else(|_| "../local/mail-out/storage".to_string());
    let mut files = vec![];
    for top in ["household-receipts", "exports"] {
        files_under(&Path::new(&root).join(top).join(instance), &mut files);
    }
    files.sort();
    Stored { rows, files }
}

fn files_under(dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, found);
        } else {
            found.push(path.display().to_string());
        }
    }
}

#[tokio::test]
async fn a_read_only_connection_can_use_exactly_the_tools_that_read() {
    let Some(w) = world().await else { return };
    let token = limited_access_token_for(&w.f, &w.owner, None, true).await;
    let arguments = |tool: &str| arguments(&w, tool);
    let family = family(&w, &arguments);
    let before = stored(&w.instance).await;
    assert_eq!(before.files.len(), 1);
    family.writes_are_refused_as_read_only(&token).await;
    assert_eq!(stored(&w.instance).await, before);
    // Reading stores one thing: the workbook the link is to.
    family.reads_work_read_only(&token).await;
    let mut now = stored(&w.instance).await;
    assert_eq!(now.rows, before.rows);
    assert_eq!(now.files.len(), 2);

    // The same calls on a connection that may write do all of that.
    let token = access_token_for(&w.f, &w.owner).await;
    for (tool, _) in family.tools.iter().filter(|(_, reads)| !reads) {
        let result = call_tool(&w.f, &token, tool, arguments(tool)).await;
        assert!(result.is_ok(), "{tool}: {result:?}");
        let after = stored(&w.instance).await;
        // An upload is a link until the client uses it.
        let only_a_link = tool == "create_household_receipt_upload";
        assert_eq!(after.rows == now.rows, only_a_link, "{tool}");
        let uploads = tool.starts_with("upload_household_receipt");
        assert_eq!(
            after.files.len() - now.files.len(),
            usize::from(uploads),
            "{tool}"
        );
        now = after;
    }
}

#[tokio::test]
async fn every_tool_refuses_a_caller_without_a_membership() {
    let Some(w) = world().await else { return };
    let outsider = make_user(&w.f, "mcp-outsider", false).await;
    add_member(&w.f, &outsider, &w.elsewhere, true).await;
    let superuser = make_user(&w.f, "mcp-super", true).await;
    let elsewhere = Some(vec![w.elsewhere.clone()]);
    let callers = [
        ("someone else", access_token_for(&w.f, &outsider).await),
        ("a superuser", access_token_for(&w.f, &superuser).await),
        (
            "a connection limited to another household",
            limited_access_token_for(&w.f, &w.owner, elsewhere, false).await,
        ),
    ];
    let arguments = |tool: &str| arguments(&w, tool);
    let family = family(&w, &arguments);
    let before = stored(&w.instance).await;
    for (who, token) in &callers {
        family.is_refused_like_a_missing_record(who, token).await;
    }
    assert_eq!(stored(&w.instance).await, before);

    // Nor does naming their own household reach the other one's records.
    let token = &callers[0].1;
    for (tool, _) in &family.tools {
        let mut args = arguments(tool);
        let names_a_record = args.as_object().unwrap().keys().any(|key| {
            key != "instanceId" && (key.ends_with("Id") || key.ends_with("Ids") || key == "events")
        });
        if args.get("instanceId").is_none() || !names_a_record {
            continue;
        }
        args["instanceId"] = json!(w.elsewhere);
        let answer = call_tool(&w.f, token, tool, args).await;
        let none = Ok(json!({ "receipts": [] }));
        assert!(answer.is_err() || answer == none, "{tool}: {answer:?}");
    }
    assert_eq!(stored(&w.instance).await, before);
    let nothing = stored(&w.elsewhere).await;
    assert!(nothing.rows.is_empty() && nothing.files.is_empty());
}

#[tokio::test]
async fn an_instance_of_another_kind_is_refused() {
    let Some(w) = world().await else { return };
    let token = access_token_for(&w.f, &w.owner).await;
    let arguments = |tool: &str| arguments(&w, tool);
    let family = family(&w, &arguments);
    for instance in [&w.support, &w.finance] {
        for (tool, _) in &family.tools {
            let mut args = arguments(tool);
            if args.get("instanceId").is_none() {
                continue; // it names a holding, which only a household has
            }
            args["instanceId"] = json!(instance);
            let answer = call_tool(&w.f, &token, tool, args).await;
            assert!(answer.is_err(), "{tool}: {answer:?}");
        }
        let nothing = stored(instance).await;
        assert!(nothing.rows.is_empty() && nothing.files.is_empty());
    }
}

#[tokio::test]
async fn a_linked_finance_record_is_only_an_id_to_someone_outside_its_instance() {
    let Some(w) = world().await else { return };
    let m = Maker {
        f: &w.f,
        token: access_token_for(&w.f, &w.owner).await,
        instance: &w.instance,
    };
    let expense = json!({
        "instanceId": w.finance, "date": "2026-02-20", "category": "MATERIALS",
        "supplier": "Secret Supplier", "amountCents": 500, "gstCents": 0,
    });
    let expense = m.make("create_expense", "/expense/id", expense).await;
    let link = json!({
        "txnId": w.id("wrong"), "kind": "EXPENSE", "recordId": expense, "confidence": 80,
    });
    m.call("link_household_finance_record", link).await;

    let relative = make_user(&w.f, "mcp-relative", false).await;
    add_member(&w.f, &relative, &w.instance, false).await;
    let token = access_token_for(&w.f, &relative).await;
    let mut linked = 0;
    for (tool, _) in access::names(household::tools()) {
        let mut args = arguments(&w, &tool);
        args["verbose"] = json!(true);
        // Only what the tool takes matters: an unknown argument is ignored.
        let shown = call_tool(&w.f, &token, &tool, args).await.unwrap();
        let shown = shown.to_string();
        assert!(!shown.contains("Secret"), "{tool}");
        linked += usize::from(shown.contains(&expense));
    }
    assert!(linked > 0);
}
