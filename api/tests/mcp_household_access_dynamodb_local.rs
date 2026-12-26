//! Who may use the MCP household tools, for **every one of them**, against
//! **DynamoDB Local** through `mcp::handle_post` with real `mtoa_` tokens:
//!
//!   - a read-only connection can use exactly the tools annotated
//!     `readOnlyHint`, and every other refuses it with nothing written and no
//!     file stored;
//!   - someone in another household, a superuser without a membership and a
//!     connection limited to another household are refused by every tool, which
//!     answers for a record they can't see as for one that isn't there;
//!   - a support or finance instance is refused;
//!   - a member who isn't in a linked finance instance learns nothing of the
//!     linked record but its id;
//!   - only an owner can import exchange rates.
//!
//! And that this, `mcp_tickets_access` and `mcp_finance_access` have every MCP
//! tool there is between them. A new tool needs an entry in [`arguments`]; the tests fail without.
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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use aws_sdk_dynamodb::types::AttributeValue;
use common::access::{self, Family};
use common::mcp::*;
use serde_json::{Value, json};
use toolbox::app::HasStorage as _;
use toolbox::db;
use toolbox::mcp;
use toolbox::storage::Handler as _;

const STATEMENT: &str = "\
Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,Merchant Name,Processed On
08 Feb 26,-25.00,111111111,,EFTPOS DEBIT,PAINT PLACE,9572.00,,,08 Feb 26
07 Feb 26,-70.00,111111111,,TRANSFER DEBIT,LINKED OUT,9597.00,,,07 Feb 26
06 Feb 26,20.00,111111111,,MISCELLANEOUS CREDIT,SHOE REFUND,9667.00,,,06 Feb 26
05 Feb 26,-20.00,111111111,,EFTPOS DEBIT,SHOE SHOP,9647.00,,,05 Feb 26
04 Feb 26,-60.00,111111111,,TRANSFER DEBIT,SECOND OUT,9667.00,,,04 Feb 26
03 Feb 26,-50.00,111111111,,TRANSFER DEBIT,FIRST OUT,9727.00,,,03 Feb 26
18 Jan 26,-90.00,111111111,,EFTPOS DEBIT,GARDEN WORLD,9777.00,,,18 Jan 26
12 Jan 26,-33.00,111111111,,EFTPOS DEBIT,HARDWARE HUT,9867.00,,,12 Jan 26
10 Jan 26,-100.00,111111111,,EFTPOS DEBIT,CORNER SHOP,9900.00,,,10 Jan 26
05 Jan 26,10000.00,111111111,,SALARY,ACME PTY LTD,10000.00,,,05 Jan 26
";

/// The other side of its transfers.
const SAVINGS: &str = "\
Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,Merchant Name,Processed On
07 Feb 26,70.00,222222222,,TRANSFER CREDIT,LINKED IN,180.00,,,07 Feb 26
04 Feb 26,60.00,222222222,,TRANSFER CREDIT,SECOND IN,110.00,,,04 Feb 26
03 Feb 26,50.00,222222222,,TRANSFER CREDIT,FIRST IN,50.00,,,03 Feb 26
";

/// A day of [`STATEMENT`] with its transaction worded otherwise, which is a
/// conflict.
const REWORDED: &str = "\
Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,Merchant Name,Processed On
12 Jan 26,-33.00,111111111,,EFTPOS DEBIT,HH PTY LTD,9867.00,,,12 Jan 26
";

const LATER: &str = "\
Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,Merchant Name,Processed On
09 Feb 26,-10.00,111111111,,EFTPOS DEBIT,CAFE,9562.00,,,09 Feb 26
";

const RATES: &str = "\
F11.1  EXCHANGE RATES
Title,A$1=USD
Series ID,FXRUSD
02-Jan-2026,0.6700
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

    async fn provisional(&self, date: &str, cents: i64, currency: &str) -> String {
        let args = json!({
            "date": date, "amountCents": cents, "currency": currency, "description": "Shop",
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

    for (name, number, statements) in [
        ("account", "111111111", vec![STATEMENT, REWORDED]),
        ("savings", "222222222", vec![SAVINGS]),
    ] {
        let account = json!({
            "name": name, "institution": "nab", "accountType": "TRANSACTION",
            "accountNumber": number,
        });
        let account = m
            .make("create_household_account", "/account/id", account)
            .await;
        for content in statements {
            let file = json!({ "accountId": account, "filename": "e.csv", "content": content });
            m.call("import_household_statement", file).await;
        }
        ids.insert(name, account);
    }
    let conflicts = m.call("list_household_conflicts", json!({})).await;
    let mut conflicts = conflicts["conflicts"].as_array().unwrap().iter();
    let conflict = conflicts.find(|c| c["kind"] == "CHANGED").unwrap();
    ids.insert("conflict", conflict["id"].as_str().unwrap().to_string());

    let imported = json!({ "from": "2026-01-01", "to": "2026-02-28" });
    let imported = m.call("list_household_transactions", imported).await;
    for (name, description) in [
        ("garden", "GARDEN WORLD"),
        ("hardware", "HARDWARE HUT"),
        ("shop", "CORNER SHOP"),
        ("paint", "PAINT PLACE"),
        ("shoes", "SHOE SHOP"),
        ("shoe refund", "SHOE REFUND"),
        ("first out", "FIRST OUT"),
        ("first in", "FIRST IN"),
        ("second out", "SECOND OUT"),
        ("second in", "SECOND IN"),
        ("linked out", "LINKED OUT"),
        ("linked in", "LINKED IN"),
    ] {
        let mut txns = imported["transactions"].as_array().unwrap().iter();
        let txn = txns.find(|t| t["description"].as_str().unwrap().contains(description));
        ids.insert(name, txn.unwrap()["id"].as_str().unwrap().to_string());
    }

    ids.insert("open", m.provisional("2026-01-18", -9000, "AUD").await);
    ids.insert("wrong", m.provisional("2026-02-20", -500, "AUD").await);
    ids.insert("mistake", m.provisional("2026-02-21", -600, "AUD").await);
    ids.insert("matched", m.provisional("2026-01-10", -10000, "AUD").await);
    ids.insert("abroad", m.provisional("2026-02-22", -700, "USD").await);
    let pair = json!({
        "provisionalTxnId": ids["matched"], "txnId": ids["shop"], "confidence": 90,
    });
    m.call("match_household_provisional_transaction", pair)
        .await;

    let link = json!({
        "txnId": ids["linked out"], "otherTxnId": ids["linked in"], "confidence": 90,
    });
    m.call("link_household_transfer", link).await;
    for (name, tool, at, args) in [
        (
            "merchant",
            "create_household_merchant",
            "/merchant/id",
            json!({ "name": "Garden World" }),
        ),
        (
            "trip",
            "create_household_event",
            "/event/id",
            json!({ "name": "A trip" }),
        ),
        (
            "rule",
            "create_household_rule",
            "/rule/id",
            json!({
                "name": "None yet", "match": { "descriptionContains": "nothing like it" },
                "set": { "kind": "SPEND" },
            }),
        ),
        (
            "balance",
            "record_household_balance",
            "/balanceCheck/id",
            json!({ "accountId": ids["account"], "date": "2026-02-07", "balanceCents": 1 }),
        ),
        (
            "expense",
            "create_expense",
            "/expense/id",
            json!({
                "instanceId": finance, "date": "2026-02-08", "category": "MATERIALS",
                "supplier": "Secret Supplier", "amountCents": 2500, "gstCents": 0,
            }),
        ),
    ] {
        let id = m.make(tool, at, args).await;
        ids.insert(name, id);
    }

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
        "update_household_person" => return json!({ "id": w.id("person"), "name": "Sam S" }),
        "update_household_account" => {
            return json!({ "id": w.id("savings"), "holderPersonIds": [w.id("person")] });
        }
        "import_household_statement" => {
            return json!({
                "accountId": w.id("account"), "filename": "later.csv", "content": LATER,
            });
        }
        "resolve_household_conflict" => {
            return json!({ "id": w.id("conflict"), "resolution": "IGNORE" });
        }
        "update_household_merchant" => {
            return json!({ "id": w.id("merchant"), "name": "The Garden World" });
        }
        "get_household_enrichment_history" => return json!({ "txnId": w.id("linked out") }),
        "update_household_rule" => {
            return json!({
                "id": w.id("rule"), "name": "Still none", "set": { "kind": "FEE" },
                "match": { "descriptionContains": "nothing like it" },
            });
        }
        "record_household_balance" => {
            return json!({
                "accountId": w.id("account"), "date": "2026-02-08", "balanceCents": 957200,
            });
        }
        "remove_household_balance_check" => return json!({ "id": w.id("balance") }),
        "list_household_categories" => return json!({ "query": "groceries" }),
        "list_household_people"
        | "list_household_accounts"
        | "list_household_imports"
        | "list_household_conflicts"
        | "list_household_merchants"
        | "list_household_events"
        | "list_household_needs_review"
        | "list_household_follow_ups"
        | "list_household_rules"
        | "apply_household_rules"
        | "list_household_balance_checks"
        | "get_household_coverage"
        | "get_household_import_checklist"
        | "list_household_portfolio"
        | "list_household_provisional_transactions" => json!({}),
        "list_fx_rates"
        | "list_household_transactions"
        | "suggest_household_transfers"
        | "get_household_spending_summary"
        | "get_household_issue_counts" => json!({ "from": "2026-01-01", "to": "2026-02-28" }),
        "import_fx_rates" => json!({ "csv": RATES }),
        "get_fx_rate" => json!({ "date": "2026-01-05" }),
        "create_household_person" => json!({ "name": "Alex", "kind": "CHILD" }),
        "create_household_account" => json!({
            "name": "Loan", "institution": "nab", "accountType": "LOAN",
            "holderPersonIds": [w.id("person")],
        }),
        "create_household_merchant" => json!({ "name": "Hardware Hut" }),
        "create_household_event" => json!({ "name": "A build" }),
        "update_household_event" => json!({ "id": w.id("trip"), "archived": true }),
        "get_household_transactions" => json!({ "ids": [w.id("garden")] }),
        "flag_household_follow_up" => json!({ "txnIds": [w.id("garden")], "note": "Whose?" }),
        "clear_household_follow_up" => json!({ "txnIds": [w.id("garden")] }),
        "propose_household_enrichment" => json!({ "proposals": [{
            "txnId": w.id("garden"), "category": "housing.maintenance", "confidence": 60,
        }] }),
        "confirm_household_enrichment" => json!({ "confirmations": [{
            "txnId": w.id("garden"), "category": "housing.garden_equipment",
        }] }),
        "link_household_transfer" => json!({
            "txnId": w.id("first out"), "otherTxnId": w.id("first in"), "confidence": 90,
        }),
        "link_household_transfers" => json!({
            "pairs": [{ "txnId": w.id("second out"), "otherTxnId": w.id("second in") }],
            "confidence": 90,
        }),
        "link_household_refund" => json!({
            "refundTxnId": w.id("shoe refund"), "purchaseTxnId": w.id("shoes"), "confidence": 90,
        }),
        "unlink_household_transaction" => {
            json!({ "txnId": w.id("linked out"), "link": "TRANSFER" })
        }
        "split_household_transaction" => json!({
            "txnId": w.id("paint"), "confidence": 80,
            "parts": [{ "amountCents": -1500 }, { "amountCents": -1000, "note": "Brushes" }],
        }),
        "link_household_finance_record" => json!({
            "txnId": w.id("paint"), "kind": "EXPENSE", "recordId": w.id("expense"),
            "confidence": 80,
        }),
        "set_household_aud_amounts" => json!({
            "amounts": [{ "txnId": w.id("abroad"), "audCents": 1050 }], "confidence": 95,
        }),
        "preview_household_rule" => json!({ "match": { "descriptionContains": "paint" } }),
        "create_household_rule" => json!({
            "name": "Paint", "match": { "descriptionContains": "paint" },
            "set": { "category": "housing.maintenance" },
        }),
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
    let mut tools = access::household_tools();
    assert_eq!(tools.len(), 77);
    tools.push(("upload_household_receipt".to_string(), false));
    Family {
        f: &w.f,
        tools,
        arguments,
    }
}

/// The household's rows a tool here could write, by table and id, and the
/// files it has: statements, receipts and workbooks.
#[derive(Debug, PartialEq)]
struct Stored {
    rows: BTreeMap<String, String>,
    files: Vec<String>,
}

async fn stored(instance: &str) -> Stored {
    let client = toolbox::local_dev::dynamodb_client().await;
    let prefix = local_db_prefix().await.unwrap();
    let mut rows = BTreeMap::new();
    // An instance's row has its events. An exchange rate is of a pair, too.
    let rates = format!("{instance}#AUDUSD");
    for (table, index, key, value) in [
        ("instance", None, "id", instance),
        (
            "household_fx_rate",
            Some("series-date-index"),
            "series",
            &rates,
        ),
    ]
    .into_iter()
    .chain(
        [
            ("household_person", "instance_id-index"),
            ("household_account", "instance_id-index"),
            ("household_merchant", "instance_id-index"),
            ("household_rule", "instance_id-index"),
            ("household_import_batch", "instance_id-created_at-index"),
            ("household_conflict", "instance_id-created_at-index"),
            ("household_balance_check", "instance_id-date-index"),
            ("household_txn", "instance_id-posted_key-index"),
            ("household_receipt", "instance_id-index"),
            ("household_receipt_item", "instance_id-date_key-index"),
            ("household_holding", "instance_id-index"),
        ]
        .map(|(table, index)| (table, Some(index), "instance_id", instance)),
    ) {
        let found = client
            .query()
            .table_name(format!("{prefix}_{table}"))
            .set_index_name(index.map(str::to_string))
            .key_condition_expression("#k = :k")
            .expression_attribute_names("#k", key)
            .expression_attribute_values(":k", AttributeValue::S(value.to_string()))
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
    for top in ["household-imports", "household-receipts", "exports"] {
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
    assert_eq!(before.files.len(), 4);
    family.writes_are_refused_as_read_only(&token).await;
    assert_eq!(stored(&w.instance).await, before);
    // Reading stores one thing: the workbook the link is to.
    family.reads_work_read_only(&token).await;
    let mut now = stored(&w.instance).await;
    assert_eq!(now.rows, before.rows);
    assert_eq!(now.files.len(), 5);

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
        let uploads = uploads || tool == "import_household_statement";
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
    let theirs = stored(&w.elsewhere).await;
    for (who, token) in &callers {
        family.is_refused_like_a_missing_record(who, token).await;
        // The one tool that is of no household says the same to everybody.
        let categories = call_tool(&w.f, token, "list_household_categories", json!({})).await;
        let categories = categories.unwrap();
        assert_eq!(categories.as_object().unwrap().len(), 1);
        let listed = categories["categories"].as_array().unwrap().len();
        assert_eq!(listed, toolbox::household::category::CATEGORIES.len());
    }
    assert_eq!(stored(&w.instance).await, before);

    // Nor does naming their own household reach the other one's records.
    let token = &callers[0].1;
    for (tool, _) in &family.tools {
        let mut args = arguments(tool);
        if args.get("instanceId").is_none() || !access::names_a_record(&args) {
            continue;
        }
        args["instanceId"] = json!(w.elsewhere);
        let answer = call_tool(&w.f, token, tool, args).await;
        let none = [
            Err(json!({ "receipts": [] })),
            Err(json!({ "transactions": [] })),
        ];
        let answer = access::refusal(answer);
        assert!(
            answer.is_ok() || none.contains(&answer),
            "{tool}: {answer:?}"
        );
    }
    assert_eq!(stored(&w.instance).await, before);
    assert_eq!(stored(&w.elsewhere).await, theirs);
}

#[tokio::test]
async fn an_instance_of_another_kind_is_refused() {
    let Some(w) = world().await else { return };
    let token = access_token_for(&w.f, &w.owner).await;
    let arguments = |tool: &str| arguments(&w, tool);
    let family = family(&w, &arguments);
    for instance in [&w.support, &w.finance] {
        let before = stored(instance).await;
        for (tool, _) in &family.tools {
            let mut args = arguments(tool);
            if args.get("instanceId").is_none() {
                continue; // it names a record that only a household has
            }
            args["instanceId"] = json!(instance);
            let answer = call_tool(&w.f, &token, tool, args).await;
            let answer = access::refusal(answer);
            assert!(answer.is_ok(), "{tool}: {answer:?}");
        }
        assert_eq!(stored(instance).await, before);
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
    for (tool, _) in access::household_tools() {
        let mut args = arguments(&w, &tool);
        args["verbose"] = json!(true);
        // Only what the tool takes matters: an unknown argument is ignored.
        let shown = call_tool(&w.f, &token, &tool, args).await;
        let shown = match (tool.as_str(), shown) {
            // They can't link to what they can't see, nor is it said to exist.
            ("link_household_finance_record", shown) => {
                let refusal = shown.unwrap_err();
                assert!(refusal.ends_with("missing"), "{refusal}");
                refusal
            }
            ("import_fx_rates", shown) => shown.unwrap_err(),
            (_, shown) => shown.unwrap().to_string(),
        };
        assert!(!shown.contains("Secret"), "{tool}");
        linked += usize::from(shown.contains(&expense));
    }
    assert!(linked > 0);
}

#[tokio::test]
async fn only_an_owner_imports_exchange_rates() {
    let Some(w) = world().await else { return };
    let relative = make_user(&w.f, "mcp-relative", false).await;
    add_member(&w.f, &relative, &w.instance, false).await;
    let token = access_token_for(&w.f, &relative).await;
    let before = stored(&w.instance).await;
    let args = arguments(&w, "import_fx_rates");
    let refused = call_tool(&w.f, &token, "import_fx_rates", args).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(stored(&w.instance).await, before);
}

#[test]
fn every_tool_is_in_one_access_test() {
    let mut covered = access::ticket_tools();
    covered.extend(access::finance_tools());
    covered.extend(access::household_tools());
    let all = access::names(mcp::tools());
    assert_eq!(covered.len(), all.len());
    let distinct: HashSet<_> = covered.iter().collect();
    assert_eq!(distinct.len(), covered.len());
    for tool in &all {
        assert!(distinct.contains(tool), "{} has no access test", tool.0);
    }
}
