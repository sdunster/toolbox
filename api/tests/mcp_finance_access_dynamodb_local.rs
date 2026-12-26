//! Who may use the MCP finance tools, for **every one of them**, against
//! **DynamoDB Local** through `mcp::handle_post` with real `mtoa_` tokens. The
//! tools call `finance::service` themselves, so nothing else (no GraphQL
//! guard, no check of a document) stands between a connection and the data:
//!
//!   - a read-only connection can use exactly the tools annotated
//!     `readOnlyHint`, and every other refuses it with nothing written;
//!   - someone in another instance, a superuser without a membership and a
//!     connection limited to another instance are all refused by every tool,
//!     which answers for a record they can't see as for one that isn't there;
//!   - a support or household instance is refused by every tool that takes one.
//!
//! A new finance tool needs an entry in [`arguments`]; the tests fail without.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_finance_access_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::access::READ_ONLY_REFUSAL;
use toolbox::db;
use toolbox::db::prelude::*;
use toolbox::mcp::{finance, typed};

const NO_SUCH_ID: &str = "no-such-id";

/// A finance instance with one of everything, and its owner.
struct World {
    f: Fixture,
    owner: String,
    owner_token: String,
    instance: String,
    client: String,
    project: String,
    item: String,
    expense: String,
    draft: String,
    drafted_item: String,
    issued: String,
    payment: String,
    credit_note: String,
}

/// The id of the record under `key` in what `tool` answers.
async fn made(f: &Fixture, token: &str, tool: &str, key: &str, arguments: Value) -> String {
    let result = call_tool(f, token, tool, arguments).await;
    let result = result.unwrap_or_else(|e| panic!("{tool}: {e}"));
    result[key]["id"].as_str().unwrap().to_string()
}

async fn world() -> Option<World> {
    let f = fixture(&local_db_prefix().await?).await;
    let (instance, _) = make_instance(&f, "mcp-access", db::InstanceKind::Finance).await;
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
    let owner = make_user(&f, "mcp-access-owner", false).await;
    add_member(&f, &owner, &instance, true).await;
    let t = access_token_for(&f, &owner).await;

    let args = json!({ "instanceId": instance, "name": "Acme", "email": "acme@example.com" });
    let client = made(&f, &t, "create_client", "client", args).await;
    let args = json!({ "instanceId": instance, "name": "Website", "clientId": client });
    let project = made(&f, &t, "create_project", "project", args).await;
    let line = json!({
        "date": "2026-01-02", "description": "Design", "quantity": "1", "unitPriceCents": 10_000,
    });
    let mut args = line.clone();
    args["projectId"] = json!(project);
    let item = made(&f, &t, "create_billable_item", "item", args).await;
    let args = json!({
        "instanceId": instance, "projectId": project, "date": "2026-01-03",
        "category": "SOFTWARE_SUBSCRIPTIONS", "supplier": "A Shop", "amountCents": 1_100,
    });
    let expense = made(&f, &t, "create_expense", "expense", args).await;
    let args = json!({ "projectId": project, "newItems": [line] });
    let draft = made(&f, &t, "create_invoice", "invoice", args.clone()).await;
    let issued = made(&f, &t, "create_invoice", "invoice", args).await;
    let args = json!({ "invoiceId": issued, "issueDate": "2026-02-01" });
    made(&f, &t, "finalize_invoice", "invoice", args).await;
    let args = json!({ "invoiceId": issued, "date": "2026-02-02", "amountCents": 100 });
    made(&f, &t, "record_invoice_payment", "invoice", args).await;
    let args = json!({
        "invoiceId": issued, "issueDate": "2026-02-03", "reason": "Too much",
        "lines": [{ "description": "Part", "amountCents": 100 }],
    });
    let credit_note = made(&f, &t, "issue_credit_note", "creditNote", args).await;

    let row = |id: &str| {
        let ids = [id.to_string()];
        let db = f.db();
        async move { db.get_invoices(&ids).await.unwrap().remove(0).unwrap() }
    };
    Some(World {
        drafted_item: row(&draft).await.item_ids[0].clone(),
        payment: row(&issued).await.payments[0].id.clone(),
        owner,
        owner_token: t,
        instance,
        client,
        project,
        item,
        expense,
        draft,
        issued,
        credit_note,
        f,
    })
}

/// Arguments `tool` would accept from the owner.
fn arguments(w: &World, tool: &str) -> Value {
    let (instance, project) = (&w.instance, &w.project);
    let line = json!({ "date": "2026-01-04", "description": "More", "quantity": "1" });
    match tool {
        "list_brands"
        | "list_clients"
        | "list_projects"
        | "list_billable_items"
        | "list_expenses"
        | "list_invoices"
        | "list_credit_notes"
        | "get_vehicle_km_summary"
        | "get_receivables" => json!({ "instanceId": instance }),
        "create_client" => json!({ "instanceId": instance, "name": "Bravo" }),
        "update_client" => json!({ "id": w.client, "name": "Bravo" }),
        "create_project" => {
            json!({ "instanceId": instance, "name": "App", "clientId": w.client })
        }
        "update_project" => json!({ "id": project, "name": "App" }),
        "create_billable_item" | "update_billable_item" => {
            let mut args = line;
            args["unitPriceCents"] = json!(500);
            if tool == "create_billable_item" {
                args["projectId"] = json!(project);
            } else {
                args["id"] = json!(w.item);
            }
            args
        }
        "delete_billable_item" => json!({ "id": w.item }),
        "create_expense" => json!({
            "instanceId": instance, "date": "2026-01-05", "category": "TRAVEL",
            "supplier": "A Train", "amountCents": 500,
        }),
        "update_expense" => json!({
            "id": w.expense, "date": "2026-01-05", "category": "TRAVEL",
            "supplier": "A Train", "amountCents": 500,
        }),
        "delete_expense" => json!({ "id": w.expense }),
        "create_expense_receipt_upload" => json!({
            "expenseId": w.expense, "filename": "r.pdf", "contentType": "application/pdf",
        }),
        "attach_expense_receipt" => json!({
            "expenseId": w.expense, "key": format!("receipts/{instance}/{}/x/r.pdf", w.expense),
            "contentType": "application/pdf",
        }),
        "rebill_expense" => json!({ "expenseId": w.expense }),
        "get_invoice" | "get_invoice_pdf_url" | "send_invoice" => json!({ "invoiceId": w.issued }),
        "create_invoice" => json!({ "projectId": project, "newItems": [line] }),
        "update_invoice_details" => json!({ "invoiceId": w.draft, "notes": "Thanks" }),
        "add_invoice_items" => json!({ "invoiceId": w.draft, "itemIds": [w.item] }),
        "remove_invoice_items" => json!({ "invoiceId": w.draft, "itemIds": [w.drafted_item] }),
        "delete_invoice" => json!({ "invoiceId": w.draft }),
        "finalize_invoice" => json!({ "invoiceId": w.draft, "issueDate": "2026-02-04" }),
        "set_invoice_paid" => json!({ "invoiceId": w.issued, "paidDate": "2026-02-05" }),
        "record_invoice_payment" => {
            json!({ "invoiceId": w.issued, "date": "2026-02-05", "amountCents": 100 })
        }
        "delete_invoice_payment" => json!({ "invoiceId": w.issued, "paymentId": w.payment }),
        "issue_credit_note" => {
            json!({ "invoiceId": w.issued, "issueDate": "2026-02-05", "reason": "All of it" })
        }
        "get_credit_note_pdf_url" | "send_credit_note" => json!({ "creditNoteId": w.credit_note }),
        "get_tax_workbook_url" => json!({ "instanceId": instance, "financialYear": 2025 }),
        "get_gst_report" => json!({
            "instanceId": instance, "from": "2026-01-01", "to": "2026-06-30", "basis": "CASH",
        }),
        "export_csv" => json!({
            "instanceId": instance, "from": "2026-01-01", "to": "2026-06-30", "kind": "INVOICES",
        }),
        _ => panic!("say how to call {tool}"),
    }
}

/// Every finance tool, and whether it is annotated as only reading.
fn every_tool() -> Vec<(String, bool)> {
    let tools: Vec<_> = typed::catalogue(&finance::tools::<TestApp>())
        .iter()
        .map(|t| {
            let reads = t["annotations"]["readOnlyHint"] == json!(true);
            (t["name"].as_str().unwrap().to_string(), reads)
        })
        .collect();
    assert!(tools.len() > 30, "{}", tools.len());
    tools
}

/// Every row a finance tool could change, and the mail sent.
async fn stored(w: &World) -> Vec<String> {
    let (db, instance) = (w.f.db(), w.instance.as_str());
    let everything = 1_000;
    let items = db::ListBillableItemsPage {
        after: None,
        limit: everything,
    };
    let invoices = db::ListInvoicesPage {
        after: None,
        limit: everything,
    };
    let expenses = db::ListExpensesPage {
        after: None,
        limit: everything,
    };
    vec![
        format!("{:?}", db.get_instances(&[instance]).await.unwrap()),
        format!("{:?}", db.list_clients_by_instance(instance).await.unwrap()),
        format!(
            "{:?}",
            db.list_projects_by_instance(instance).await.unwrap()
        ),
        format!(
            "{:?}",
            db.list_billable_items(
                db::BillableItemScope::Instance(instance),
                db::BillableItemFilter::All,
                items
            )
            .await
            .unwrap()
        ),
        format!(
            "{:?}",
            db.list_invoices(
                db::InvoiceScope::Instance(instance),
                db::InvoiceListFilter::All,
                None,
                invoices
            )
            .await
            .unwrap()
        ),
        format!(
            "{:?}",
            db.list_expenses(db::ExpenseScope::Instance(instance), None, None, expenses)
                .await
                .unwrap()
        ),
        format!(
            "{:?}",
            db.list_all_credit_notes(db::CreditNoteScope::Instance(instance))
                .await
                .unwrap()
        ),
        format!("{}", db.get_invoice_counter(instance).await.unwrap()),
        format!("{}", db.get_credit_note_counter(instance).await.unwrap()),
        format!("{} sent", w.f.app.mail.sent_raw().len()),
    ]
}

#[tokio::test]
async fn a_read_only_connection_can_use_exactly_the_tools_that_read() {
    let Some(w) = world().await else { return };
    let token = limited_access_token_for(&w.f, &w.owner, None, true).await;
    let listed = rpc(&w.f, &token, "tools/list", json!({})).await["result"]["tools"].take();
    let listed: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();

    let (reads, writes): (Vec<_>, Vec<_>) = every_tool().into_iter().partition(|(_, reads)| *reads);
    let before = stored(&w).await;
    for (tool, _) in &writes {
        let refusal = call_tool(&w.f, &token, tool, arguments(&w, tool)).await;
        assert_eq!(refusal, Err(READ_ONLY_REFUSAL.to_string()), "{tool}");
        assert!(!listed.contains(&tool.as_str()), "{tool} is listed");
    }
    assert_eq!(stored(&w).await, before);

    for (tool, _) in &reads {
        let result = call_tool(&w.f, &token, tool, arguments(&w, tool)).await;
        assert!(result.is_ok(), "{tool}: {result:?}");
        assert!(listed.contains(&tool.as_str()), "{tool} isn't listed");
    }
    // The ones that render a document are among them.
    for link in [
        "get_invoice_pdf_url",
        "get_credit_note_pdf_url",
        "get_tax_workbook_url",
    ] {
        assert!(reads.iter().any(|(tool, _)| tool == link), "{link}");
    }
}

/// `args` with every record it names swapped for one that doesn't exist.
fn naming_nothing(args: &Value) -> Value {
    let mut args = args.clone();
    for (key, value) in args.as_object_mut().unwrap() {
        if key == "id" || key.ends_with("Id") {
            *value = json!(NO_SUCH_ID);
        }
    }
    args
}

#[tokio::test]
async fn every_tool_refuses_a_caller_without_a_membership() {
    let Some(w) = world().await else { return };
    let (elsewhere, _) = make_instance(&w.f, "mcp-elsewhere", db::InstanceKind::Finance).await;
    let outsider = make_user(&w.f, "mcp-outsider", false).await;
    add_member(&w.f, &outsider, &elsewhere, true).await;
    add_member(&w.f, &w.owner, &elsewhere, true).await;
    let superuser = make_user(&w.f, "mcp-super", true).await;
    let callers = [
        ("someone else", access_token_for(&w.f, &outsider).await),
        ("a superuser", access_token_for(&w.f, &superuser).await),
        (
            "a connection limited to another instance",
            limited_access_token_for(&w.f, &w.owner, Some(vec![elsewhere]), false).await,
        ),
    ];

    let before = stored(&w).await;
    for (who, token) in &callers {
        for (tool, _) in every_tool() {
            let args = arguments(&w, &tool);
            let missing = naming_nothing(&args);
            let refusal = call_tool(&w.f, token, &tool, args.clone()).await;
            let mut refusal = refusal.expect_err(&format!("{who} got through {tool}"));
            // Nothing says the record exists: the answer is the one for an
            // id that is nobody's.
            for (key, id) in args.as_object().unwrap() {
                if key == "id" || key.ends_with("Id") {
                    refusal = refusal.replace(id.as_str().unwrap(), NO_SUCH_ID);
                }
            }
            let nothing = call_tool(&w.f, token, &tool, missing).await.unwrap_err();
            assert_eq!(refusal, nothing, "{who}, {tool}");
        }
    }
    assert_eq!(stored(&w).await, before);
}

#[tokio::test]
async fn every_tool_refuses_an_instance_of_another_kind() {
    let Some(w) = world().await else { return };
    for kind in [db::InstanceKind::Support, db::InstanceKind::Household] {
        let (instance, _) = make_instance(&w.f, "mcp-kind", kind).await;
        add_member(&w.f, &w.owner, &instance, true).await;
        for (tool, _) in every_tool() {
            let mut args = arguments(&w, &tool);
            if args.get("instanceId").is_none() {
                continue;
            }
            args["instanceId"] = json!(instance);
            let refusal = call_tool(&w.f, &w.owner_token, &tool, args).await;
            let refusal = refusal.expect_err(&format!("{tool} took a {kind:?} instance"));
            assert!(
                refusal.to_lowercase().contains("finance"),
                "{tool}: {refusal}"
            );
        }
    }
}
