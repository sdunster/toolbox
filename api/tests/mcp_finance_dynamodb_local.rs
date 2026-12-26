//! Integration tests for the MCP finance tools against **DynamoDB Local**,
//! through `mcp::handle_post` with real `mtoa_` tokens:
//!
//!   - the whole lifecycle: project -> billable items -> draft invoice -> finalize
//!     (needs a business name; strictly final afterwards) -> paid -> PDF link,
//!     with a draft's PDF link the watermarked review copy;
//!   - draft editing (add/remove/delete) and `update_project`'s merge semantics,
//!     and invoicing in one call with `newItems` (no `create_billable_item` first),
//!     including keeping a project's brand; `list_brands`;
//!   - expenses: a purchase and a cents-per-km trip, update/delete, and the
//!     caller's financial-year km summary;
//!   - receipts: a presigned upload, then attach (type, upload and ownership
//!     checked);
//!   - the boundaries: a superuser without a membership sees nothing (and
//!     someone else's invoice looks exactly like a missing one), and a support
//!     instance is refused by the service's own kind check. Every tool's are in
//!     `mcp_finance_access_dynamodb_local.rs`.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_finance_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db;
use toolbox::db::prelude::*;

struct World {
    f: Fixture,
    instance: String,
    member_token: String,
    outsider_token: String,
    support_token: String,
    support_instance: String,
}

async fn world() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let f = fixture(&prefix).await;
    let (instance, _) = make_instance(&f, "mcp-inv", db::InstanceKind::Finance).await;
    let (support_instance, _) =
        make_instance(&f, "mcp-inv-support", db::InstanceKind::Support).await;
    let member = make_user(&f, "mcp-inv-member", false).await;
    let outsider = make_user(&f, "mcp-inv-outsider", true).await;
    add_member(&f, &member, &instance, false).await;
    add_member(&f, &member, &support_instance, false).await;
    Some(World {
        member_token: access_token_for(&f, &member).await,
        outsider_token: access_token_for(&f, &outsider).await,
        support_token: access_token_for(&f, &member).await,
        f,
        instance,
        support_instance,
    })
}

async fn set_business_name(w: &World) {
    w.f.db()
        .update_instance(
            &w.instance,
            db::InstanceUpdateShape::SetFinanceSettings {
                business_name: Some("Fictional Trading Co"),
                business_abn: None,
                business_address: None,
                business_phone: None,
                business_email: None,
                payment_details: Some("BSB 000-000 Acct 12345678"),
                gst_registered: true,
                currency: None,
                payment_terms_days: None,
            },
        )
        .await
        .unwrap();
}

/// A client created through `create_client`, with `extra` merged into the
/// arguments; its id.
async fn client(w: &World, extra: Value) -> String {
    let mut args = json!({"instanceId": w.instance, "name": "Acme Pty Ltd",
                          "abn": "12 345 678 901"});
    for (k, v) in extra.as_object().unwrap() {
        args[k] = v.clone();
    }
    call_tool(&w.f, &w.member_token, "create_client", args)
        .await
        .unwrap()["client"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn project(w: &World, name: &str) -> String {
    let client_id = client(w, json!({})).await;
    let p = call_tool(
        &w.f,
        &w.member_token,
        "create_project",
        json!({"instanceId": w.instance, "name": name, "clientId": client_id,
               "reference": "PO-1"}),
    )
    .await
    .unwrap();
    p["project"]["id"].as_str().unwrap().to_string()
}

async fn item(w: &World, project_id: &str, quantity: Value, price: i64) -> Value {
    call_tool(
        &w.f,
        &w.member_token,
        "create_billable_item",
        json!({"projectId": project_id, "date": "2026-09-01", "description": "Consulting",
               "quantity": quantity, "unitPriceCents": price}),
    )
    .await
    .unwrap()["item"]
        .clone()
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn full_lifecycle_from_project_to_pdf() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    let pid = project(&w, "Website").await;

    // Money: quantity is a string (a JSON number is accepted too); amount is server-computed.
    let a = item(&w, &pid, json!("1.5"), 10_000).await;
    assert_eq!(a["amountCents"], 15_000);
    assert_eq!(a["status"], "UNBILLED");
    let b = item(&w, &pid, json!(2), 5_050).await;
    assert_eq!(b["quantity"], "2");
    assert_eq!(b["amountCents"], 10_100);

    let unbilled = call_tool(
        &w.f,
        t,
        "list_billable_items",
        json!({"instanceId": w.instance, "projectId": pid, "filter": "UNBILLED"}),
    )
    .await
    .unwrap();
    assert_eq!(unbilled["items"].as_array().unwrap().len(), 2);

    // Draft: no number yet, items become DRAFT.
    let inv = call_tool(
        &w.f,
        t,
        "create_invoice",
        json!({"projectId": pid, "itemIds": [id(&a), id(&b)]}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(inv["status"], "DRAFT");
    assert!(inv["number"].is_null() && inv["displayNumber"].is_null());
    let inv_id = id(&inv);
    // A draft's PDF is the watermarked review copy.
    let draft_pdf = call_tool(&w.f, t, "get_invoice_pdf_url", json!({"invoiceId": inv_id}))
        .await
        .unwrap();
    assert!(
        draft_pdf["url"]
            .as_str()
            .unwrap()
            .ends_with("/Invoice-DRAFT.pdf"),
        "{draft_pdf}"
    );
    let billed = call_tool(
        &w.f,
        t,
        "list_billable_items",
        json!({"instanceId": w.instance, "filter": "BILLED"}),
    )
    .await
    .unwrap();
    assert!(
        billed["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["status"] == "DRAFT")
    );

    // A draft's item can still be edited, and the draft follows.
    let edited = call_tool(
        &w.f,
        t,
        "update_billable_item",
        json!({"id": id(&a), "date": "2026-09-01", "description": "Consulting (revised)", "quantity": "2", "unitPriceCents": 10_000}),
    )
    .await
    .unwrap();
    assert_eq!(edited["item"]["amountCents"], 20_000);

    // Finalizing needs a business name...
    let no_name = call_tool(
        &w.f,
        t,
        "finalize_invoice",
        json!({"invoiceId": inv_id, "issueDate": "2026-09-29"}),
    )
    .await
    .unwrap_err();
    assert!(no_name.to_lowercase().contains("settings"), "{no_name}");
    set_business_name(&w).await;

    // ...and is then final: numbered, frozen, locked.
    let fin = call_tool(
        &w.f,
        t,
        "finalize_invoice",
        json!({"invoiceId": inv_id, "issueDate": "2026-09-29"}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(fin["status"], "FINALIZED");
    assert_eq!(fin["issueDate"], "2026-09-29");
    assert!(fin["displayNumber"].as_str().unwrap().len() >= 3);
    assert_eq!(fin["seller"]["name"], "Fictional Trading Co");
    assert_eq!(fin["billTo"]["name"], "Acme Pty Ltd");
    assert_eq!(
        fin["totalCents"].as_i64().unwrap(),
        fin["subtotalCents"].as_i64().unwrap() + fin["gstCents"].as_i64().unwrap()
    );

    assert!(
        call_tool(
            &w.f,
            t,
            "finalize_invoice",
            json!({"invoiceId": inv_id, "issueDate": "2026-09-30"})
        )
        .await
        .is_err()
    );
    assert!(
        call_tool(&w.f, t, "update_billable_item",
            json!({"id": id(&a), "date": "2026-09-01", "description": "x", "quantity": "1", "unitPriceCents": 1}))
            .await
            .is_err(),
        "items on a finalized invoice are locked"
    );
    assert!(
        call_tool(&w.f, t, "delete_billable_item", json!({"id": id(&a)}))
            .await
            .is_err()
    );
    assert!(
        call_tool(&w.f, t, "delete_invoice", json!({"invoiceId": inv_id}))
            .await
            .is_err()
    );
    assert!(
        call_tool(
            &w.f,
            t,
            "remove_invoice_items",
            json!({"invoiceId": inv_id, "itemIds": [id(&a)]})
        )
        .await
        .is_err()
    );

    // Paid, then unpaid again.
    let paid = call_tool(
        &w.f,
        t,
        "set_invoice_paid",
        json!({"invoiceId": inv_id, "paidDate": "2026-10-05"}),
    )
    .await
    .unwrap();
    assert_eq!(paid["invoice"]["paidDate"], "2026-10-05");
    let unpaid = call_tool(
        &w.f,
        t,
        "list_invoices",
        json!({"instanceId": w.instance, "filter": "UNPAID"}),
    )
    .await
    .unwrap();
    assert!(
        unpaid["invoices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["id"] != json!(inv_id))
    );
    let cleared = call_tool(&w.f, t, "set_invoice_paid", json!({"invoiceId": inv_id}))
        .await
        .unwrap();
    assert!(cleared["invoice"]["paidDate"].is_null());

    // The link, and the read-back.
    let pdf = call_tool(&w.f, t, "get_invoice_pdf_url", json!({"invoiceId": inv_id}))
        .await
        .unwrap();
    assert!(!pdf["url"].as_str().unwrap().is_empty());
    let got = call_tool(&w.f, t, "get_invoice", json!({"invoiceId": inv_id}))
        .await
        .unwrap();
    assert_eq!(got["invoice"]["lines"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn draft_invoices_can_be_reshaped_and_deleted() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    let pid = project(&w, "Draft work").await;
    let (a, b) = (
        item(&w, &pid, json!("1"), 1_000).await,
        item(&w, &pid, json!("1"), 2_000).await,
    );

    let inv = call_tool(
        &w.f,
        t,
        "create_invoice",
        json!({"projectId": pid, "itemIds": [id(&a)]}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    let inv_id = id(&inv);
    let added = call_tool(
        &w.f,
        t,
        "add_invoice_items",
        json!({"invoiceId": inv_id, "itemIds": [id(&b)]}),
    )
    .await
    .unwrap();
    assert_eq!(added["invoice"]["items"].as_array().unwrap().len(), 2);
    let removed = call_tool(
        &w.f,
        t,
        "remove_invoice_items",
        json!({"invoiceId": inv_id, "itemIds": [id(&a)]}),
    )
    .await
    .unwrap();
    assert_eq!(removed["invoice"]["items"].as_array().unwrap().len(), 1);

    // An empty draft exists but can't be finalized.
    call_tool(
        &w.f,
        t,
        "remove_invoice_items",
        json!({"invoiceId": inv_id, "itemIds": [id(&b)]}),
    )
    .await
    .unwrap();
    set_business_name(&w).await;
    assert!(
        call_tool(
            &w.f,
            t,
            "finalize_invoice",
            json!({"invoiceId": inv_id, "issueDate": "2026-09-29"})
        )
        .await
        .is_err()
    );

    // Deleting the draft frees its items again.
    assert_eq!(
        call_tool(&w.f, t, "delete_invoice", json!({"invoiceId": inv_id}))
            .await
            .unwrap()["deletedId"],
        json!(inv_id)
    );
    let unbilled = call_tool(
        &w.f,
        t,
        "list_billable_items",
        json!({"instanceId": w.instance, "projectId": pid, "filter": "UNBILLED"}),
    )
    .await
    .unwrap();
    assert_eq!(unbilled["items"].as_array().unwrap().len(), 2);
    // ...and an unbilled item can be deleted.
    call_tool(&w.f, t, "delete_billable_item", json!({"id": id(&a)}))
        .await
        .unwrap();
}

/// `newItems` cuts an invoice without touching the unbilled pool: one
/// `create_invoice` call, then more lines with `add_invoice_items`, and a new
/// line missing a required field is named before the call.
#[tokio::test]
async fn invoice_lines_can_be_entered_directly() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    let pid = project(&w, "Direct lines").await;

    let created = call_tool(
        &w.f,
        t,
        "create_invoice",
        json!({"projectId": pid, "reference": "PO-77", "newItems": [
            {"date": "2026-09-02", "description": "Design", "quantity": "3", "unit": "hrs",
             "unitPriceCents": 12_000},
            {"date": "2026-09-03", "description": "Hosting", "quantity": 1,
             "unitPriceCents": 5_000, "gstFree": true},
        ]}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    let inv_id = id(&created);
    assert_eq!(created["status"], "DRAFT");
    assert_eq!(created["ownReference"], "PO-77");
    let items = created["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|i| i["status"] == "DRAFT"));
    assert_eq!(items[0]["unit"], "hrs");
    assert_eq!(items[1]["gstFree"], true);
    assert_eq!(created["subtotalCents"], 41_000);

    // Nothing went through the unbilled pool.
    let unbilled = call_tool(
        &w.f,
        t,
        "list_billable_items",
        json!({"instanceId": w.instance, "projectId": pid, "filter": "UNBILLED"}),
    )
    .await
    .unwrap();
    assert!(unbilled["items"].as_array().unwrap().is_empty());

    let added = call_tool(
        &w.f,
        t,
        "add_invoice_items",
        json!({"invoiceId": inv_id, "newItems": [
            {"date": "2026-09-04", "description": "Returning client", "quantity": "1",
             "unitPriceCents": 1_000, "kind": "DISCOUNT"},
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(added["invoice"]["items"].as_array().unwrap().len(), 3);
    assert_eq!(added["invoice"]["subtotalCents"], 40_000);

    let missing = call_tool(
        &w.f,
        t,
        "add_invoice_items",
        json!({"invoiceId": inv_id, "newItems": [{"date": "2026-09-04", "quantity": "1"}]}),
    )
    .await
    .unwrap_err();
    assert!(missing.contains("newItems[0]"), "{missing}");
    let nothing = call_tool(&w.f, t, "create_invoice", json!({"projectId": pid}))
        .await
        .unwrap_err();
    assert!(nothing.contains("At least one item"), "{nothing}");

    set_business_name(&w).await;
    let finalized = call_tool(
        &w.f,
        t,
        "finalize_invoice",
        json!({"invoiceId": inv_id, "issueDate": "2026-09-30"}),
    )
    .await
    .unwrap();
    assert_eq!(finalized["invoice"]["lines"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn update_project_merges_and_archiving_blocks_new_items() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    let pid = project(&w, "Merge me").await;

    // Only `reference` changes; everything else keeps its value.
    let p = call_tool(
        &w.f,
        t,
        "update_project",
        json!({"id": pid, "reference": "PO-2"}),
    )
    .await
    .unwrap();
    assert_eq!(p["project"]["reference"], "PO-2");
    assert_eq!(p["project"]["client"]["name"], "Acme Pty Ltd");
    assert_eq!(p["project"]["archived"], false);
    let client_id = p["project"]["client"]["id"].as_str().unwrap().to_string();

    // An empty string clears an optional field; the rest is kept.
    let cleared = call_tool(
        &w.f,
        t,
        "update_project",
        json!({"id": pid, "reference": ""}),
    )
    .await
    .unwrap();
    assert!(cleared["project"]["reference"].is_null());
    assert_eq!(cleared["project"]["client"]["id"], client_id.as_str());

    // update_client merges the same way.
    let c = call_tool(
        &w.f,
        t,
        "update_client",
        json!({"id": client_id, "abn": "", "email": "Accounts@Acme.Example.com"}),
    )
    .await
    .unwrap();
    assert!(c["client"]["abn"].is_null());
    assert_eq!(c["client"]["name"], "Acme Pty Ltd");
    assert_eq!(c["client"]["email"], "accounts@acme.example.com");
    let listed = call_tool(&w.f, t, "list_clients", json!({"instanceId": w.instance}))
        .await
        .unwrap();
    assert!(
        listed["clients"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == client_id.as_str())
    );

    // Archived: hidden by default, and takes no new items.
    call_tool(
        &w.f,
        t,
        "update_project",
        json!({"id": pid, "archived": true}),
    )
    .await
    .unwrap();
    let visible = call_tool(&w.f, t, "list_projects", json!({"instanceId": w.instance}))
        .await
        .unwrap();
    assert!(
        visible["projects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != json!(pid))
    );
    let all = call_tool(
        &w.f,
        t,
        "list_projects",
        json!({"instanceId": w.instance, "includeArchived": true}),
    )
    .await
    .unwrap();
    assert!(
        all["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == json!(pid))
    );
    assert!(
        call_tool(&w.f, t, "create_billable_item",
            json!({"projectId": pid, "date": "2026-09-01", "description": "x", "quantity": "1", "unitPriceCents": 1}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn boundaries_match_the_site() {
    let Some(w) = world().await else { return };
    let pid = project(&w, "Private").await;
    let it = item(&w, &pid, json!("1"), 1_000).await;
    let inv = call_tool(
        &w.f,
        &w.member_token,
        "create_invoice",
        json!({"projectId": pid, "itemIds": [id(&it)]}),
    )
    .await
    .unwrap()["invoice"]
        .clone();

    // A superuser without a membership gets no finance access...
    let o = &w.outsider_token;
    assert!(
        call_tool(&w.f, o, "list_projects", json!({"instanceId": w.instance}))
            .await
            .is_err()
    );
    assert!(
        call_tool(&w.f, o, "list_invoices", json!({"instanceId": w.instance}))
            .await
            .is_err()
    );
    assert!(
        call_tool(
            &w.f,
            o,
            "create_project",
            json!({"instanceId": w.instance, "name": "x", "clientId": "y"})
        )
        .await
        .is_err()
    );
    // ...and someone else's invoice or project reads exactly like a missing one.
    let hidden = call_tool(&w.f, o, "get_invoice", json!({"invoiceId": id(&inv)}))
        .await
        .unwrap_err();
    let missing = call_tool(
        &w.f,
        o,
        "get_invoice",
        json!({"invoiceId": "no-such-invoice"}),
    )
    .await
    .unwrap_err();
    assert_eq!(hidden, missing);
    let hidden = call_tool(
        &w.f,
        o,
        "update_project",
        json!({"id": pid, "name": "hijack"}),
    )
    .await
    .unwrap_err();
    let missing = call_tool(
        &w.f,
        o,
        "update_project",
        json!({"id": "no-such-project", "name": "hijack"}),
    )
    .await
    .unwrap_err();
    assert_eq!(hidden, missing);
    assert!(
        call_tool(
            &w.f,
            o,
            "finalize_invoice",
            json!({"invoiceId": id(&inv), "issueDate": "2026-09-29"})
        )
        .await
        .is_err()
    );

    // A member of a *support* instance can't use finance tools on it.
    assert!(
        call_tool(
            &w.f,
            &w.support_token,
            "list_projects",
            json!({"instanceId": w.support_instance})
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn finance_tools_are_listed_and_finalize_warns() {
    let Some(w) = world().await else { return };
    let list = rpc(&w.f, &w.member_token, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    for expected in [
        "list_clients",
        "create_client",
        "update_client",
        "update_invoice_details",
        "list_projects",
        "create_project",
        "update_project",
        "list_billable_items",
        "create_billable_item",
        "update_billable_item",
        "delete_billable_item",
        "list_invoices",
        "get_invoice",
        "create_invoice",
        "add_invoice_items",
        "remove_invoice_items",
        "delete_invoice",
        "finalize_invoice",
        "set_invoice_paid",
        "get_invoice_pdf_url",
        "list_expenses",
        "create_expense",
        "update_expense",
        "delete_expense",
        "create_expense_receipt_upload",
        "attach_expense_receipt",
        "get_vehicle_km_summary",
    ] {
        assert!(tools.iter().any(|t| t["name"] == expected), "{expected}");
    }
    let finalize = tools
        .iter()
        .find(|t| t["name"] == "finalize_invoice")
        .unwrap();
    assert!(
        finalize["description"]
            .as_str()
            .unwrap()
            .contains("IRREVERSIBLE")
    );
    assert_eq!(finalize["annotations"]["destructiveHint"], true);
    assert!(finalize["inputSchema"]["properties"]["number"].is_object());
    // Owner-level settings are deliberately not tools.
    assert!(
        !tools
            .iter()
            .any(|t| t["name"].as_str().unwrap().contains("settings"))
    );
    assert!(
        call_tool(
            &w.f,
            &w.member_token,
            "finalize_invoice",
            json!({"invoiceId": "x"})
        )
        .await
        .is_err(),
        "issueDate is required"
    );
}

#[tokio::test]
async fn expenses_and_vehicle_km() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    let project_id = project(&w, "Expenses job").await;

    let bought = call_tool(
        &w.f,
        t,
        "create_expense",
        json!({"instanceId": w.instance, "projectId": project_id, "date": "2026-09-02",
               "category": "MATERIALS", "supplier": "Fictional Hardware",
               "amountCents": 5_500, "gstCents": 500}),
    )
    .await
    .unwrap()["expense"]
        .clone();
    assert_eq!(bought["amountCents"], 5_500);
    assert_eq!(bought["project"]["id"], json!(project_id));

    // A JSON number distance is accepted; 10 km on 2 Sep 2026 at 91c.
    let trip = call_tool(
        &w.f,
        t,
        "create_expense",
        json!({"instanceId": w.instance, "date": "2026-09-03", "category": "VEHICLE_KM",
               "description": "Client meeting", "distanceKm": 10}),
    )
    .await
    .unwrap()["expense"]
        .clone();
    assert_eq!(trip["distanceKm"], "10");
    assert_eq!(trip["rateCentsPerKm"], 91);
    assert_eq!(trip["amountCents"], 910);

    let refused = call_tool(
        &w.f,
        t,
        "create_expense",
        json!({"instanceId": w.instance, "date": "2026-09-03", "category": "VEHICLE_KM",
               "description": "Fuel", "distanceKm": "5", "supplier": "Fictional Fuel"}),
    )
    .await;
    assert!(refused.is_err(), "{refused:?}");

    let updated = call_tool(
        &w.f,
        t,
        "update_expense",
        json!({"id": id(&trip), "date": "2026-09-03", "category": "VEHICLE_KM",
               "description": "Client meeting", "distanceKm": "25.5"}),
    )
    .await
    .unwrap();
    assert_eq!(updated["expense"]["distanceKm"], "25.5");

    let summary = call_tool(
        &w.f,
        t,
        "get_vehicle_km_summary",
        json!({"instanceId": w.instance, "financialYear": 2026}),
    )
    .await
    .unwrap();
    assert_eq!(summary["summary"]["totalKm"], "25.5");
    assert_eq!(summary["summary"]["capKm"], 5000);

    let trips = call_tool(
        &w.f,
        t,
        "list_expenses",
        json!({"instanceId": w.instance, "category": "VEHICLE_KM"}),
    )
    .await
    .unwrap();
    let trips = trips["expenses"].as_array().unwrap();
    assert_eq!(trips.len(), 1);
    assert_eq!(trips[0]["id"], json!(id(&trip)));

    let deleted = call_tool(&w.f, t, "delete_expense", json!({"id": id(&bought)}))
        .await
        .unwrap();
    assert_eq!(deleted["deletedId"], json!(id(&bought)));

    // A superuser without a membership sees nothing; a support instance is refused.
    assert!(
        call_tool(
            &w.f,
            &w.outsider_token,
            "list_expenses",
            json!({"instanceId": w.instance}),
        )
        .await
        .is_err()
    );
    assert!(
        call_tool(
            &w.f,
            &w.support_token,
            "list_expenses",
            json!({"instanceId": w.support_instance}),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn receipts_upload_then_attach() {
    use toolbox::storage::Handler as _;
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    let expense = |supplier: &'static str| {
        let w = &w;
        async move {
            id(&call_tool(
                &w.f,
                &w.member_token,
                "create_expense",
                json!({"instanceId": w.instance, "date": "2026-10-27",
                       "category": "TOOLS_EQUIPMENT", "supplier": supplier,
                       "amountCents": 2_200}),
            )
            .await
            .unwrap()["expense"])
        }
    };
    let expense_id = expense("Fictional Electronics").await;
    let other_id = expense("Fictional Hardware").await;

    // Only receipt file types.
    let refused = call_tool(
        &w.f,
        t,
        "create_expense_receipt_upload",
        json!({"expenseId": expense_id, "filename": "x.html", "contentType": "text/html"}),
    )
    .await;
    assert!(refused.unwrap_err().contains("must be one of"));

    let upload = call_tool(
        &w.f,
        t,
        "create_expense_receipt_upload",
        json!({"expenseId": expense_id, "filename": "receipt.pdf",
               "contentType": "application/pdf"}),
    )
    .await
    .unwrap();
    let key = upload["key"].as_str().unwrap().to_string();
    assert!(key.ends_with("/receipt.pdf"), "{key}");
    assert!(upload["uploadUrl"].as_str().is_some());
    assert_eq!(upload["method"], "PUT");
    assert_eq!(upload["headers"]["Content-Type"], "application/pdf");
    assert_eq!(upload["expiresInSeconds"], 900);

    let attach = |expense_id: &str, content_type: &str| json!({"expenseId": expense_id, "key": key, "contentType": content_type});
    // Not uploaded yet.
    let r = call_tool(
        &w.f,
        t,
        "attach_expense_receipt",
        attach(&expense_id, "application/pdf"),
    )
    .await;
    assert!(r.unwrap_err().contains("finished uploading"));

    w.f.app
        .storage
        .put_bytes(&key, b"%PDF-1.4 receipt", "application/pdf")
        .await
        .unwrap();
    // Type checked on attach too; another expense can't claim the upload.
    let r = call_tool(
        &w.f,
        t,
        "attach_expense_receipt",
        attach(&expense_id, "text/plain"),
    )
    .await;
    assert!(r.is_err());
    let r = call_tool(
        &w.f,
        t,
        "attach_expense_receipt",
        attach(&other_id, "application/pdf"),
    )
    .await;
    assert!(r.is_err());

    let attached = call_tool(
        &w.f,
        t,
        "attach_expense_receipt",
        attach(&expense_id, "application/pdf"),
    )
    .await
    .unwrap();
    let receipts = attached["expense"]["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["filename"], "receipt.pdf");
    assert_eq!(receipts[0]["contentType"], "application/pdf");
    assert_eq!(receipts[0]["size"], 16);

    // A superuser without a membership can't start an upload.
    assert!(
        call_tool(
            &w.f,
            &w.outsider_token,
            "create_expense_receipt_upload",
            json!({"expenseId": expense_id, "filename": "r.pdf",
                   "contentType": "application/pdf"}),
        )
        .await
        .is_err()
    );
}

/// Importing an existing invoice exactly as issued: a backdated item, the
/// original number and issue date (owner-only), and a backdated paid date.
#[tokio::test]
async fn owner_can_import_an_invoice_with_its_original_number_and_dates() {
    let Some(w) = world().await else { return };
    set_business_name(&w).await;
    let owner = make_user(&w.f, "mcp-inv-owner", false).await;
    add_member(&w.f, &owner, &w.instance, true).await;
    let owner_token = access_token_for(&w.f, &owner).await;

    let pid = project(&w, "Imported").await;
    let it = call_tool(
        &w.f,
        &owner_token,
        "create_billable_item",
        json!({"projectId": pid, "date": "2019-02-11", "description": "Old work",
               "quantity": "3", "unitPriceCents": 5_000}),
    )
    .await
    .unwrap()["item"]
        .clone();
    let inv = call_tool(
        &w.f,
        &owner_token,
        "create_invoice",
        json!({"projectId": pid, "itemIds": [id(&it)]}),
    )
    .await
    .unwrap()["invoice"]
        .clone();

    // A plain member can't choose a number.
    let denied = call_tool(
        &w.f,
        &w.member_token,
        "finalize_invoice",
        json!({"invoiceId": id(&inv), "issueDate": "2019-02-28", "number": 1017}),
    )
    .await
    .unwrap_err();
    assert!(denied.contains("owner"), "{denied}");

    let fin = call_tool(
        &w.f,
        &owner_token,
        "finalize_invoice",
        json!({"invoiceId": id(&inv), "issueDate": "2019-02-28", "number": 1017}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(fin["number"], 1017);
    assert_eq!(fin["displayNumber"], "1017");
    assert_eq!(fin["issueDate"], "2019-02-28");
    assert_eq!(fin["lines"][0]["date"], "2019-02-11");

    // A lower number is fine while unused; a used one is refused.
    let older = call_tool(
        &w.f,
        &owner_token,
        "create_billable_item",
        json!({"projectId": pid, "date": "2018-06-01", "description": "Older work",
               "quantity": "1", "unitPriceCents": 9_900}),
    )
    .await
    .unwrap()["item"]
        .clone();
    let older_inv = call_tool(
        &w.f,
        &owner_token,
        "create_invoice",
        json!({"projectId": pid, "itemIds": [id(&older)]}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    let reused = call_tool(
        &w.f,
        &owner_token,
        "finalize_invoice",
        json!({"invoiceId": id(&older_inv), "issueDate": "2018-06-30", "number": 1017}),
    )
    .await
    .unwrap_err();
    assert!(reused.contains("already used"), "{reused}");
    let older_fin = call_tool(
        &w.f,
        &owner_token,
        "finalize_invoice",
        json!({"invoiceId": id(&older_inv), "issueDate": "2018-06-30", "number": 998}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(older_fin["displayNumber"], "998");

    // A credit note can be imported under its own number too — owner only.
    let denied = call_tool(
        &w.f,
        &w.member_token,
        "issue_credit_note",
        json!({"invoiceId": id(&older_inv), "issueDate": "2018-07-15",
               "reason": "Returned", "number": 12}),
    )
    .await
    .unwrap_err();
    assert!(denied.contains("owner"), "{denied}");
    let note = call_tool(
        &w.f,
        &owner_token,
        "issue_credit_note",
        json!({"invoiceId": id(&older_inv), "issueDate": "2018-07-15",
               "reason": "Returned", "number": 12,
               "lines": [{"description": "Returned part", "amountCents": 1_000}]}),
    )
    .await
    .unwrap()["creditNote"]
        .clone();
    assert_eq!(note["displayNumber"], "CN-012");
    let reused = call_tool(
        &w.f,
        &owner_token,
        "issue_credit_note",
        json!({"invoiceId": id(&older_inv), "issueDate": "2018-07-16",
               "reason": "Again", "number": 12,
               "lines": [{"description": "Again", "amountCents": 1_000}]}),
    )
    .await
    .unwrap_err();
    assert!(reused.contains("already used"), "{reused}");
    // The automatic sequence carries on after the highest one used.
    let next = call_tool(
        &w.f,
        &w.member_token,
        "issue_credit_note",
        json!({"invoiceId": id(&older_inv), "issueDate": "2018-07-17",
               "reason": "More", "lines": [{"description": "More", "amountCents": 1_000}]}),
    )
    .await
    .unwrap()["creditNote"]
        .clone();
    assert_eq!(next["displayNumber"], "CN-013");

    let paid = call_tool(
        &w.f,
        &owner_token,
        "set_invoice_paid",
        json!({"invoiceId": id(&inv), "paidDate": "2019-03-15"}),
    )
    .await
    .unwrap();
    assert_eq!(paid["invoice"]["paidDate"], "2019-03-15");

    assert!(
        call_tool(
            &w.f,
            &owner_token,
            "finalize_invoice",
            json!({"invoiceId": "x", "issueDate": "2019-02-28", "number": "seven"}),
        )
        .await
        .unwrap_err()
        .contains("\"number\" is the wrong type")
    );
}

#[tokio::test]
async fn payments_credit_notes_sending_and_reports() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    set_business_name(&w).await;
    let client_id = client(
        &w,
        json!({"email": "accounts@acme.example.com", "paymentTermsDays": 7}),
    )
    .await;
    let pid = call_tool(
        &w.f,
        t,
        "create_project",
        json!({"instanceId": w.instance, "name": "Fitout", "clientId": client_id,
               "defaultUnitPriceCents": 10_000}),
    )
    .await
    .unwrap()["project"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // No price: the project's default rate applies.
    let it = call_tool(
        &w.f,
        t,
        "create_billable_item",
        json!({"projectId": pid, "date": "2026-09-01", "description": "Labour", "quantity": "2"}),
    )
    .await
    .unwrap()["item"]
        .clone();
    assert_eq!(it["unitPriceCents"], 10_000);
    let inv = call_tool(
        &w.f,
        t,
        "create_invoice",
        json!({"projectId": pid, "itemIds": [id(&it)]}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    let fin = call_tool(
        &w.f,
        t,
        "finalize_invoice",
        json!({"invoiceId": id(&inv), "issueDate": "2026-09-01"}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(fin["dueDate"], "2026-09-08");
    assert_eq!(fin["totalCents"], 22_000); // GST-registered via set_business_name

    let paid = call_tool(
        &w.f,
        t,
        "record_invoice_payment",
        json!({"invoiceId": id(&fin), "date": "2026-09-05", "amountCents": 11_000}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(paid["balanceCents"], 11_000);
    assert!(paid["paidDate"].is_null());

    let note = call_tool(
        &w.f,
        t,
        "issue_credit_note",
        json!({"invoiceId": id(&fin), "issueDate": "2026-09-06", "reason": "Discount",
               "lines": [{"description": "Discount", "amountCents": 10_000}]}),
    )
    .await
    .unwrap()["creditNote"]
        .clone();
    assert_eq!(note["totalCents"], 11_000);
    assert!(note["displayNumber"].as_str().unwrap().starts_with("CN-"));
    let after = call_tool(&w.f, t, "get_invoice", json!({"invoiceId": id(&fin)}))
        .await
        .unwrap()["invoice"]
        .clone();
    assert_eq!(after["balanceCents"], 0);
    assert_eq!(after["paidDate"], "2026-09-06");

    let sent = call_tool(&w.f, t, "send_invoice", json!({"invoiceId": id(&fin)}))
        .await
        .unwrap()["invoice"]
        .clone();
    assert!(sent["sentAt"].is_i64());
    assert_eq!(
        w.f.app.mail.sent_raw().last().unwrap().to,
        vec!["accounts@acme.example.com"]
    );

    let report = call_tool(
        &w.f,
        t,
        "get_gst_report",
        json!({"instanceId": w.instance, "from": "2026-07-01", "to": "2026-09-30", "basis": "ACCRUAL"}),
    )
    .await
    .unwrap()["report"]
        .clone();
    assert_eq!(report["salesCents"], 11_000);
    let workbook = call_tool(
        &w.f,
        t,
        "get_tax_workbook_url",
        json!({"instanceId": w.instance, "financialYear": 2026}),
    )
    .await
    .unwrap()["url"]
        .clone();
    assert!(
        workbook
            .as_str()
            .unwrap()
            .contains("Tax-Workbook-FY2026-27.xlsx"),
        "{workbook}"
    );
    let csv = call_tool(
        &w.f,
        t,
        "export_csv",
        json!({"instanceId": w.instance, "kind": "PAYMENTS", "from": "2026-09-01", "to": "2026-09-30"}),
    )
    .await
    .unwrap()["csv"]
        .clone();
    assert!(csv.as_str().unwrap().contains("110.00"));
    let receivables = call_tool(
        &w.f,
        t,
        "get_receivables",
        json!({"instanceId": w.instance}),
    )
    .await
    .unwrap();
    assert_eq!(receivables["receivables"]["totalCents"], 0);

    // An outsider can't credit someone else's invoice.
    assert!(
        call_tool(
            &w.f,
            &w.outsider_token,
            "issue_credit_note",
            json!({"invoiceId": id(&fin), "issueDate": "2026-09-07", "reason": "x"}),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn brands_are_listed_and_update_project_keeps_the_brand() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    set_business_name(&w).await;
    let brand = db::Brand {
        id: format!("brand-{}", nanoid::nanoid!(8)),
        name: "Positive Rate".into(),
        email: None,
        phone: None,
        address: None,
        payment_details: None,
        archived: false,
    };
    assert!(
        w.f.db()
            .set_brands(&w.instance, &[], std::slice::from_ref(&brand))
            .await
            .unwrap()
    );

    let listed = call_tool(&w.f, t, "list_brands", json!({"instanceId": w.instance}))
        .await
        .unwrap();
    let names: Vec<&str> = listed["brands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Fictional Trading Co", "Positive Rate"]);
    assert_eq!(listed["brands"][0]["brandId"], "default");

    let client_id = client(&w, json!({})).await;
    let p = call_tool(
        &w.f,
        t,
        "create_project",
        json!({"instanceId": w.instance, "name": "Branded", "clientId": client_id,
               "brandId": brand.id}),
    )
    .await
    .unwrap();
    let pid = p["project"]["id"].as_str().unwrap().to_string();
    assert_eq!(p["project"]["brand"]["brandId"], brand.id.as_str());

    // An update that doesn't mention the brand keeps it...
    let p = call_tool(
        &w.f,
        t,
        "update_project",
        json!({"id": pid, "reference": "PO-9"}),
    )
    .await
    .unwrap();
    assert_eq!(p["project"]["brand"]["brandId"], brand.id.as_str());
    // ...and "default" moves it back.
    let p = call_tool(
        &w.f,
        t,
        "update_project",
        json!({"id": pid, "brandId": "default"}),
    )
    .await
    .unwrap();
    assert_eq!(p["project"]["brand"]["brandId"], "default");
}

#[tokio::test]
async fn discounts_units_and_invoice_details() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    set_business_name(&w).await;
    let pid = project(&w, "Discounted").await;
    let hours = call_tool(
        &w.f,
        t,
        "create_billable_item",
        json!({"projectId": pid, "date": "2026-09-01", "description": "Labour",
               "quantity": "2.5", "unit": "hrs", "unitPriceCents": 10_000}),
    )
    .await
    .unwrap()["item"]
        .clone();
    assert_eq!(hours["unit"], "hrs");
    assert_eq!(hours["kind"], "CHARGE");
    let discount = call_tool(
        &w.f,
        t,
        "create_billable_item",
        json!({"projectId": pid, "date": "2026-09-01", "description": "Loyalty discount",
               "kind": "DISCOUNT", "quantity": "1", "unitPriceCents": 5_000}),
    )
    .await
    .unwrap()["item"]
        .clone();
    assert_eq!(discount["amountCents"], -5_000);
    // A discount names its own amount, and has no unit.
    assert!(
        call_tool(
            &w.f,
            t,
            "create_billable_item",
            json!({"projectId": pid, "date": "2026-09-01", "description": "x",
                   "kind": "DISCOUNT", "quantity": "1", "unitPriceCents": 100, "unit": "hrs"}),
        )
        .await
        .is_err()
    );

    let inv = call_tool(
        &w.f,
        t,
        "create_invoice",
        json!({"projectId": pid, "itemIds": [id(&hours), id(&discount)],
               "reference": "PO 777", "notes": "Thank you"}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(inv["reference"], "PO 777");
    assert_eq!(inv["ownReference"], "PO 777");
    assert_eq!(inv["notes"], "Thank you");
    assert_eq!(inv["subtotalCents"], 20_000);
    assert_eq!(inv["gstCents"], 2_000);
    assert!(inv["totalsProblem"].is_null());
    let discount_line = inv["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["discount"] == true)
        .unwrap()
        .clone();
    assert_eq!(discount_line["amountCents"], -5_000);

    // Clearing the details falls back to the project's reference.
    let updated = call_tool(
        &w.f,
        t,
        "update_invoice_details",
        json!({"invoiceId": id(&inv), "notes": "Paid by card"}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(updated["reference"], "PO-1");
    assert!(updated["ownReference"].is_null());
    assert_eq!(updated["notes"], "Paid by card");

    // A discount bigger than the charges can't be finalized.
    let big = call_tool(
        &w.f,
        t,
        "create_billable_item",
        json!({"projectId": pid, "date": "2026-09-02", "description": "Write-off",
               "kind": "DISCOUNT", "quantity": "1", "unitPriceCents": 50_000}),
    )
    .await
    .unwrap()["item"]
        .clone();
    let added = call_tool(
        &w.f,
        t,
        "add_invoice_items",
        json!({"invoiceId": id(&inv), "itemIds": [id(&big)]}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert!(added["totalsProblem"].is_string());
    let refused = call_tool(
        &w.f,
        t,
        "finalize_invoice",
        json!({"invoiceId": id(&inv), "issueDate": "2026-09-03"}),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("discounts"), "{refused}");
    call_tool(
        &w.f,
        t,
        "remove_invoice_items",
        json!({"invoiceId": id(&inv), "itemIds": [id(&big)]}),
    )
    .await
    .unwrap();
    let fin = call_tool(
        &w.f,
        t,
        "finalize_invoice",
        json!({"invoiceId": id(&inv), "issueDate": "2026-09-03"}),
    )
    .await
    .unwrap()["invoice"]
        .clone();
    assert_eq!(fin["totalCents"], 22_000);
    assert_eq!(fin["notes"], "Paid by card");
    // Details are frozen with the rest.
    assert!(
        call_tool(
            &w.f,
            t,
            "update_invoice_details",
            json!({"invoiceId": id(&inv), "notes": "Changed"}),
        )
        .await
        .is_err()
    );
    // A full credit carries the discount across and nets to the total.
    let note = call_tool(
        &w.f,
        t,
        "issue_credit_note",
        json!({"invoiceId": id(&inv), "issueDate": "2026-09-04", "reason": "Cancelled"}),
    )
    .await
    .unwrap()["creditNote"]
        .clone();
    assert_eq!(note["totalCents"], 22_000);
}

/// Taking a wrong-typed argument for one left out would credit a whole
/// invoice, mail the wrong person or forget a payment.
#[tokio::test]
async fn an_argument_of_the_wrong_type_is_refused_and_changes_nothing() {
    let Some(w) = world().await else { return };
    let t = &w.member_token;
    set_business_name(&w).await;
    let client_id = client(&w, json!({"email": "accounts@acme.example.com"})).await;
    let project = json!({"instanceId": w.instance, "name": "Fitout", "clientId": client_id});
    let project = call_tool(&w.f, t, "create_project", project).await.unwrap();
    let it = item(&w, &id(&project["project"]), json!("1"), 10_000).await;
    let draft = json!({"projectId": id(&project["project"]), "itemIds": [id(&it)]});
    let draft = call_tool(&w.f, t, "create_invoice", draft).await.unwrap();
    let invoice = id(&draft["invoice"]);
    let finalize = json!({"invoiceId": invoice, "issueDate": "2026-09-01"});
    call_tool(&w.f, t, "finalize_invoice", finalize)
        .await
        .unwrap();
    let pay = json!({"invoiceId": invoice, "date": "2026-09-05", "amountCents": 1_000});
    call_tool(&w.f, t, "record_invoice_payment", pay)
        .await
        .unwrap();
    let stored = || async {
        call_tool(&w.f, t, "get_invoice", json!({"invoiceId": invoice}))
            .await
            .unwrap()
    };
    let before = stored().await;

    let credit = |lines: Value| {
        json!({"invoiceId": invoice, "issueDate": "2026-09-06", "reason": "Discount",
               "lines": lines})
    };
    let line = json!({"description": "Discount", "amountCents": 100});
    for (tool, args, refusal) in [
        ("issue_credit_note", credit(line), "lines"),
        ("issue_credit_note", credit(json!([5])), "lines[0]"),
        (
            "send_invoice",
            json!({"invoiceId": invoice, "to": "boss@acme.example.com"}),
            "\"to\" is the wrong type",
        ),
        (
            "send_invoice",
            json!({"invoiceId": invoice, "to": ["boss@acme.example.com", 5]}),
            "\"to[1]\" is the wrong type",
        ),
        (
            "set_invoice_paid",
            json!({"invoiceId": invoice, "paidDate": 20260905}),
            "\"paidDate\" is the wrong type",
        ),
        (
            "list_invoices",
            json!({"instanceId": w.instance, "projectId": 5}),
            "\"projectId\" is the wrong type",
        ),
    ] {
        let refused = call_tool(&w.f, t, tool, args).await.expect_err(tool);
        assert!(refused.contains(refusal), "{tool}: {refused}");
    }
    assert_eq!(stored().await, before);
    assert!(w.f.app.mail.sent_raw().is_empty());

    // `null` is still left out, which here is how payments are removed.
    let unpaid = json!({"invoiceId": invoice, "paidDate": null, "bogus": 1});
    let unpaid = call_tool(&w.f, t, "set_invoice_paid", unpaid)
        .await
        .unwrap();
    assert_eq!(unpaid["invoice"]["balanceCents"], 11_000);
}
