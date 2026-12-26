//! Tickets: finding and reading them, and everything done to one.
//!
//! An operation on one ticket takes only its id. Which instance it belongs to
//! is a fact of the record ([`require_ticket_member`]), never something the
//! caller asserts.

use anyhow::{Context as _, Result, anyhow};

use tracing::warn;

use super::{notices, one, require_text, support_instance};
use crate::access::{Actor, Requester, Writer};
use crate::app::{App, HasDb, HasMail, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::inbound::attachments;
use crate::mail::Handler as _;
use crate::outbound::{self, OutgoingFile};
use crate::page::{Page, TwoWayPageRequest, fetch_limit, pagination_args};
use crate::recipients::{normalize_ticket_email, normalize_verified_recipients};
use crate::staff_notify::{self, Performer, StaffEvent};
use crate::storage::Handler as _;
use crate::suppression;
use crate::ticket_search::{self, TicketSearch};

/// Default/max page size for [`list`]: a small default so a queue page stays
/// cheap, and a max so no caller can force an unbounded read.
const DEFAULT_PAGE_SIZE: usize = 25;
const MAX_PAGE_SIZE: usize = 100;

/// What [`list`] is narrowed to, and which page of it.
#[derive(Clone, Debug, Default)]
pub struct ListTicketsInput {
    /// `None` is every ticket that isn't deleted. `Deleted` is for owners.
    pub status: Option<db::TicketStatus>,
    /// Only tickets assigned to this user.
    pub assigned_to: Option<String>,
    pub page: TwoWayPageRequest,
}

/// [`search`]'s answer, and how far it can be trusted.
#[derive(Clone, Debug)]
pub struct SearchResult {
    /// The matches, newest activity first, at most
    /// [`ticket_search::MAX_RESULTS`].
    pub tickets: Vec<db::Ticket>,
    /// How many matched, including any past those returned.
    pub match_count: usize,
    pub searched_count: usize,
    /// Whether that was every ticket there is.
    pub complete: bool,
}

/// A ticket to open by emailing someone ([`open`]).
#[derive(Clone, Debug, Default)]
pub struct OpenTicketInput {
    /// Who the email is to: the ticket's requesters. At least one.
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
    /// From [`create_new_ticket_attachment_upload`].
    pub attachment_keys: Vec<String>,
}

/// The ticket [`open`] opened.
#[derive(Clone, Debug)]
pub struct OpenedTicket {
    pub ticket: db::Ticket,
    /// `false` when the email couldn't be sent, though the ticket is there with
    /// what it would have said.
    pub email_sent: bool,
}

/// Where to upload an attachment: `key` is what [`reply`] takes, `upload_url`
/// a short-lived presigned PUT.
#[derive(Clone, Debug)]
pub struct AttachmentUpload {
    pub key: String,
    pub upload_url: String,
}

/// An instance's tickets, newest activity first. Members only, and deleted
/// tickets for owners only.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    input: ListTicketsInput,
) -> Result<Page<db::Ticket>> {
    who.require_member(instance_id)?;
    let user = who.require_user()?;
    if input.status == Some(db::TicketStatus::Deleted) && !user.is_owner(instance_id) {
        return Err(ApiError::forbidden("Only an owner can list deleted tickets").into());
    }
    live_instance(app, instance_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Instance", instance_id))?;

    let after = input
        .page
        .after
        .as_deref()
        .map(decode_ticket_cursor)
        .transpose()?;
    let before = input
        .page
        .before
        .as_deref()
        .map(decode_ticket_cursor)
        .transpose()?;
    let has_after = after.is_some();
    let has_before = before.is_some();
    let (page_size, is_last_mode) = pagination_args(
        input.page.first,
        input.page.last,
        DEFAULT_PAGE_SIZE,
        MAX_PAGE_SIZE,
    )?;
    let limit = fetch_limit(page_size)?;

    let filter = match input.assigned_to {
        Some(user_id) => db::TicketListFilter::AssignedTo {
            user_id,
            status: input.status,
        },
        None => list_filter(input.status),
    };

    let tickets = app
        .db()
        .list_tickets(
            instance_id,
            filter,
            db::ListTicketsPage {
                after,
                before,
                limit,
                descending: !is_last_mode,
            },
        )
        .await?;

    Ok(Page::two_way(
        tickets,
        page_size,
        is_last_mode,
        has_after,
        has_before,
        encode_ticket_cursor,
    ))
}

/// Find tickets by number, subject, or requester/CC address
/// ([`crate::ticket_search`]); message text is not searched. `status` and who
/// may ask are as for [`list`]. Reads at most
/// [`ticket_search::MAX_SEARCHED`] tickets, and says when that wasn't all of
/// them.
pub async fn search(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    query: &str,
    status: Option<db::TicketStatus>,
) -> Result<SearchResult> {
    who.require_member(instance_id)?;
    let user = who.require_user()?;
    if status == Some(db::TicketStatus::Deleted) && !user.is_owner(instance_id) {
        return Err(ApiError::forbidden("Only an owner can search deleted tickets").into());
    }
    live_instance(app, instance_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Instance", instance_id))?;
    let search = TicketSearch::parse(query).map_err(|e| anyhow!(e))?;

    let mut tickets = app
        .db()
        .list_tickets(
            instance_id,
            list_filter(status),
            db::ListTicketsPage {
                after: None,
                before: None,
                // One more than is searched, to know whether there are more.
                limit: ticket_search::MAX_SEARCHED as i32 + 1,
                descending: true,
            },
        )
        .await?;
    let complete = tickets.len() <= ticket_search::MAX_SEARCHED;
    tickets.truncate(ticket_search::MAX_SEARCHED);
    let searched_count = tickets.len();
    tickets.retain(|t| search.matches(t));
    let match_count = tickets.len();
    tickets.truncate(ticket_search::MAX_RESULTS);
    Ok(SearchResult {
        tickets,
        match_count,
        searched_count,
        complete,
    })
}

/// One ticket by id, for a member of its instance or the requester who opened
/// it. `None` for anyone else who is signed in, a superuser included, and for a
/// ticket of a deleted instance, exactly as for an id that doesn't exist.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::Ticket>> {
    who.require_authenticated()?;
    let Some(ticket) = one(app.db().get_tickets(&[id]).await?) else {
        return Ok(None);
    };
    let visible = if let Ok(user) = who.require_user() {
        user.is_member(&ticket.instance_id)
    } else if let Ok(requester) = who.require_requester() {
        opened_by(&ticket, requester)
    } else {
        false
    };
    if !visible || live_instance(app, &ticket.instance_id).await?.is_none() {
        return Ok(None);
    }
    Ok(Some(ticket))
}

/// Every message on `ticket`, oldest first. **Internal notes are left out for
/// anyone but a member of its instance**: a note must never reach the
/// requester. A caller who is neither a member nor the requester who opened it
/// is `FORBIDDEN`, not given an empty list.
pub async fn messages(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    ticket: &db::Ticket,
) -> Result<Vec<db::TicketMessage>> {
    let show_notes = if let Ok(user) = who.require_user() {
        if !user.is_member(&ticket.instance_id) {
            return Err(not_a_member().into());
        }
        true
    } else if let Ok(requester) = who.require_requester() {
        if !opened_by(ticket, requester) {
            return Err(ApiError::forbidden("Not authorized to view this ticket").into());
        }
        false
    } else {
        // Nobody, or an integration token, which only opens tickets.
        return Err(ApiError::forbidden("Must be authenticated").into());
    };
    let mut messages = app.db().list_ticket_messages(&ticket.id).await?;
    messages.retain(|m| show_notes || m.kind != db::TicketMessageKind::Note);
    Ok(messages)
}

/// Which of `ticket`'s requesters and CCs won't be mailed, because their
/// address hard-bounced or complained. Members only, `FORBIDDEN` otherwise: it
/// is for the agent deciding who to contact. A failed lookup is an empty list
/// (`suppression::find_suppressed`).
pub async fn undeliverable_emails(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    ticket: &db::Ticket,
) -> Result<Vec<db::EmailSuppression>> {
    if !who
        .require_user()
        .is_ok_and(|user| user.is_member(&ticket.instance_id))
    {
        return Err(not_a_member().into());
    }
    let emails: Vec<String> = ticket
        .requester_emails
        .iter()
        .chain(&ticket.cc_emails)
        .cloned()
        .collect();
    Ok(suppression::find_suppressed(app, &emails, "Ticket.undeliverableEmails").await)
}

/// A presigned upload for a file to attach to a reply on this ticket. The key
/// belongs to the ticket's instance, not the ticket: there is no message for it
/// to belong to yet. An upload that is never attached expires by itself.
pub async fn create_attachment_upload(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    filename: &str,
    content_type: &str,
) -> Result<AttachmentUpload> {
    let ticket = require_ticket_member(app, *who, ticket_id).await?;
    attachment_upload(app, &ticket.instance_id, filename, content_type).await
}

/// [`create_attachment_upload`], for a ticket that isn't open yet ([`open`]).
/// Members only.
pub async fn create_new_ticket_attachment_upload(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    instance_id: &str,
    filename: &str,
    content_type: &str,
) -> Result<AttachmentUpload> {
    who.require_member(instance_id)?;
    let instance = support_instance(app, instance_id).await?;
    attachment_upload(app, &instance.id, filename, content_type).await
}

async fn attachment_upload(
    app: &(impl HasStorage + Sync),
    instance_id: &str,
    filename: &str,
    content_type: &str,
) -> Result<AttachmentUpload> {
    let safe_name = attachments::sanitize_filename(Some(filename), 0);
    let key = attachments::pending_key(instance_id, &crate::dynamodb::new_id(), &safe_name);
    let upload_url = app.storage().presign_put(&key, content_type).await?;
    Ok(AttachmentUpload { key, upload_url })
}

/// **Sends email.** Write to someone who hasn't written to us: a new ticket,
/// assigned to whoever sends it, whose first message is the email. It goes from
/// the instance's own address with the ticket's `Reply-To`, exactly as a
/// [`reply`] does, so answers go into the ticket; everyone in `to` and `cc`
/// shares the one ticket. No acknowledgement follows it. Any member may.
///
/// Refused before anything is written: a bad address, more than
/// `recipients::MAX_VERIFIED_TICKET_RECIPIENTS`, one of the instance's own
/// inbound addresses, nobody who can be delivered to, attachments that aren't
/// this instance's or are too big, and an instance with no address to send from.
///
/// **A send failure doesn't fail this**: the ticket is open by then, and an error
/// would invite another try and a second ticket. `email_sent` says so instead,
/// and the message stays on the ticket without an `rfc_message_id`.
pub async fn open(
    app: &(impl App + HasDb + HasMail + HasStorage + Send + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: OpenTicketInput,
) -> Result<OpenedTicket> {
    who.require_member(instance_id)?;
    let user_id = who.require_user()?.id;
    let instance = support_instance(app, instance_id).await?;
    let subject = require_text(&input.subject, "subject")?;
    let body = require_text(&input.body, "body")?;
    let (to, cc) = normalize_verified_recipients(&input.to, &input.cc)?;

    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;
    if outbound::primary_inbound_address(&addresses).is_none() {
        return Err(ApiError::conflict(
            "This instance has no inbound address to send email from. Add one first.",
        )
        .into());
    }
    if let Some(own) = to
        .iter()
        .chain(&cc)
        .find(|email| outbound::is_own_address(&addresses, email))
    {
        return Err(anyhow!(
            "{own:?} is one of this instance's own addresses, so it can't be emailed from here"
        ));
    }
    let recipients = deliverable(app, &to, &cc, "openTicket").await?;
    let files = load_attachments(app, &instance.id, &input.attachment_keys).await?;

    let number = app.db().increment_ticket_counter(&instance.id).await?;
    let mut ticket = app
        .db()
        .create_ticket(&instance.id, number, subject, &to, &cc)
        .await?;
    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::SetStatusAndAssignee {
                instance_id: &instance.id,
                status: ticket.status,
                assignee_user_id: Some(user_id),
                now: ticket.last_activity_at,
            },
        )
        .await?;
    ticket.assignee_user_id = Some(user_id.to_string());
    ticket.has_attachments = !files.is_empty();

    let threading = outbound::Threading::default();
    let built = outbound::build_outbound_with_files(
        &instance,
        &addresses,
        &ticket,
        &recipients.to,
        &recipients.cc,
        body,
        &threading,
        &files,
    )?;
    let keys = &input.attachment_keys;
    let msg = store_reply(app, &ticket, user_id, body, &built, &threading, keys, files).await?;
    let email_sent = match send_reply(app, &ticket, &msg, &built).await {
        Ok(_) => true,
        Err(e) => {
            warn!("open_ticket: ticket {} is open but {e:#}", ticket.id);
            false
        }
    };

    staff_notify::notify_staff(
        app,
        &ticket,
        Some(user_id),
        StaffEvent::OpenedByStaff { to_email: &to[0] },
        Performer::User { id: user_id },
        Some(body),
    )
    .await;
    Ok(OpenedTicket { ticket, email_sent })
}

/// **Sends email.** Reply to a ticket's requesters and CCs, less any address
/// that can't be delivered to, then tell the staff who want to know.
///
/// `attachment_keys` are keys from [`create_attachment_upload`]; one that isn't a
/// pending upload of this ticket's instance is refused, as are more than
/// [`MAX_EMAILED_BYTES`] of them. They go with the email and are stored with the
/// message.
///
/// **A send failure is this operation's failure, but the message stays.** What
/// the agent typed is the record of what they tried to say, and shouldn't be lost
/// to a passing network error; but they must be told it didn't go out. So the
/// message is written first, and one without an `rfc_message_id` is one that was
/// never sent. Contrast the acknowledgement and the status notice
/// ([`notices::send`]), whose failures are only logged: what they are about has
/// already happened. Staff hear of a reply only once it has been sent.
///
/// A reply that couldn't be sent to anyone or can't be built, or with an
/// attachment that isn't this instance's, is refused before anything is written.
pub async fn reply(
    app: &(impl App + HasDb + HasMail + HasStorage + Send + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    body: &str,
    attachment_keys: &[String],
) -> Result<db::TicketMessage> {
    let (ticket, instance) = require_ticket_and_instance(app, *who, ticket_id).await?;
    let user_id = who.require_user()?.id;
    let body = require_text(body, "body")?;
    // Threading is computed from the ticket's *existing* messages,
    // before this reply is created — see `outbound::threading_for`'s
    // doc comment for why it chains from the last message that
    // actually carries an `rfc_message_id`, not just the last row.
    let prior_messages = app.db().list_ticket_messages(&ticket.id).await?;
    let threading = outbound::threading_for(&prior_messages);

    let addresses = app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await?;

    let recipients = deliverable(
        app,
        &ticket.requester_emails,
        &ticket.cc_emails,
        "replyToTicket",
    )
    .await?;
    let files = load_attachments(app, &ticket.instance_id, attachment_keys).await?;

    // Built (and can fail on a configuration problem — no inbound
    // address, no recipients left once our own are excluded) *before*
    // anything is persisted, so a reply that can't possibly be sent
    // never creates a dangling message row in the first place. That's
    // a different failure mode from the send failure this function's doc
    // comment is about: this one means the reply was never attempted.
    let built = outbound::build_outbound_with_files(
        &instance,
        &addresses,
        &ticket,
        &recipients.to,
        &recipients.cc,
        body,
        &threading,
        &files,
    )?;

    let msg = store_reply(
        app,
        &ticket,
        user_id,
        body,
        &built,
        &threading,
        attachment_keys,
        files,
    )
    .await?;

    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::Touch {
                now: crate::clock::now_sec(),
            },
        )
        .await?;

    // From here on, the row exists no matter what happens next — see
    // this function's doc comment.
    let message_id = send_reply(app, &ticket, &msg, &built).await?;

    // Best-effort staff notice — only after the customer-facing send
    // above actually succeeded (this line is unreached otherwise, since
    // the `?` above returns early on failure), per CLAUDE.md.
    staff_notify::notify_staff(
        app,
        &ticket,
        ticket.assignee_user_id.as_deref(),
        StaffEvent::AgentReply,
        Performer::User { id: user_id },
        Some(body),
    )
    .await;

    Ok(db::TicketMessage {
        rfc_message_id: Some(message_id),
        ..msg
    })
}

/// Add an internal note. **Never emailed to the customer**; the staff who want to
/// hear of it get a notice.
pub async fn add_note(
    app: &(impl App + HasDb + HasMail + Send + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    body: &str,
) -> Result<db::TicketMessage> {
    let ticket = require_ticket_member(app, *who, ticket_id).await?;
    let user_id = who.require_user()?.id;
    let body = require_text(body, "body")?;

    let msg = app
        .db()
        .create_ticket_message(
            &ticket.id,
            db::TicketMessageKind::Note,
            Some(user_id),
            None,
            &[],
            &[],
            Some(body),
            None,
            None,
            None,
        )
        .await?;

    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::Touch {
                now: crate::clock::now_sec(),
            },
        )
        .await?;

    // Best-effort staff notice — an internal note never emails the
    // customer, but it is still ticket activity staff members can opt into
    // hearing about.
    staff_notify::notify_staff(
        app,
        &ticket,
        ticket.assignee_user_id.as_deref(),
        StaffEvent::InternalNote,
        Performer::User { id: user_id },
        Some(body),
    )
    .await;

    Ok(msg)
}

/// Close, reopen, delete or restore a ticket. One already at `status` is returned
/// as it is, and nobody is told.
///
/// **A close or a reopen emails its requesters and CCs a brief notice**
/// (`outbound::status_notice_body`), unless `quiet`; deleting one doesn't. Staff
/// get a notice of any change except a deletion, `quiet` or not. Both are sent
/// after the change is made, and a failure of either is only logged.
pub async fn set_status(
    app: &(impl App + HasDb + HasMail + Send + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    status: db::TicketStatus,
    quiet: bool,
) -> Result<db::Ticket> {
    let ticket = require_ticket_member(app, *who, ticket_id).await?;
    let user_id = who.require_user()?.id;
    let old_status = ticket.status;
    if status == old_status {
        return Ok(ticket);
    }
    let now = crate::clock::now_sec();
    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::SetStatusAndAssignee {
                instance_id: &ticket.instance_id,
                status,
                assignee_user_id: ticket.assignee_user_id.as_deref(),
                now,
            },
        )
        .await?;

    // Best-effort: a close or reopen mails requesters/CCs a brief
    // notice; assignment and requester/CC edits do not (see
    // `outbound::status_notice_body`'s doc comment, and the "Outbound
    // mail" entry in `CLAUDE.md`, for the reasoning). Failure here is
    // logged, never surfaced — the status change is this operation's
    // primary effect and has already succeeded. `quiet` skips it.
    if let Some(notice) = outbound::status_notice_body(old_status, status).filter(|_| !quiet) {
        notices::send(
            app,
            &ticket,
            &ticket.requester_emails,
            &ticket.cc_emails,
            notice,
            "set_ticket_status",
        )
        .await;
    }

    // Best-effort staff notice, for any status change except one *into*
    // `DELETED` — mirrors the customer-mail carve-out above (housekeeping,
    // not something a member needs to hear about). Passed a ticket
    // reflecting the *new* status, so `staff_notify`'s own deleted-ticket
    // skip (rule 4) sees the post-write state.
    if status != db::TicketStatus::Deleted {
        let ticket_for_notify = db::Ticket {
            status,
            ..ticket.clone()
        };
        staff_notify::notify_staff(
            app,
            &ticket_for_notify,
            ticket.assignee_user_id.as_deref(),
            StaffEvent::StatusChanged {
                old: old_status,
                new: status,
            },
            Performer::User { id: user_id },
            None,
        )
        .await;
    }

    Ok(db::Ticket {
        status,
        updated_at: now,
        last_activity_at: now,
        ..ticket
    })
}

/// Assign a ticket to a member of its instance, or to nobody (`None`). **Sends the
/// customer nothing.** When the assignee changes, the new and the previous one get
/// a staff notice (unless it was them who did it); its failure is only logged.
pub async fn assign(
    app: &(impl App + HasDb + HasMail + Send + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    assignee_user_id: Option<&str>,
) -> Result<db::Ticket> {
    let ticket = require_ticket_member(app, *who, ticket_id).await?;
    let user_id = who.require_user()?.id;
    if let Some(assignee) = assignee_user_id {
        let target_memberships = app.db().list_memberships_by_user(assignee).await?;
        if !target_memberships
            .iter()
            .any(|m| m.instance_id == ticket.instance_id)
        {
            return Err(ApiError::forbidden("Assignee must be a member of this instance").into());
        }
    }
    let now = crate::clock::now_sec();
    let old_assignee = ticket.assignee_user_id.clone();
    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::SetStatusAndAssignee {
                instance_id: &ticket.instance_id,
                status: ticket.status,
                assignee_user_id,
                now,
            },
        )
        .await?;

    if old_assignee.as_deref() != assignee_user_id {
        staff_notify::notify_staff(
            app,
            &ticket,
            assignee_user_id,
            StaffEvent::Assigned {
                old: old_assignee.as_deref(),
                new: assignee_user_id,
            },
            Performer::User { id: user_id },
            None,
        )
        .await;
    }

    Ok(db::Ticket {
        assignee_user_id: assignee_user_id.map(str::to_string),
        updated_at: now,
        last_activity_at: now,
        ..ticket
    })
}

/// Add a requester (a "To" recipient). Emails nobody, like every change to who is
/// on a ticket.
pub async fn add_requester(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    email: &str,
) -> Result<db::Ticket> {
    let ticket = require_ticket_member(app, *who, ticket_id).await?;
    let email = normalize_ticket_email(email)?;
    let now = crate::clock::now_sec();
    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::AddRequester { email: &email, now },
        )
        .await?;
    let mut requester_emails = ticket.requester_emails.clone();
    if !requester_emails.contains(&email) {
        requester_emails.push(email);
    }
    Ok(db::Ticket {
        requester_emails,
        updated_at: now,
        last_activity_at: now,
        ..ticket
    })
}

/// Remove a requester. Refused for the last one: a ticket must have someone to
/// reply to. Emails nobody.
pub async fn remove_requester(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    email: &str,
) -> Result<db::Ticket> {
    let ticket = require_ticket_member(app, *who, ticket_id).await?;
    let email = normalize_ticket_email(email)?;
    if ticket.requester_emails.len() <= 1 && ticket.requester_emails.contains(&email) {
        return Err(ApiError::conflict("A ticket must keep at least one requester").into());
    }
    let now = crate::clock::now_sec();
    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::RemoveRequester { email: &email, now },
        )
        .await?;
    let requester_emails = ticket
        .requester_emails
        .iter()
        .filter(|e| **e != email)
        .cloned()
        .collect();
    Ok(db::Ticket {
        requester_emails,
        updated_at: now,
        last_activity_at: now,
        ..ticket
    })
}

/// Add a CC recipient. Emails nobody.
pub async fn add_cc(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    email: &str,
) -> Result<db::Ticket> {
    let ticket = require_ticket_member(app, *who, ticket_id).await?;
    let email = normalize_ticket_email(email)?;
    let now = crate::clock::now_sec();
    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::AddCc { email: &email, now },
        )
        .await?;
    let mut cc_emails = ticket.cc_emails.clone();
    if !cc_emails.contains(&email) {
        cc_emails.push(email);
    }
    Ok(db::Ticket {
        cc_emails,
        updated_at: now,
        last_activity_at: now,
        ..ticket
    })
}

/// Remove a CC recipient; unlike requesters, there may be none left. Emails
/// nobody.
pub async fn remove_cc(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    ticket_id: &str,
    email: &str,
) -> Result<db::Ticket> {
    let ticket = require_ticket_member(app, *who, ticket_id).await?;
    let email = normalize_ticket_email(email)?;
    let now = crate::clock::now_sec();
    app.db()
        .update_ticket(
            &ticket.id,
            db::TicketUpdateShape::RemoveCc { email: &email, now },
        )
        .await?;
    let cc_emails = ticket
        .cc_emails
        .iter()
        .filter(|e| **e != email)
        .cloned()
        .collect();
    Ok(db::Ticket {
        cc_emails,
        updated_at: now,
        last_activity_at: now,
        ..ticket
    })
}

/// The authorization of every operation on one ticket: fetch it, then check
/// that the caller is a member of *its* instance. One that doesn't exist, one
/// in an instance they aren't a member of and one in a deleted instance are the
/// same `NOT_FOUND`, so this can't be used to learn which ids exist elsewhere.
/// Superusers get no access.
async fn require_ticket_member(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    ticket_id: &str,
) -> Result<db::Ticket> {
    let (ticket, _) = require_ticket_and_instance(app, who, ticket_id).await?;
    Ok(ticket)
}

/// [`require_ticket_member`], with the instance it read.
async fn require_ticket_and_instance(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    ticket_id: &str,
) -> Result<(db::Ticket, db::Instance)> {
    who.require_authenticated()?;
    let not_found = || ApiError::not_found("Ticket", ticket_id);
    let ticket = one(app.db().get_tickets(&[ticket_id]).await?).ok_or_else(not_found)?;
    let user = who.require_user()?;
    let ticket = user.member_record("Ticket", ticket_id, Some(ticket), |t| &t.instance_id)?;
    let instance = live_instance(app, &ticket.instance_id)
        .await?
        .ok_or_else(not_found)?;
    Ok((ticket, instance))
}

/// The instance a ticket is in, unless that has been deleted.
async fn live_instance(
    app: &(impl HasDb + Sync),
    instance_id: &str,
) -> Result<Option<db::Instance>> {
    Ok(one(app.db().get_instances(&[instance_id]).await?).filter(|i| !i.deleted))
}

/// Whether this is the requester who opened `ticket`: their token's address
/// *and* instance must match.
fn opened_by(ticket: &db::Ticket, requester: Requester<'_>) -> bool {
    requester.instance_id == ticket.instance_id
        && ticket.requester_emails.iter().any(|e| e == requester.email)
}

fn not_a_member() -> ApiError {
    ApiError::forbidden("Not a member of this ticket's instance")
}

/// Who a staff member's email can go to, leaving off any suppressed address (a
/// past hard bounce or spam complaint, `crate::suppression`). Refused, naming
/// them, if that leaves nobody: the sender has to fix the recipients, and a
/// message nobody could receive would only mislead.
async fn deliverable(
    app: &(impl HasDb + Sync),
    to: &[String],
    cc: &[String],
    context: &str,
) -> Result<suppression::Filtered> {
    let recipients = suppression::filter_recipients(app, to, cc, context).await;
    if recipients.to.is_empty() && recipients.cc.is_empty() && !recipients.suppressed.is_empty() {
        return Err(ApiError::conflict(format!(
            "Every recipient of this ticket is undeliverable: {}. Add a working address \
             before sending.",
            suppression::describe_all(&recipients.suppressed)
        ))
        .into());
    }
    Ok(recipients)
}

/// The most the files of one email may add up to. Encoding makes them a third
/// bigger, and many mail servers refuse a message over 20 MB or so.
pub const MAX_EMAILED_BYTES: u64 = 10 * 1024 * 1024;

/// The pending uploads in `keys`, to go with an email. Nothing is moved yet. One
/// outside this instance's is `FORBIDDEN`; one that was never uploaded, and
/// more than [`MAX_EMAILED_BYTES`] of them, are refused.
async fn load_attachments(
    app: &(impl HasStorage + Sync),
    instance_id: &str,
    keys: &[String],
) -> Result<Vec<OutgoingFile>> {
    for (index, key) in keys.iter().enumerate() {
        if keys[..index].contains(key) {
            return Err(anyhow!("attachment key {key:?} is given twice"));
        }
        if !attachments::is_pending_key_for_instance(key, instance_id) {
            return Err(ApiError::forbidden(format!(
                "attachment key {key:?} is not a pending upload for this ticket's instance"
            ))
            .into());
        }
    }
    let mut total = 0;
    for key in keys {
        total += app
            .storage()
            .object_size(key)
            .await
            .with_context(|| format!("attachment {:?} isn't uploaded", filename_of(key)))?;
    }
    if total > MAX_EMAILED_BYTES {
        return Err(ApiError::conflict(format!(
            "The attachments add up to more than {} MB, which is too much to email.",
            MAX_EMAILED_BYTES / 1024 / 1024
        ))
        .into());
    }
    let mut files = Vec::with_capacity(keys.len());
    for key in keys {
        let filename = filename_of(key).to_string();
        files.push(OutgoingFile {
            content_type: attachments::guess_content_type(&filename).to_string(),
            bytes: app.storage().get_bytes(key).await?,
            filename,
        });
    }
    Ok(files)
}

fn filename_of(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or("attachment")
}

/// Record the email in `built` as a message by `user_id` that hasn't been sent
/// yet, moving `files`, whose keys are `keys`, to where its attachments are kept.
#[allow(clippy::too_many_arguments)]
async fn store_reply(
    app: &(impl HasDb + HasStorage + Sync),
    ticket: &db::Ticket,
    user_id: &str,
    body: &str,
    built: &outbound::BuiltMessage,
    threading: &outbound::Threading,
    keys: &[String],
    files: Vec<OutgoingFile>,
) -> Result<db::TicketMessage> {
    let mut msg = app
        .db()
        .create_ticket_message(
            &ticket.id,
            db::TicketMessageKind::Reply,
            Some(user_id),
            None,
            &built.to,
            &built.cc,
            Some(body),
            None,
            threading.in_reply_to.as_deref(),
            threading.references.as_deref(),
        )
        .await?;
    if files.is_empty() {
        return Ok(msg);
    }
    for (index, (key, file)) in keys.iter().zip(files).enumerate() {
        let s3_key = attachments::attachment_key(&ticket.id, &msg.id, index, &file.filename);
        app.storage().move_object(key, &s3_key).await?;
        msg.attachments.push(db::Attachment {
            s3_key,
            filename: file.filename,
            content_type: file.content_type,
            size: file.bytes.len() as u64,
        });
    }
    app.db()
        .update_ticket_message(
            &msg.id,
            db::TicketMessageUpdateShape::SetAttachments {
                attachments: &msg.attachments,
            },
        )
        .await?;
    // Denormalise onto the ticket so a list row can show a paperclip
    // without reading every message of every ticket on the page.
    app.db()
        .update_ticket(&ticket.id, db::TicketUpdateShape::MarkHasAttachments)
        .await?;
    Ok(msg)
}

/// Send what [`store_reply`] recorded as `msg`, and record that it went.
async fn send_reply(
    app: &(impl HasDb + HasMail + Sync),
    ticket: &db::Ticket,
    msg: &db::TicketMessage,
    built: &outbound::BuiltMessage,
) -> Result<String> {
    let message_id = app
        .mail()
        .send_raw_tagged(
            &built.raw,
            &built.to,
            &built.cc,
            &crate::ticket_delivery::send_tags(&ticket.id),
        )
        .await
        .with_context(|| format!("sending reply for ticket {}", ticket.id))?;
    app.db()
        .update_ticket_message(
            &msg.id,
            db::TicketMessageUpdateShape::SetRfcMessageId {
                rfc_message_id: &message_id,
            },
        )
        .await?;
    Ok(message_id)
}

/// Every ticket with this status, or every one that isn't deleted.
fn list_filter(status: Option<db::TicketStatus>) -> db::TicketListFilter {
    match status {
        Some(status) => db::TicketListFilter::Status(status),
        None => db::TicketListFilter::Visible,
    }
}

/// `{last_activity_at}:{id}` — see `db::TicketCursor`'s doc comment.
fn encode_ticket_cursor(t: &db::Ticket) -> String {
    format!("{}:{}", t.last_activity_at, t.id)
}

fn decode_ticket_cursor(cursor: &str) -> Result<db::TicketCursor> {
    let mut parts = cursor.splitn(2, ':');
    let last_activity_at = parts
        .next()
        .ok_or_else(|| anyhow!("Invalid cursor"))?
        .parse::<u64>()
        .map_err(|_| anyhow!("Invalid cursor"))?;
    let id = parts.next().ok_or_else(|| anyhow!("Invalid cursor"))?;
    if id.is_empty() {
        return Err(anyhow!("Invalid cursor"));
    }
    Ok(db::TicketCursor {
        last_activity_at,
        id: id.to_string(),
    })
}

#[cfg(test)]
mod ticket_cursor_tests {
    use super::*;

    #[test]
    fn ticket_cursor_round_trips() {
        let t = db::Ticket {
            id: "tick0000001".into(),
            instance_id: "inst1".into(),
            number: 7,
            subject: "Help".into(),
            status: db::TicketStatus::Open,
            requester_emails: vec!["a@example.com".into()],
            cc_emails: vec![],
            assignee_user_id: None,
            reply_token: "0123456789abcdef".into(),
            created_at: 1_000,
            updated_at: 1_000,
            last_activity_at: 1_234_567,
            has_attachments: false,
        };
        let cursor = encode_ticket_cursor(&t);
        assert_eq!(cursor, "1234567:tick0000001");
        let decoded = decode_ticket_cursor(&cursor).unwrap();
        assert_eq!(decoded.last_activity_at, 1_234_567);
        assert_eq!(decoded.id, "tick0000001");
    }

    #[test]
    fn decode_ticket_cursor_rejects_missing_separator() {
        assert!(decode_ticket_cursor("nosep").is_err());
    }

    #[test]
    fn decode_ticket_cursor_rejects_non_numeric_timestamp() {
        assert!(decode_ticket_cursor("notanumber:tick1").is_err());
    }

    #[test]
    fn decode_ticket_cursor_rejects_empty_id() {
        assert!(decode_ticket_cursor("1234567:").is_err());
    }

    #[test]
    fn decode_ticket_cursor_rejects_empty_string() {
        assert!(decode_ticket_cursor("").is_err());
    }

    #[test]
    fn decode_ticket_cursor_accepts_an_id_containing_a_colon() {
        // splitn(2, ':') means only the first colon splits — an id (unlikely
        // in practice, since ids are nanoids, but not schema-forbidden)
        // containing a colon must not truncate.
        let decoded = decode_ticket_cursor("42:abc:def").unwrap();
        assert_eq!(decoded.last_activity_at, 42);
        assert_eq!(decoded.id, "abc:def");
    }
}
