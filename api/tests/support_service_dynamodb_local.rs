//! Integration tests for `support::service` called directly — no GraphQL
//! schema, so no field guard runs — against **DynamoDB Local**. Covers:
//!
//!   - every write refuses each kind of caller it should (nobody, a requester,
//!     an integration token, another instance's member, a superuser, and an
//!     agent where it takes an owner), with the right code, changing nothing
//!     and emailing nobody;
//!   - the reads do the same in their own ways;
//!   - who is emailed, customers and staff, by each thing done to a ticket;
//!   - one path through each other module.
//!
//! What each operation does in detail is covered over GraphQL in the other
//! ticket, submit, broadcast and token tests.
//!
//! # Running this test
//!
//! ```sh
//! make local-up
//! make local-tables
//! cd api
//! set -a && . ../local/local.env && set +a
//! cargo test --test support_service_dynamodb_local
//! ```
//!
//! Skips itself when no reachable local DynamoDB is configured, like every
//! other `*_dynamodb_local.rs` file.

mod common;

use common::mcp::{TestApp, local_db_prefix, unique, unique_email};
use toolbox::access::{Actor, Writer};
use toolbox::app;
use toolbox::auth::{AuthInfo, Membership};
use toolbox::db;
use toolbox::db::prelude::*;
use toolbox::dynamodb;
use toolbox::error::{ApiError, ErrorCode};
use toolbox::mockmail;
use toolbox::mockqueue;
use toolbox::mockstorage;
use toolbox::page::TwoWayPageRequest;
use toolbox::queue::Job;
use toolbox::support::service::broadcasts::{self, BroadcastInput, DraftInput};
use toolbox::support::service::settings;
use toolbox::support::service::submit::{self, VerifiedTicketInput};
use toolbox::support::service::tickets::{self, ListTicketsInput};

const DOMAIN: &str = "service.example.com";

/// A real user with a real membership, so staff notices reach them.
struct Staff {
    id: String,
    email: String,
    auth: AuthInfo,
}

struct World {
    app: TestApp,
    instance: db::Instance,
    owner: Staff,
    agent: Staff,
    /// Who opened `ticket`.
    customer: String,
    ticket: db::Ticket,
}

fn user(memberships: Vec<Membership>, is_superuser: bool) -> AuthInfo {
    AuthInfo::User {
        id: unique("user"),
        memberships,
        is_superuser,
        token_id: None,
        grant_id: None,
    }
}

fn read_write(auth: &AuthInfo) -> Actor<'_> {
    Actor::new(Some(auth), false)
}

fn writer(auth: &AuthInfo) -> Writer<'_> {
    read_write(auth).writer().ok().unwrap()
}

async fn staff(db: &dynamodb::Handler, instance_id: &str, is_owner: bool) -> Staff {
    let email = unique_email(if is_owner { "owner" } else { "agent" });
    let id = db.create_user(&email, "Staff").await.unwrap().id;
    let role = if is_owner {
        db::MembershipRole::Owner
    } else {
        db::MembershipRole::Agent
    };
    db.create_membership(&id, instance_id, role).await.unwrap();
    let auth = AuthInfo::User {
        id: id.clone(),
        memberships: vec![Membership {
            instance_id: instance_id.into(),
            is_owner,
        }],
        is_superuser: false,
        token_id: None,
        grant_id: None,
    };
    Staff { id, email, auth }
}

/// A public support instance with an owner, an agent and one open, unassigned
/// ticket. `None` (skip) without a local DynamoDB.
async fn setup() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let db = dynamodb::Handler::new(&prefix, false).await;
    let instance = db
        .create_instance(
            &unique("service"),
            &unique("service-slug").to_lowercase(),
            "Service",
            "",
            true,
            db::InstanceKind::Support,
        )
        .await
        .unwrap();
    db.create_inbound_address(
        &format!("{}@{DOMAIN}", unique("support").to_lowercase()),
        &instance.id,
        db::AddressKind::Exact,
    )
    .await
    .unwrap();
    let owner = staff(&db, &instance.id, true).await;
    let agent = staff(&db, &instance.id, false).await;
    let customer = unique_email("customer");
    let number = db.increment_ticket_counter(&instance.id).await.unwrap();
    let ticket = db
        .create_ticket(
            &instance.id,
            number,
            "Fictional printer",
            std::slice::from_ref(&customer),
            &[],
        )
        .await
        .unwrap();
    Some(World {
        app: app::new(
            db,
            mockmail::Handler::new(),
            mockstorage::Storage::with_dir(std::env::temp_dir().join(unique("service-storage"))),
            mockqueue::Queue::new(),
            0,
        ),
        instance,
        owner,
        agent,
        customer,
        ticket,
    })
}

impl World {
    fn requester(&self) -> AuthInfo {
        AuthInfo::Requester {
            email: self.customer.clone(),
            instance_id: self.instance.id.clone(),
        }
    }

    fn api_token(&self) -> AuthInfo {
        AuthInfo::ApiToken {
            token_id: "token".into(),
            instance_id: self.instance.id.clone(),
        }
    }

    /// The addresses of each email sent to customers since the last call, and
    /// of each staff notice, in order. Only ticket mail is tagged.
    fn outbox(&self) -> (Vec<Vec<String>>, Vec<String>) {
        let (customers, staff): (Vec<_>, Vec<_>) = self
            .app
            .mail
            .sent_raw()
            .into_iter()
            .partition(|m| m.tags.iter().any(|(name, _)| name == "ticket_id"));
        self.app.mail.clear();
        let mut staff: Vec<String> = staff.into_iter().flat_map(|m| m.to).collect();
        staff.sort();
        let customers = customers
            .into_iter()
            .map(|m| m.to.into_iter().chain(m.cc).collect())
            .collect();
        (customers, staff)
    }

    fn both_staff(&self) -> Vec<String> {
        let mut both = vec![self.owner.email.clone(), self.agent.email.clone()];
        both.sort();
        both
    }

    async fn stored_ticket(&self) -> db::Ticket {
        let rows = self.app.db.get_tickets(&[&self.ticket.id]).await.unwrap();
        rows.into_iter().next().flatten().unwrap()
    }
}

fn code(e: &anyhow::Error) -> ErrorCode {
    e.downcast_ref::<ApiError>()
        .map_or(ErrorCode::Internal, |e| e.code)
}

fn announcement() -> BroadcastInput {
    BroadcastInput {
        from_address: format!("updates@{DOMAIN}"),
        from_name: Some("Updates".into()),
        subject: "Fictional news".into(),
        body: "Hello".into(),
        recipients: vec!["one@example.com".into(), "two@example.com".into()],
    }
}

fn draft() -> DraftInput {
    let sent = announcement();
    DraftInput {
        from_address: sent.from_address,
        subject: sent.subject,
        body: sent.body,
        recipients: sent.recipients,
        ..Default::default()
    }
}

fn verified() -> VerifiedTicketInput {
    VerifiedTicketInput {
        subject: "Help".into(),
        body: "It broke".into(),
        to: vec!["portal-user@example.com".into()],
        cc: vec!["portal-boss@example.com".into()],
    }
}

/// `(what, the code it failed with)`, or `None` if it was allowed.
type Attempts = Vec<(&'static str, Option<ErrorCode>)>;

macro_rules! attempts {
    ($($what:literal => $call:expr),* $(,)?) => {
        vec![$(($what, $call.await.err().map(|e| code(&e)))),*]
    };
}

/// Every write to one ticket, which takes any member.
async fn ticket_writes(w: &World, who: Writer<'_>) -> Attempts {
    let (app, id) = (&w.app, w.ticket.id.as_str());
    let closed = db::TicketStatus::Closed;
    attempts![
        "create_attachment_upload" =>
            tickets::create_attachment_upload(app, who, id, "a.txt", "text/plain"),
        "reply" => tickets::reply(app, who, id, "Hello", &[]),
        "add_note" => tickets::add_note(app, who, id, "Hello"),
        "set_status" => tickets::set_status(app, who, id, closed, false),
        "assign" => tickets::assign(app, who, id, Some(&w.agent.id)),
        "add_requester" => tickets::add_requester(app, who, id, "x@example.com"),
        "remove_requester" => tickets::remove_requester(app, who, id, &w.customer),
        "add_cc" => tickets::add_cc(app, who, id, "x@example.com"),
        "remove_cc" => tickets::remove_cc(app, who, id, "x@example.com"),
    ]
}

/// Every write that takes an owner and nobody else. `draft_id` is a real draft.
async fn owner_writes(w: &World, who: Writer<'_>, draft_id: &str) -> Attempts {
    let (app, id) = (&w.app, w.instance.id.as_str());
    let to = ["me@example.com".to_string()];
    let edit = DraftInput {
        id: Some(draft_id.into()),
        ..draft()
    };
    attempts![
        "send" => broadcasts::send(app, who, id, announcement()),
        "save_draft, new" => broadcasts::save_draft(app, who, id, draft()),
        "save_draft, existing" => broadcasts::save_draft(app, who, id, edit),
        "send_test" => broadcasts::send_test(app, who, id, draft_id, &to),
        "send_draft" => broadcasts::send_draft(app, who, id, draft_id),
        "delete_draft" => broadcasts::delete_draft(app, who, id, draft_id),
        "create_asset_upload" =>
            broadcasts::create_asset_upload(app, who, id, "a.png", "image/png", 10),
        "add_sender" => broadcasts::add_sender(app, who, id, "News", &format!("news@{DOMAIN}")),
        "delete_sender" => broadcasts::delete_sender(app, who, id, "sender"),
    ]
}

/// Every settings write that names an instance and takes an owner or a
/// superuser.
async fn settings_writes(w: &World, who: Writer<'_>) -> Attempts {
    let (app, id) = (&w.app, w.instance.id.as_str());
    let new_address = format!("{}@{DOMAIN}", unique("new").to_lowercase());
    attempts![
        "add_inbound_address" => settings::add_inbound_address(app, who, id, &new_address),
        "remove_inbound_address" => settings::remove_inbound_address(app, who, id, &new_address),
        "create_api_token" => settings::create_api_token(app, who, id, "Portal"),
    ]
}

/// The two writes that take only a token's id, last because one deletes it.
async fn api_token_writes(w: &World, who: Writer<'_>, token_id: &str) -> Attempts {
    attempts![
        "update_api_token" => settings::update_api_token(&w.app, who, token_id, "Renamed", false),
        "delete_api_token" => settings::delete_api_token(&w.app, who, token_id),
    ]
}

#[track_caller]
fn assert_all(attempts: &Attempts, expected: Option<ErrorCode>, who: &str) {
    for (what, got) in attempts {
        assert_eq!(*got, expected, "{what} as {who}");
    }
}

#[tokio::test]
async fn every_write_refuses_who_it_should_and_does_nothing() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance.id.as_str());
    let owner = writer(&w.owner.auth);
    let saved = broadcasts::save_draft(app, owner, id, draft())
        .await
        .unwrap();
    let token = settings::create_api_token(app, owner, id, "Portal")
        .await
        .unwrap()
        .token;
    let addresses = settings::inbound_addresses(app, *owner, id).await.unwrap();

    let elsewhere = user(
        vec![Membership {
            instance_id: "another-instance".into(),
            is_owner: true,
        }],
        false,
    );
    let superuser = user(vec![], true);
    let (requester, api_token) = (w.requester(), w.api_token());

    use ErrorCode::{Forbidden, NotFound, Unauthenticated};
    // Who; a write to a ticket; to one integration token by id; whether they
    // may change the settings.
    let callers = [
        ("nobody", None, Some(Unauthenticated), Some(Forbidden)),
        (
            "a requester",
            Some(&requester),
            Some(Forbidden),
            Some(Forbidden),
        ),
        (
            "an integration token",
            Some(&api_token),
            Some(Unauthenticated),
            Some(Forbidden),
        ),
        (
            "another instance's owner",
            Some(&elsewhere),
            Some(NotFound),
            Some(NotFound),
        ),
        // An agent may do anything to a ticket: covered by the next test.
        ("an agent", Some(&w.agent.auth), None, Some(NotFound)),
        // A superuser may change settings: covered below.
        ("a superuser", Some(&superuser), Some(NotFound), None),
    ];
    for (name, auth, ticket_code, token_code) in callers {
        let who = Actor::new(auth, false).writer().ok().unwrap();
        if ticket_code.is_some() {
            assert_all(&ticket_writes(&w, who).await, ticket_code, name);
            let own_settings =
                settings::update_notification_settings(app, who, id, Default::default()).await;
            assert_eq!(
                code(&own_settings.err().unwrap()),
                Unauthenticated,
                "{name}"
            );
        }
        assert_all(
            &owner_writes(&w, who, &saved.id).await,
            Some(Unauthenticated),
            name,
        );
        if token_code.is_some() {
            assert_all(&settings_writes(&w, who).await, Some(Unauthenticated), name);
            assert_all(
                &api_token_writes(&w, who, &token.id).await,
                token_code,
                name,
            );
        }
        if name != "a requester" {
            let opened = submit::submit(app, who, "Help", "It broke").await;
            assert_eq!(code(&opened.unwrap_err()), Unauthenticated, "{name}");
        }
        if name != "an integration token" {
            let opened = submit::submit_verified(app, who, verified()).await;
            assert_eq!(code(&opened.unwrap_err()), Unauthenticated, "{name}");
        }
    }

    // None of that did anything.
    assert_eq!(w.outbox(), (vec![], vec![]));
    assert!(app.queue.drain().is_empty());
    let ticket = w.stored_ticket().await;
    assert_eq!(ticket.status, db::TicketStatus::Open);
    assert_eq!(ticket.assignee_user_id, None);
    assert_eq!(ticket.requester_emails, w.ticket.requester_emails);
    assert_eq!(ticket.last_activity_at, w.ticket.last_activity_at);
    let messages = app.db.list_ticket_messages(&ticket.id).await.unwrap();
    assert!(messages.is_empty());
    let all = tickets::list(app, *owner, id, ListTicketsInput::default());
    assert_eq!(all.await.unwrap().rows.len(), 1);
    let kept = broadcasts::list(app, *owner, id, 10).await.unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].draft && kept[0].last_test_sent_at.is_none());
    let tokens = settings::api_tokens(app, *owner, id).await.unwrap();
    assert_eq!(tokens.len(), 1);
    assert!(tokens[0].enabled);
    assert_eq!(tokens[0].name, "Portal");
    let after = settings::inbound_addresses(app, *owner, id).await.unwrap();
    assert_eq!(after.len(), addresses.len());

    // Settings are the one thing a superuser may change.
    let who = writer(&superuser);
    assert_all(&settings_writes(&w, who).await, None, "a superuser");
    assert_all(
        &api_token_writes(&w, who, &token.id).await,
        None,
        "a superuser",
    );
}

#[tokio::test]
async fn reads_show_each_caller_only_what_is_theirs() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance.id.as_str());
    let agent = writer(&w.agent.auth);
    tickets::add_note(app, agent, &w.ticket.id, "Internal")
        .await
        .unwrap();
    app.db
        .create_ticket_message(
            &w.ticket.id,
            db::TicketMessageKind::Inbound,
            None,
            Some(&w.customer),
            &[],
            &[],
            Some("It broke"),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let superuser = user(vec![], true);
    let stranger = AuthInfo::Requester {
        email: "someone-else@example.com".into(),
        instance_id: w.instance.id.clone(),
    };
    let (requester, api_token) = (w.requester(), w.api_token());

    // Who; whether they can open the ticket; how many of its messages they see.
    for (name, auth, sees, messages) in [
        ("the agent", &w.agent.auth, true, Some(2)),
        ("its requester", &requester, true, Some(1)),
        ("another requester", &stranger, false, None),
        ("a superuser", &superuser, false, None),
    ] {
        let who = read_write(auth);
        let got = tickets::get(app, who, &w.ticket.id).await.unwrap();
        assert_eq!(got.is_some(), sees, "{name}");
        match tickets::messages(app, who, &w.ticket).await {
            Ok(rows) => assert_eq!(Some(rows.len()), messages, "{name}"),
            Err(e) => {
                assert_eq!(messages, None, "{name}");
                assert_eq!(code(&e), ErrorCode::Forbidden, "{name}");
            }
        }
        let undeliverable = tickets::undeliverable_emails(app, who, &w.ticket).await;
        assert_eq!(undeliverable.is_ok(), name == "the agent", "{name}");
        let listed = tickets::list(app, who, id, ListTicketsInput::default()).await;
        assert_eq!(listed.is_ok(), name == "the agent", "{name}");
        let found = tickets::search(app, who, id, "printer", None).await;
        assert_eq!(found.is_ok(), name == "the agent", "{name}");
        assert!(broadcasts::list(app, who, id, 10).await.is_err(), "{name}");
        assert!(broadcasts::get(app, who, id, "x").await.is_err(), "{name}");
        let domains = broadcasts::from_domains(app, who, &w.instance).await;
        assert!(domains.is_err(), "{name}");
        assert!(broadcasts::senders(who, &w.instance).is_err(), "{name}");
        // Settings, and only settings, are a superuser's too.
        let addresses = settings::inbound_addresses(app, who, id).await;
        assert_eq!(addresses.is_ok(), name == "a superuser", "{name}");
        let tokens = settings::api_tokens(app, who, id).await;
        assert_eq!(tokens.is_ok(), name == "a superuser", "{name}");
    }
    for auth in [None, Some(&api_token)] {
        let who = Actor::new(auth, false);
        let refused = tickets::get(app, who, &w.ticket.id).await.unwrap_err();
        assert_eq!(code(&refused), ErrorCode::Unauthenticated);
        let refused = tickets::messages(app, who, &w.ticket).await.unwrap_err();
        assert_eq!(code(&refused), ErrorCode::Forbidden);
    }

    // Deleted tickets are for owners.
    let deleted = || ListTicketsInput {
        status: Some(db::TicketStatus::Deleted),
        assigned_to: None,
        page: TwoWayPageRequest::default(),
    };
    let refused = tickets::list(app, *agent, id, deleted()).await.unwrap_err();
    assert_eq!(code(&refused), ErrorCode::Forbidden);
    let allowed = tickets::list(app, read_write(&w.owner.auth), id, deleted()).await;
    assert!(allowed.unwrap().rows.is_empty());

    let found = tickets::search(app, *agent, id, "printer", None).await;
    let found = found.unwrap();
    assert_eq!((found.match_count, found.complete), (1, true));

    // Preferences are the member's own; not even a superuser sees them.
    let mine = app.db.list_memberships_by_user(&w.agent.id).await.unwrap();
    assert!(settings::notification_settings(*agent, &mine[0]).is_ok());
    for auth in [&superuser, &w.owner.auth] {
        let refused = settings::notification_settings(read_write(auth), &mine[0]).unwrap_err();
        assert_eq!(code(&refused), ErrorCode::Forbidden);
    }
}

#[tokio::test]
async fn each_ticket_change_emails_exactly_who_it_should() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.ticket.id.as_str());
    let agent = writer(&w.agent.auth);
    let customer = || vec![vec![w.customer.clone()]];
    let owner = || vec![w.owner.email.clone()];
    let nobody: (Vec<Vec<String>>, Vec<String>) = (vec![], vec![]);

    // Unassigned: everyone but whoever did it hears of an update.
    let sent = tickets::reply(app, agent, id, "Try again", &[])
        .await
        .unwrap();
    assert!(sent.rfc_message_id.is_some());
    assert_eq!(w.outbox(), (customer(), owner()), "reply");

    tickets::add_note(app, agent, id, "Odd one").await.unwrap();
    assert_eq!(w.outbox(), (vec![], owner()), "note");

    tickets::assign(app, agent, id, Some(&w.owner.id))
        .await
        .unwrap();
    assert_eq!(w.outbox(), (vec![], owner()), "assign");
    let again = tickets::assign(app, agent, id, Some(&w.owner.id)).await;
    again.unwrap();
    assert_eq!(w.outbox(), nobody, "assign to the same person");
    let outsider = tickets::assign(app, agent, id, Some("nobody")).await;
    assert_eq!(code(&outsider.unwrap_err()), ErrorCode::Forbidden);

    let (open, closed) = (db::TicketStatus::Open, db::TicketStatus::Closed);
    tickets::set_status(app, agent, id, closed, false)
        .await
        .unwrap();
    assert_eq!(w.outbox(), (customer(), owner()), "close");
    tickets::set_status(app, agent, id, closed, false)
        .await
        .unwrap();
    assert_eq!(w.outbox(), nobody, "close when closed");
    tickets::set_status(app, agent, id, open, false)
        .await
        .unwrap();
    assert_eq!(w.outbox(), (customer(), owner()), "reopen");
    tickets::set_status(app, agent, id, closed, true)
        .await
        .unwrap();
    assert_eq!(w.outbox(), (vec![], owner()), "quiet close");

    let cc = "Copied@Example.com";
    let row = tickets::add_cc(app, agent, id, cc).await.unwrap();
    assert_eq!(row.cc_emails, ["copied@example.com"]);
    tickets::remove_cc(app, agent, id, cc).await.unwrap();
    let other = "other@example.com";
    tickets::add_requester(app, agent, id, other).await.unwrap();
    let row = tickets::remove_requester(app, agent, id, other).await;
    assert_eq!(row.unwrap().requester_emails, [w.customer.as_str()]);
    tickets::set_status(app, agent, id, db::TicketStatus::Deleted, false)
        .await
        .unwrap();
    assert_eq!(w.outbox(), nobody, "recipients, delete");
    // A restore is a reopen, and says so.
    tickets::set_status(app, agent, id, open, false)
        .await
        .unwrap();
    assert_eq!(w.outbox(), (customer(), owner()), "restore");

    // Kept, oldest first: the reply, the note, and a record of each notice.
    let kinds: Vec<_> = tickets::messages(app, *agent, &w.ticket)
        .await
        .unwrap()
        .iter()
        .map(|m| m.kind)
        .collect();
    let count = |kind| kinds.iter().filter(|k| **k == kind).count();
    assert_eq!(count(db::TicketMessageKind::Reply), 1);
    assert_eq!(count(db::TicketMessageKind::Note), 1);
    assert_eq!(count(db::TicketMessageKind::System), 3);
}

#[tokio::test]
async fn a_reply_nobody_can_receive_is_refused_before_anything_is_written() {
    let Some(w) = setup().await else { return };
    let app = &w.app;
    let bounced = db::SuppressionReason::HardBounce;
    app.db
        .record_email_suppression(&w.customer, bounced, None, 1)
        .await
        .unwrap();
    let agent = writer(&w.agent.auth);
    let refused = tickets::reply(app, agent, &w.ticket.id, "Hello", &[]).await;
    assert_eq!(code(&refused.unwrap_err()), ErrorCode::Conflict);
    assert_eq!(w.outbox(), (vec![], vec![]));
    let messages = tickets::messages(app, *agent, &w.ticket).await.unwrap();
    assert!(messages.is_empty());

    // A notice just isn't sent; the ticket is closed all the same.
    let closed = db::TicketStatus::Closed;
    let row = tickets::set_status(app, agent, &w.ticket.id, closed, false).await;
    assert_eq!(row.unwrap().status, closed);
    assert_eq!(w.outbox(), (vec![], vec![w.owner.email.clone()]));
}

#[tokio::test]
async fn submitting_acknowledges_the_requester_and_tells_the_staff() {
    let Some(w) = setup().await else { return };
    let app = &w.app;
    let slug = w.instance.slug.as_str();
    let public = submit::public_instances(app).await.unwrap();
    assert!(public.iter().any(|i| i.id == w.instance.id));

    let finance = app
        .db
        .create_instance(
            &unique("finance"),
            &unique("finance-slug").to_lowercase(),
            "Finance",
            "",
            true,
            db::InstanceKind::Finance,
        )
        .await
        .unwrap();
    assert!(public.iter().all(|i| i.kind == db::InstanceKind::Support));
    for closed in [finance.slug.as_str(), "no-such-slug"] {
        submit::request_code(app, closed, &w.customer, None, None).await;
    }
    assert!(app.mail.sent().is_empty());

    submit::request_code(app, slug, &w.customer, None, None).await;
    // Rate limited, and just as silent about it.
    submit::request_code(app, slug, &w.customer, None, None).await;
    let sent = app.mail.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, w.customer);
    let (_, rest) = sent[0].body.split_once("code is: ").unwrap();
    let emailed = &rest[..6];
    app.mail.clear();
    let wrong = submit::verify_code(app, slug, &w.customer, "not-it").await;
    assert_eq!(wrong, None);
    let token = submit::verify_code(app, slug, &w.customer, emailed).await;
    assert!(token.is_some());
    let again = submit::verify_code(app, slug, &w.customer, emailed).await;
    assert_eq!(again, None, "a code works once");

    let requester = w.requester();
    let ticket = submit::submit(app, writer(&requester), " Help ", "It broke")
        .await
        .unwrap();
    assert_eq!(ticket.subject, "Help");
    assert_eq!(ticket.requester_emails, [w.customer.as_str()]);
    assert_eq!(w.outbox(), (vec![vec![w.customer.clone()]], w.both_staff()));

    let api_token = w.api_token();
    let opened = submit::submit_verified(app, writer(&api_token), verified())
        .await
        .unwrap();
    let input = verified();
    assert_eq!(opened.ticket.requester_emails, input.to);
    assert_eq!(opened.ticket.cc_emails, input.cc);
    let everyone = [input.to, input.cc].concat();
    assert_eq!(w.outbox(), (vec![everyone], w.both_staff()));

    let blank = submit::submit(app, writer(&requester), "Help", "  ").await;
    assert_eq!(blank.unwrap_err().to_string(), "body cannot be empty");
    assert_eq!(w.outbox(), (vec![], vec![]));
}

#[tokio::test]
async fn a_broadcast_is_queued_and_never_becomes_a_ticket() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance.id.as_str());
    let owner = writer(&w.owner.auth);

    let sent = broadcasts::send(app, owner, id, announcement())
        .await
        .unwrap();
    assert!(!sent.draft && sent.next_batch_at.is_some());
    let jobs = app.queue.drain();
    assert_eq!(jobs.len(), 1);
    assert!(matches!(&jobs[0].job, Job::BroadcastBatch { seq: 0, .. }));
    assert!(app.mail.sent_raw().is_empty(), "the worker sends, not this");

    let saved = broadcasts::save_draft(app, owner, id, draft())
        .await
        .unwrap();
    let to = ["me@example.com".to_string()];
    let tested = broadcasts::send_test(app, owner, id, &saved.id, &to)
        .await
        .unwrap();
    assert!(tested.last_test_sent_at.is_some());
    let mail = app.mail.sent_raw();
    assert_eq!(mail.len(), 1);
    assert_eq!(mail[0].to, to);
    assert!(mail[0].tags.is_empty());
    let raw = String::from_utf8_lossy(&mail[0].raw).into_owned();
    assert!(raw.contains("[TEST]"), "{raw}");
    assert!(!raw.contains("+t"), "a broadcast has no reply tag: {raw}");
    app.mail.clear();

    let started = broadcasts::send_draft(app, owner, id, &saved.id).await;
    assert!(!started.unwrap().draft);
    assert_eq!(app.queue.drain().len(), 1);
    let twice = broadcasts::send_draft(app, owner, id, &saved.id).await;
    assert_eq!(code(&twice.unwrap_err()), ErrorCode::Conflict);
    let gone = broadcasts::delete_draft(app, owner, id, &saved.id).await;
    assert_eq!(code(&gone.unwrap_err()), ErrorCode::Conflict);
    assert!(app.queue.drain().is_empty());

    // If it can't be queued, it fails and nothing is left waiting.
    app.queue.set_failing(true);
    assert!(
        broadcasts::send(app, owner, id, announcement())
            .await
            .is_err()
    );
    app.queue.set_failing(false);
    let all = broadcasts::list(app, *owner, id, 10).await.unwrap();
    assert_eq!(all.len(), 3);
    let failed = |b: &db::Broadcast| {
        let mut statuses = b.recipients.iter().map(|r| r.send_status);
        statuses.all(|s| s == db::BroadcastSendStatus::Failed)
    };
    assert_eq!(all.iter().filter(|b| failed(b)).count(), 1);

    let tickets = tickets::list(app, *owner, id, ListTicketsInput::default());
    assert_eq!(tickets.await.unwrap().rows.len(), 1, "only the first one");

    let address = format!("news@{DOMAIN}");
    let row = broadcasts::add_sender(app, owner, id, "News", &address)
        .await
        .unwrap();
    let senders = broadcasts::senders(*owner, &row).unwrap();
    assert_eq!(senders[0].address, address);
    let row = broadcasts::delete_sender(app, owner, id, &senders[0].id).await;
    assert!(row.unwrap().broadcast_senders.is_empty());

    let png = "image/png";
    let upload = broadcasts::create_asset_upload(app, owner, id, "x/logo.png", png, 10).await;
    let url = upload.unwrap().url;
    assert!(url.contains(&format!("/email-assets/{id}/")), "{url}");
    let svg = broadcasts::create_asset_upload(app, owner, id, "a.svg", "image/svg+xml", 10);
    assert!(svg.await.is_err());
}

#[tokio::test]
async fn settings_can_be_changed_by_those_they_belong_to() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance.id.as_str());
    let owner = writer(&w.owner.auth);

    let address = format!("{}@{DOMAIN}", unique("extra").to_lowercase());
    settings::add_inbound_address(app, owner, id, &address)
        .await
        .unwrap();
    let twice = settings::add_inbound_address(app, owner, id, &address).await;
    assert_eq!(code(&twice.unwrap_err()), ErrorCode::Conflict);
    settings::remove_inbound_address(app, owner, id, &address)
        .await
        .unwrap();
    let gone = settings::remove_inbound_address(app, owner, id, &address).await;
    assert_eq!(code(&gone.unwrap_err()), ErrorCode::NotFound);

    let new = settings::create_api_token(app, owner, id, " Portal ")
        .await
        .unwrap();
    assert_eq!(new.token.name, "Portal");
    assert!(new.secret.starts_with(&format!("mta_{}.", new.token.id)));
    let off = settings::update_api_token(app, owner, &new.token.id, "Portal", false).await;
    assert!(!off.unwrap().enabled);
    settings::delete_api_token(app, owner, &new.token.id)
        .await
        .unwrap();
    assert!(
        settings::api_tokens(app, *owner, id)
            .await
            .unwrap()
            .is_empty()
    );

    // The agent stops hearing of unassigned tickets, and keeps the rest.
    let agent = writer(&w.agent.auth);
    let patch = db::NotificationSettingsPatch {
        unassigned_updated: Some(false),
        ..Default::default()
    };
    let (membership, instance) = settings::update_notification_settings(app, agent, id, patch)
        .await
        .unwrap();
    assert_eq!(instance.id, id);
    assert_eq!(membership.user_id, w.agent.id);
    let now = settings::notification_settings(*agent, &membership).unwrap();
    assert!(!now.unassigned_updated && now.new_ticket);
    tickets::add_note(app, owner, &w.ticket.id, "Hello")
        .await
        .unwrap();
    assert_eq!(w.outbox(), (vec![], vec![]));
}

#[tokio::test]
async fn a_deleted_instances_tickets_are_not_found() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.ticket.id.as_str());
    let before = w.stored_ticket().await;
    let delete = |deleted| {
        let shape = db::InstanceUpdateShape::SetDeleted(deleted);
        app.db.update_instance(&w.instance.id, shape)
    };
    delete(true).await.unwrap();

    let agent = writer(&w.agent.auth);
    let tried = ticket_writes(&w, agent).await;
    assert_all(&tried, Some(ErrorCode::NotFound), "a member");
    // Exactly what a ticket that never existed says.
    let refused = tickets::add_note(app, agent, id, "Hello")
        .await
        .unwrap_err();
    let missing = tickets::add_note(app, agent, "nope", "Hello")
        .await
        .unwrap_err();
    assert_eq!(refused.to_string().replace(id, "nope"), missing.to_string());
    for auth in [&w.agent.auth, &w.requester()] {
        let got = tickets::get(app, read_write(auth), id).await.unwrap();
        assert!(got.is_none());
    }
    let instance = w.instance.id.as_str();
    let listed = tickets::list(app, *agent, instance, ListTicketsInput::default()).await;
    assert_eq!(code(&listed.unwrap_err()), ErrorCode::NotFound);
    let found = tickets::search(app, *agent, instance, "printer", None).await;
    assert_eq!(code(&found.unwrap_err()), ErrorCode::NotFound);
    assert_eq!(w.stored_ticket().await, before);
    assert_eq!(w.outbox(), (vec![], vec![]));

    // Restored, it is all there again.
    delete(false).await.unwrap();
    assert!(tickets::get(app, *agent, id).await.unwrap().is_some());
}

#[tokio::test]
async fn a_reply_with_someone_elses_attachment_is_refused_before_anything_is_written() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.ticket.id.as_str());
    let agent = writer(&w.agent.auth);
    let before = w.stored_ticket().await;
    let keys = ["pending/other-instance/x/b.txt".to_string()];
    let refused = tickets::reply(app, agent, id, "Hello", &keys).await;
    assert_eq!(code(&refused.unwrap_err()), ErrorCode::Forbidden);
    let messages = tickets::messages(app, *agent, &w.ticket).await.unwrap();
    assert!(messages.is_empty());
    assert_eq!(w.stored_ticket().await, before);
    assert_eq!(w.outbox(), (vec![], vec![]));
}
