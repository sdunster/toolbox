//! MCP tools for support tickets, and for the people they are assigned to.
//!
//! Each tool calls `support::service` (or `account::service`) directly (see
//! [`super::typed`]), as the connection's own user, so ticket authorization is
//! exactly the site's: a ticket in an instance you don't belong to is not
//! found, identically to a nonexistent id, and a superuser without a
//! membership sees no tickets at all. Nothing here reimplements a check, and
//! nothing here knows GraphQL (`crate::layering` checks).
//!
//! **Which of these send email?** Exactly what the same action on the site
//! sends (see CLAUDE.md's "Outbound mail" house rule) — the tool descriptions
//! say so, because an AI client should know before it acts:
//!   - `reply_to_ticket` emails the requesters and CCs, always;
//!   - `open_ticket` emails whoever it is told to, always;
//!   - `set_ticket_status` emails them a brief notice on a close or a reopen
//!     (not on a delete, nor when `quiet` is set);
//!   - notes, assignment and recipient edits send no customer mail.
//!
//! Staff notifications (`staff_notify`) fire exactly as they do for the same
//! action taken in the web app, with the MCP caller as the actor.
//!
//! **Not exposed:** attachments (an MCP client has no way to upload one, and
//! a download is a presigned link — filenames and sizes are listed so a client
//! can tell an attachment exists, but the content stays in the web app), the raw
//! HTML body (plain text only), and hard-to-undo admin functions.
//!
//! **A new tool** is an entry in [`tools`], a struct of arguments and a
//! function; `tests/mcp_tickets_access_dynamodb_local.rs` needs a line saying
//! how to call it.

use anyhow::{Result, bail};
use futures_util::future::try_join;
use serde::Serialize;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::account::service::{instances, members};
use crate::db;
use crate::page::PageRequest;
use crate::support::service::tickets::{self, ListTicketsInput, OpenTicketInput};

use super::args::{Choice, Flat, OrDefault, Paging, choice_args, choices, tool_args};
use super::typed::{Tool, ToolApp, listing, listing_schema, split_page, wrap};

/// Every ticket tool, in the order `tools/list` gives them.
pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_tickets",
            "List tickets",
            "List tickets in a support instance you are a member of, newest \
             activity first. Defaults to OPEN. Use `assignedToMe` for your own queue, or \
             `assignedTo` with another member's user id. Results are paged: pass the \
             returned `endCursor` as `after` for the next page. DELETED is owner-only. \
             Get `instanceId` from `whoami` (only instances of kind SUPPORT have tickets).",
            list_tickets,
        )
        .returns(|| listing_schema("tickets", ticket_schema())),
        Tool::read(
            "search_tickets",
            "Search tickets",
            "Find tickets in a support instance by ticket number (42, #42 or \
             [#acme-42]), subject, or requester/CC email address. Every word must match, in \
             any order, ignoring case; part of a word or address is enough. The text of \
             messages is NOT searched, so no match doesn't mean nobody wrote about it. \
             Searches open and closed tickets unless `status` says otherwise; DELETED is \
             owner-only. Returns at most 100 tickets, newest activity first; `matchCount` \
             counts them all. If `complete` is false the instance has more tickets than one \
             search reads and only the `searchedCount` most recently active were searched: \
             tell the user.",
            search_tickets,
        )
        .returns(search_schema),
        Tool::read(
            "get_ticket",
            "Get ticket",
            "Fetch one ticket with its whole conversation, oldest message first \
             (customer emails, agent replies, internal notes and system notices — each \
             labelled by `kind`). Returns an error if the ticket doesn't exist or you \
             aren't a member of its instance (the two are indistinguishable).",
            get_ticket,
        )
        .returns(thread_schema),
        Tool::write(
            "reply_to_ticket",
            "Reply to ticket",
            "Send a reply on a ticket. **This emails the ticket's requesters and \
             CCs** with your message as written, so it is customer-facing and cannot be \
             unsent — use `add_internal_note` for anything internal. Plain text. Fails, \
             without recording anything as delivered, if the email can't be sent. \
             Addresses in `get_ticket`'s `undeliverableEmails` are skipped; if that \
             leaves nobody, it fails without sending.",
            reply_to_ticket,
        )
        .returns(|| wrap("message", message_schema()))
        .destructive(false)
        .open_world(true),
        Tool::write(
            "open_ticket",
            "Open ticket by emailing someone",
            "Email someone who hasn't written in, and open a ticket their replies \
             go into, assigned to you. **This sends a customer-facing email** from the \
             instance's support address with your message as written, and cannot be unsent: \
             use it only when the user has asked for this email, and have them approve the \
             recipients and wording. Everyone in `to` and `cc` (at most 20) sees each other and \
             shares the one ticket. Plain text; the instance's signature is added. To answer \
             an existing ticket use `reply_to_ticket`. Each call opens another ticket, so \
             don't repeat one: if `emailSent` is false the ticket is open but the email didn't \
             go, so send it again with `reply_to_ticket`.",
            open_ticket,
        )
        .returns(|| {
            json!({
                "type": "object",
                "properties": { "ticket": ticket_schema(), "emailSent": { "type": "boolean" } },
                "required": ["ticket", "emailSent"],
            })
        })
        .short_title("Open ticket")
        .destructive(false)
        .open_world(true),
        Tool::write(
            "add_internal_note",
            "Add internal note",
            "Add an internal note to a ticket. Notes are visible to members of the \
             instance only — never emailed to, or shown to, the customer.",
            add_internal_note,
        )
        .returns(|| wrap("message", message_schema())),
        Tool::write(
            "set_ticket_status",
            "Set ticket status",
            "Close, reopen or delete a ticket. **Closing or reopening emails the \
             requesters and CCs a brief notice**; deleting (a soft delete, spam cleanup) \
             sends nothing, and restoring a deleted ticket to OPEN counts as a reopen. \
             Pass `quiet: true` to close (or reopen) without emailing the customer. \
             Setting the status a ticket already has changes nothing.",
            set_ticket_status,
        )
        .returns(|| wrap("ticket", ticket_schema()))
        .idempotent(true)
        .open_world(true),
        Tool::write(
            "assign_ticket",
            "Assign ticket",
            "Assign a ticket to a member of its instance, or unassign it by \
             omitting `userId`. Sends no customer email; the new (and any previous) \
             assignee may get a staff notification per their settings. To assign to \
             yourself, use your own id from `whoami`; `list_instance_members` finds \
             your colleagues.",
            assign_ticket,
        )
        .returns(|| wrap("ticket", ticket_schema()))
        .idempotent(true),
        Tool::write(
            "update_ticket_recipients",
            "Add or remove a ticket requester or CC",
            "Add or remove one email address on a ticket's requester list or CC \
             list. Requesters and CCs receive every future reply, so double-check the \
             address. A ticket must keep at least one requester. Sends no email itself.",
            update_recipients,
        )
        .returns(|| wrap("ticket", ticket_schema()))
        .short_title("Update ticket recipients")
        .idempotent(true),
        Tool::read(
            "list_instance_members",
            "List instance members",
            "List the members of an instance you belong to (id, email, name, \
             role) — for finding a user id to assign a ticket to. Any member, owner or \
             agent, can list their own instance's members.",
            list_instance_members,
        )
        .returns(members_schema),
    ]
}

// ── Arguments ───────────────────────────────────────────────────────────────

/// Which tickets to look at.
#[derive(Clone, Copy, Debug, Default)]
enum StatusFilter {
    #[default]
    Open,
    Closed,
    All,
    Deleted,
}

impl StatusFilter {
    /// What a search looks at unless told otherwise.
    const SEARCHED: Self = Self::All;

    /// The status to find; `None` for every ticket that isn't deleted.
    fn status(self) -> Option<db::TicketStatus> {
        match self {
            Self::Open => Some(db::TicketStatus::Open),
            Self::Closed => Some(db::TicketStatus::Closed),
            Self::All => None,
            Self::Deleted => Some(db::TicketStatus::Deleted),
        }
    }
}

choices! {
    StatusFilter { Open => "OPEN", Closed => "CLOSED", All => "ALL", Deleted => "DELETED" }
    db::TicketStatus { Open => "OPEN", Closed => "CLOSED", Deleted => "DELETED" }
}

#[derive(Clone, Copy, Debug)]
enum RecipientList {
    Requester,
    Cc,
}

#[derive(Clone, Copy, Debug)]
enum RecipientAction {
    Add,
    Remove,
}

/// Said of either being wrong, as it takes both to say what to do.
const RECIPIENT_REFUSAL: &str = "`list` must be REQUESTER or CC and `action` ADD or REMOVE";

impl Choice for RecipientList {
    const ALL: &'static [Self] = &[Self::Requester, Self::Cc];
    fn name(self) -> String {
        match self {
            Self::Requester => "REQUESTER".to_string(),
            Self::Cc => "CC".to_string(),
        }
    }
    fn refusal(_: &str, _: &str) -> String {
        RECIPIENT_REFUSAL.to_string()
    }
}

impl Choice for RecipientAction {
    const ALL: &'static [Self] = &[Self::Add, Self::Remove];
    fn name(self) -> String {
        match self {
            Self::Add => "ADD".to_string(),
            Self::Remove => "REMOVE".to_string(),
        }
    }
    fn refusal(_: &str, _: &str) -> String {
        RECIPIENT_REFUSAL.to_string()
    }
}

choice_args!(RecipientList, RecipientAction);

tool_args! {
    struct ListTickets {
        instance_id: String,
        status: OrDefault<StatusFilter>,
        assigned_to_me: Option<bool> = "Only tickets assigned to you.",
        assigned_to: Option<String> = "Only tickets assigned to this user id. Ignored if assignedToMe is true.",
        paging: Flat<Paging>,
    }

    struct SearchTickets {
        instance_id: String,
        query: String = "At most 10 words.",
        status: Option<StatusFilter> => { "default": StatusFilter::SEARCHED.name() },
    }

    struct GetTicket {
        ticket_id: String = "The ticket's id (not its number).",
    }

    struct Reply {
        ticket_id: String,
        body: String = "The reply, plain text.",
    }

    struct Open {
        instance_id: String,
        to: Vec<String> = "Email addresses: the ticket's requesters.",
        cc: Option<Vec<String>>,
        subject: String,
        body: String = "The email, plain text.",
    }

    struct Note {
        ticket_id: String,
        body: String,
    }

    struct SetStatus {
        ticket_id: String,
        status: db::TicketStatus,
        quiet: Option<bool> = "Don't email the requesters/CCs about this change. Default false.",
    }

    struct Assign {
        ticket_id: String,
        user_id: Option<String> = "Omit to unassign.",
    }

    struct UpdateRecipients {
        ticket_id: String,
        list: RecipientList,
        action: RecipientAction,
        email: String,
    }

    struct ListMembers {
        instance_id: String,
    }
}

// ── What each does ──────────────────────────────────────────────────────────

async fn list_tickets(app: &impl ToolApp, who: Actor<'_>, args: ListTickets) -> Result<Value> {
    let assigned_to = if args.assigned_to_me == Some(true) {
        Some(who.require_user()?.id.to_string())
    } else {
        args.assigned_to
    };
    let input = ListTicketsInput {
        status: args.status.0.status(),
        assigned_to,
        page: PageRequest::from(args.paging.0).into(),
    };
    let (rows, end) = split_page(tickets::list(app, who, &args.instance_id, input).await?);
    Ok(listing("tickets", views(&rows), end))
}

async fn search_tickets(app: &impl ToolApp, who: Actor<'_>, args: SearchTickets) -> Result<Value> {
    let status = args.status.unwrap_or(StatusFilter::SEARCHED).status();
    let found = tickets::search(app, who, &args.instance_id, &args.query, status).await?;
    Ok(json!({
        "tickets": views(&found.tickets),
        "matchCount": found.match_count,
        "searchedCount": found.searched_count,
        "complete": found.complete,
    }))
}

async fn get_ticket(app: &impl ToolApp, who: Actor<'_>, args: GetTicket) -> Result<Value> {
    // Missing and not the caller's to see, alike.
    let Some(ticket) = tickets::get(app, who, &args.ticket_id).await? else {
        bail!("Ticket not found (or you are not a member of its instance)");
    };
    let (undeliverable, messages) = try_join(
        tickets::undeliverable_emails(app, who, &ticket),
        tickets::messages(app, who, &ticket),
    )
    .await?;
    let ticket = TicketDetail {
        ticket: TicketView::from(&ticket),
        undeliverable_emails: undeliverable.iter().map(Undeliverable::from).collect(),
    };
    let messages: Vec<_> = messages.iter().map(MessageView::from).collect();
    Ok(json!({ "ticket": ticket, "messages": messages }))
}

async fn reply_to_ticket(app: &impl ToolApp, who: Writer<'_>, args: Reply) -> Result<Value> {
    let message = tickets::reply(app, who, &args.ticket_id, &args.body, &[]).await?;
    Ok(json!({ "message": MessageView::from(&message) }))
}

async fn open_ticket(app: &impl ToolApp, who: Writer<'_>, args: Open) -> Result<Value> {
    let input = OpenTicketInput {
        to: args.to,
        cc: args.cc.unwrap_or_default(),
        subject: args.subject,
        body: args.body,
        attachment_keys: Vec::new(),
    };
    let opened = tickets::open(app, who, &args.instance_id, input).await?;
    Ok(json!({
        "ticket": TicketView::from(&opened.ticket),
        "emailSent": opened.email_sent,
    }))
}

async fn add_internal_note(app: &impl ToolApp, who: Writer<'_>, args: Note) -> Result<Value> {
    let message = tickets::add_note(app, who, &args.ticket_id, &args.body).await?;
    Ok(json!({ "message": MessageView::from(&message) }))
}

async fn set_ticket_status(app: &impl ToolApp, who: Writer<'_>, args: SetStatus) -> Result<Value> {
    let quiet = args.quiet.unwrap_or(false);
    let ticket = tickets::set_status(app, who, &args.ticket_id, args.status, quiet).await?;
    Ok(json!({ "ticket": TicketView::from(&ticket) }))
}

async fn assign_ticket(app: &impl ToolApp, who: Writer<'_>, args: Assign) -> Result<Value> {
    let ticket = tickets::assign(app, who, &args.ticket_id, args.user_id.as_deref()).await?;
    Ok(json!({ "ticket": TicketView::from(&ticket) }))
}

async fn update_recipients(
    app: &impl ToolApp,
    who: Writer<'_>,
    args: UpdateRecipients,
) -> Result<Value> {
    use {RecipientAction::*, RecipientList::*};
    let (id, email) = (args.ticket_id.as_str(), args.email.as_str());
    let ticket = match (args.list, args.action) {
        (Requester, Add) => tickets::add_requester(app, who, id, email).await?,
        (Requester, Remove) => tickets::remove_requester(app, who, id, email).await?,
        (Cc, Add) => tickets::add_cc(app, who, id, email).await?,
        (Cc, Remove) => tickets::remove_cc(app, who, id, email).await?,
    };
    Ok(json!({ "ticket": TicketView::from(&ticket) }))
}

/// Only for an instance the caller belongs to: `members::list` alone would let
/// a superuser see any instance's.
async fn list_instance_members(
    app: &impl ToolApp,
    who: Actor<'_>,
    args: ListMembers,
) -> Result<Value> {
    let Some(instance) = instances::by_id(app, who, &args.instance_id).await? else {
        bail!("Instance not found (or you are not a member of it)");
    };
    let members = members::list(app, who, &instance.id).await?;
    let members: Vec<_> = members.iter().map(MemberView::from).collect();
    Ok(json!({ "members": members }))
}

// ── What they return ────────────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TicketView<'a> {
    id: &'a str,
    instance_id: &'a str,
    number: u64,
    subject: &'a str,
    status: String,
    requester_emails: &'a [String],
    cc_emails: &'a [String],
    assignee_user_id: Option<&'a str>,
    created_at: u64,
    updated_at: u64,
    last_activity_at: u64,
    has_attachments: bool,
}

impl<'a> From<&'a db::Ticket> for TicketView<'a> {
    fn from(t: &'a db::Ticket) -> Self {
        Self {
            id: &t.id,
            instance_id: &t.instance_id,
            number: t.number,
            subject: &t.subject,
            status: t.status.name(),
            requester_emails: &t.requester_emails,
            cc_emails: &t.cc_emails,
            assignee_user_id: t.assignee_user_id.as_deref(),
            created_at: t.created_at,
            updated_at: t.updated_at,
            last_activity_at: t.last_activity_at,
            has_attachments: t.has_attachments,
        }
    }
}

fn views(rows: &[db::Ticket]) -> Vec<TicketView<'_>> {
    rows.iter().map(TicketView::from).collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TicketDetail<'a> {
    #[serde(flatten)]
    ticket: TicketView<'a>,
    undeliverable_emails: Vec<Undeliverable<'a>>,
}

#[derive(Serialize)]
struct Undeliverable<'a> {
    email: &'a str,
    reason: String,
}

impl<'a> From<&'a db::EmailSuppression> for Undeliverable<'a> {
    fn from(s: &'a db::EmailSuppression) -> Self {
        Self {
            email: &s.email,
            reason: s.reason.as_str().to_ascii_uppercase(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MessageView<'a> {
    id: &'a str,
    kind: String,
    author_user_id: Option<&'a str>,
    from_email: Option<&'a str>,
    to_emails: &'a [String],
    cc_emails: &'a [String],
    body_text: Option<&'a str>,
    created_at: u64,
    attachments: Vec<AttachmentView<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachmentView<'a> {
    filename: &'a str,
    content_type: &'a str,
    size: u64,
}

impl<'a> From<&'a db::TicketMessage> for MessageView<'a> {
    fn from(m: &'a db::TicketMessage) -> Self {
        let attachments = m.attachments.iter().map(|a| AttachmentView {
            filename: &a.filename,
            content_type: &a.content_type,
            size: a.size,
        });
        Self {
            id: &m.id,
            kind: m.kind.as_str().to_ascii_uppercase(),
            author_user_id: m.author_user_id.as_deref(),
            from_email: m.from_email.as_deref(),
            to_emails: &m.to_emails,
            cc_emails: &m.cc_emails,
            body_text: m.body_text.as_deref(),
            created_at: m.created_at,
            attachments: attachments.collect(),
        }
    }
}

/// A colleague: who they are, and never what else they belong to.
#[derive(Serialize)]
struct MemberView<'a> {
    role: String,
    user: MemberUser<'a>,
}

#[derive(Serialize)]
struct MemberUser<'a> {
    id: &'a str,
    email: &'a str,
    name: &'a str,
}

impl<'a> From<&'a members::Member> for MemberView<'a> {
    fn from(m: &'a members::Member) -> Self {
        Self {
            role: m.role.as_str().to_ascii_uppercase(),
            user: MemberUser {
                id: &m.user.id,
                email: &m.user.email,
                name: &m.user.name,
            },
        }
    }
}

fn ticket_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "instanceId": { "type": "string" },
            "number": { "type": "integer", "description": "The per-instance ticket number shown to people, e.g. 42 in [#acme-42]." },
            "subject": { "type": "string" },
            "status": db::TicketStatus::choice_schema(),
            "requesterEmails": { "type": "array", "items": { "type": "string" } },
            "ccEmails": { "type": "array", "items": { "type": "string" } },
            "assigneeUserId": { "type": ["string", "null"] },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "updatedAt": { "type": "integer", "description": "Unix seconds." },
            "lastActivityAt": { "type": "integer", "description": "Unix seconds." },
            "hasAttachments": { "type": "boolean" },
        },
    })
}

/// `get_ticket`'s ticket: [`ticket_schema`] plus `undeliverableEmails`, which
/// list tools leave out (it's a lookup per ticket).
fn ticket_detail_schema() -> Value {
    let mut schema = ticket_schema();
    schema["properties"]["undeliverableEmails"] = json!({
        "type": "array",
        "description": "Requesters/CCs Toolbox will not email because a past message to them \
            bounced permanently (HARD_BOUNCE) or they marked it as spam (COMPLAINT). Replies \
            and notices skip them; ask the customer for another address instead.",
        "items": {
            "type": "object",
            "properties": {
                "email": { "type": "string" },
                "reason": { "type": "string", "enum": ["HARD_BOUNCE", "COMPLAINT"] },
            },
        },
    });
    schema
}

fn message_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "kind": {
                "type": "string",
                "enum": ["INBOUND", "REPLY", "NOTE", "SYSTEM"],
                "description": "INBOUND: a customer's email. REPLY: an agent's reply, emailed to the customer. NOTE: internal, never shown to the customer. SYSTEM: an automatic notice.",
            },
            "authorUserId": { "type": ["string", "null"] },
            "fromEmail": { "type": ["string", "null"] },
            "toEmails": { "type": "array", "items": { "type": "string" } },
            "ccEmails": { "type": "array", "items": { "type": "string" } },
            "bodyText": { "type": ["string", "null"] },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "attachments": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "filename": { "type": "string" },
                        "contentType": { "type": "string" },
                        "size": { "type": "integer" },
                    },
                },
            },
        },
    })
}

fn search_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "tickets": { "type": "array", "items": ticket_schema() },
            "matchCount": { "type": "integer" },
            "searchedCount": { "type": "integer" },
            "complete": { "type": "boolean" },
        },
        "required": ["tickets", "matchCount", "searchedCount", "complete"],
    })
}

fn thread_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ticket": ticket_detail_schema(),
            "messages": { "type": "array", "items": message_schema() },
        },
        "required": ["ticket", "messages"],
    })
}

fn members_schema() -> Value {
    let user = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "email": { "type": "string" },
            "name": { "type": "string" },
        },
    });
    let member = json!({
        "type": "object",
        "properties": {
            "role": { "type": "string", "enum": ["OWNER", "AGENT"] },
            "user": user,
        },
    });
    wrap("members", json!({ "type": "array", "items": member }))
}
