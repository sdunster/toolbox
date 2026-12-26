//! Who may use the MCP ticket tools (and `whoami`), for **every one of them**, against
//! **DynamoDB Local** through `mcp::handle_post` with real `mtoa_` tokens. The
//! tools call `support::service` themselves, so nothing else stands between a
//! connection and the tickets, or the customers it could email:
//!
//!   - a read-only connection can use exactly the tools annotated
//!     `readOnlyHint`, and every other refuses it with nothing written and
//!     nobody emailed, customer or staff;
//!   - someone in another instance, a superuser without a membership and a
//!     connection limited to another instance are refused by every tool, which
//!     answers for a ticket they can't see as for one that isn't there;
//!   - a finance or household instance has no tickets to find;
//!   - a colleague is a name and an address, never their other instances.
//!
//! A new ticket tool needs an entry in [`arguments`]; the tests fail without.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_tickets_access_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::access::{self, Family};
use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db;
use toolbox::db::prelude::*;

/// A support instance with one ticket, its owner, and a colleague who belongs
/// to another instance too and hears of everything.
struct World {
    f: Fixture,
    instance: String,
    elsewhere: String,
    owner: String,
    colleague: String,
    ticket: String,
}

async fn world() -> Option<World> {
    let f = fixture(&local_db_prefix().await?).await;
    let (instance, _) = make_instance(&f, "mcp-tix-access", db::InstanceKind::Support).await;
    let (elsewhere, _) = make_instance(&f, "mcp-elsewhere", db::InstanceKind::Support).await;
    let owner = make_user(&f, "mcp-access-owner", false).await;
    let colleague = make_user(&f, "mcp-access-colleague", false).await;
    add_member(&f, &owner, &instance, true).await;
    add_member(&f, &owner, &elsewhere, true).await;
    add_member(&f, &colleague, &instance, false).await;
    add_member(&f, &colleague, &elsewhere, false).await;
    let requesters = [unique_email("customer")];
    let ticket = f
        .db()
        .create_ticket(&instance, 1, "Printer on fire", &requesters, &[])
        .await
        .unwrap()
        .id;
    Some(World {
        f,
        instance,
        elsewhere,
        owner,
        colleague,
        ticket,
    })
}

/// Arguments `tool` would accept from the owner; one that writes would then
/// store something, and all but the recipients' would email somebody.
fn arguments(w: &World, tool: &str) -> Value {
    let ticket = &w.ticket;
    match tool {
        "whoami" => json!({}),
        "list_tickets" | "list_instance_members" => json!({ "instanceId": w.instance }),
        "search_tickets" => json!({ "instanceId": w.instance, "query": "printer" }),
        "get_ticket" => json!({ "ticketId": ticket }),
        "reply_to_ticket" | "add_internal_note" => json!({ "ticketId": ticket, "body": "Hello" }),
        "open_ticket" => json!({
            "instanceId": w.instance, "to": ["new@example.com"], "subject": "Hi", "body": "Hello",
        }),
        "set_ticket_status" => json!({ "ticketId": ticket, "status": "CLOSED" }),
        "assign_ticket" => json!({ "ticketId": ticket, "userId": w.colleague }),
        "update_ticket_recipients" => json!({
            "ticketId": ticket, "list": "CC", "action": "ADD", "email": "cc@example.com",
        }),
        _ => panic!("say how to call {tool}"),
    }
}

fn family<'a>(w: &'a World, arguments: &'a dyn Fn(&str) -> Value) -> Family<'a> {
    let tools = access::ticket_tools();
    assert_eq!(tools.len(), 11);
    Family {
        f: &w.f,
        tools,
        arguments,
    }
}

/// The instance's tickets and the ticket's messages as stored, and how much mail
/// has been sent.
async fn stored(w: &World) -> (String, String, usize) {
    let db = w.f.db();
    let mail = &w.f.app.mail;
    let page = db::ListTicketsPage {
        after: None,
        before: None,
        limit: 10,
        descending: true,
    };
    let tickets = db
        .list_tickets(&w.instance, db::TicketListFilter::Visible, page)
        .await
        .unwrap();
    (
        format!("{tickets:?}"),
        format!("{:?}", db.list_ticket_messages(&w.ticket).await.unwrap()),
        mail.sent().len() + mail.sent_raw().len(),
    )
}

#[tokio::test]
async fn a_read_only_connection_can_use_exactly_the_tools_that_read() {
    let Some(w) = world().await else { return };
    let token = limited_access_token_for(&w.f, &w.owner, None, true).await;
    let arguments = |tool: &str| arguments(&w, tool);
    let family = family(&w, &arguments);
    let before = stored(&w).await;
    assert_eq!(before.2, 0);
    family.writes_are_refused_as_read_only(&token).await;
    family.reads_work_read_only(&token).await;
    assert_eq!(stored(&w).await, before);

    // The same calls on a connection that may write do all of that.
    let token = access_token_for(&w.f, &w.owner).await;
    let mut now = before;
    for (tool, _) in family.tools.iter().filter(|(_, reads)| !reads) {
        let result = call_tool(&w.f, &token, tool, arguments(tool)).await;
        assert!(result.is_ok(), "{tool}: {result:?}");
        let after = stored(&w).await;
        assert_ne!((&after.0, &after.1), (&now.0, &now.1), "{tool}");
        let silent = tool == "update_ticket_recipients";
        assert_eq!(after.2 == now.2, silent, "{tool}");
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
            "a connection limited to another instance",
            limited_access_token_for(&w.f, &w.owner, elsewhere, false).await,
        ),
    ];
    let arguments = |tool: &str| arguments(&w, tool);
    let family = family(&w, &arguments);
    let before = stored(&w).await;
    for (who, token) in &callers {
        family.is_refused_like_a_missing_record(who, token).await;
        // Who they are is all they learn: not that this instance exists.
        let me = call_tool(&w.f, token, "whoami", json!({})).await.unwrap();
        assert!(!me.to_string().contains(&w.instance), "{who}: {me}");
    }
    assert_eq!(stored(&w).await, before);
}

#[tokio::test]
async fn an_instance_of_another_kind_has_no_tickets() {
    let Some(w) = world().await else { return };
    let token = access_token_for(&w.f, &w.owner).await;
    for kind in [db::InstanceKind::Finance, db::InstanceKind::Household] {
        let (instance, _) = make_instance(&w.f, "mcp-kind", kind).await;
        add_member(&w.f, &w.owner, &instance, true).await;
        for tool in ["list_tickets", "search_tickets"] {
            let mut args = arguments(&w, tool);
            args["instanceId"] = json!(instance);
            let found = call_tool(&w.f, &token, tool, args).await.unwrap();
            assert_eq!(found["tickets"], json!([]), "{tool}, {kind:?}");
        }
    }
}

#[tokio::test]
async fn a_colleagues_other_instances_are_not_shown() {
    let Some(w) = world().await else { return };
    let token = access_token_for(&w.f, &w.owner).await;
    let assign = arguments(&w, "assign_ticket");
    call_tool(&w.f, &token, "assign_ticket", assign)
        .await
        .unwrap();
    for (tool, _) in access::ticket_tools() {
        // `whoami` is about the caller, who is in both.
        if ["reply_to_ticket", "set_ticket_status", "whoami"].contains(&tool.as_str()) {
            continue;
        }
        let shown = call_tool(&w.f, &token, &tool, arguments(&w, &tool)).await;
        assert!(!shown.unwrap().to_string().contains(&w.elsewhere), "{tool}");
    }
    let args = arguments(&w, "list_instance_members");
    let members = call_tool(&w.f, &token, "list_instance_members", args)
        .await
        .unwrap();
    for member in members["members"].as_array().unwrap() {
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(member), ["role", "user"]);
        assert_eq!(keys(&member["user"]), ["email", "id", "name"]);
    }
}
