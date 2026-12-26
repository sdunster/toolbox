//! Opening a ticket by emailing someone (`support::service::tickets::open`), and
//! the files that go with an email, against **DynamoDB Local** and the mock
//! mailer: what is sent, what is stored, that the answer comes back to the same
//! ticket, and what is refused before anything is written.
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test open_ticket_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use anyhow::Result;
use common::mcp::{local_db_prefix, unique_email};
use mail_parser::MessageParser;
use toolbox::access::{Actor, Writer};
use toolbox::app::{self, MyApp};
use toolbox::auth::{AuthInfo, Membership};
use toolbox::db::{self, prelude::*};
use toolbox::inbound::pipeline;
use toolbox::mail::Handler;
use toolbox::storage::Handler as _;
use toolbox::support::service::tickets::{self, OpenTicketInput};
use toolbox::{dynamodb, mockmail, mockqueue, mockstorage};

type App<M> = MyApp<dynamodb::Handler, M, mockstorage::Storage, mockqueue::Queue>;

/// A support instance with an inbound address, its owner (who sends) and a
/// colleague.
struct World<M: Handler> {
    app: App<M>,
    instance: db::Instance,
    address: String,
    sender: AuthInfo,
    sender_id: String,
    colleague: String,
}

async fn world<M: Handler>(mail: M) -> Option<World<M>> {
    let db = dynamodb::Handler::new(&local_db_prefix().await?, false).await;
    let slug = format!("open-{}", nanoid::nanoid!(8)).to_lowercase();
    let instance = db
        .create_instance(
            "Acme",
            &slug,
            "Acme Support",
            "Thanks, Acme",
            false,
            db::InstanceKind::Support,
        )
        .await
        .unwrap();
    let address = format!("support@{slug}.toolbox.test");
    db.create_inbound_address(&address, &instance.id, db::AddressKind::Exact)
        .await
        .unwrap();
    let mut ids = vec![];
    for (name, role) in [
        ("Sender", db::MembershipRole::Agent),
        ("Colleague", db::MembershipRole::Owner),
    ] {
        let user = db.create_user(&unique_email(name), name).await.unwrap();
        db.create_membership(&user.id, &instance.id, role)
            .await
            .unwrap();
        ids.push(user);
    }
    let dir = std::env::temp_dir().join(format!("toolbox-open-{}", nanoid::nanoid!(8)));
    Some(World {
        app: app::new(
            db,
            mail,
            mockstorage::Storage::with_dir(dir),
            mockqueue::Queue::new(),
            0,
        ),
        sender: member(&ids[0].id, &instance.id),
        sender_id: ids[0].id.clone(),
        colleague: ids[1].email.clone(),
        instance,
        address,
    })
}

fn member(user_id: &str, instance_id: &str) -> AuthInfo {
    AuthInfo::User {
        id: user_id.to_string(),
        memberships: vec![Membership {
            instance_id: instance_id.to_string(),
            is_owner: false,
        }],
        is_superuser: false,
        token_id: None,
        grant_id: None,
    }
}

fn writer(auth: &AuthInfo) -> Writer<'_> {
    Actor::new(Some(auth), false).writer().ok().unwrap()
}

fn email_to(to: &str) -> OpenTicketInput {
    email_to_all(vec![to.to_string()])
}

fn email_to_all(to: Vec<String>) -> OpenTicketInput {
    OpenTicketInput {
        to,
        subject: "Your kiosk".to_string(),
        body: "Is it working again?".to_string(),
        ..OpenTicketInput::default()
    }
}

impl<M: Handler + Send> World<M> {
    async fn upload(&self, filename: &str, bytes: &[u8]) -> String {
        let who = writer(&self.sender);
        let key = tickets::create_new_ticket_attachment_upload(
            &self.app,
            who,
            &self.instance.id,
            filename,
            "text/plain",
        )
        .await
        .unwrap()
        .key;
        self.app
            .storage
            .put_bytes(&key, bytes, "text/plain")
            .await
            .unwrap();
        key
    }

    async fn open(&self, input: OpenTicketInput) -> Result<tickets::OpenedTicket> {
        tickets::open(&self.app, writer(&self.sender), &self.instance.id, input).await
    }

    async fn stored(&self) -> Vec<db::Ticket> {
        let page = db::ListTicketsPage {
            after: None,
            before: None,
            limit: 10,
            descending: true,
        };
        self.app
            .db
            .list_tickets(&self.instance.id, db::TicketListFilter::Visible, page)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn the_email_opens_a_ticket_and_the_answer_goes_into_it() {
    let Some(w) = world(mockmail::Handler::new()).await else {
        return;
    };
    let (customer, cc) = (unique_email("customer"), unique_email("cc"));
    let opened = w
        .open(OpenTicketInput {
            to: vec![format!(" {} ", customer.to_uppercase())],
            cc: vec![cc.clone(), customer.clone()],
            attachment_keys: vec![w.upload("notes.txt", b"what we found").await],
            ..email_to("")
        })
        .await
        .unwrap();
    assert!(opened.email_sent);
    let customer = customer.to_lowercase();
    let cc = cc.to_lowercase();

    // The ticket is the sender's, and what is returned is what was stored.
    let stored = w.stored().await;
    assert_eq!(stored, std::slice::from_ref(&opened.ticket));
    let ticket = &stored[0];
    assert_eq!(ticket.assignee_user_id.as_ref(), Some(&w.sender_id));
    assert_eq!(ticket.requester_emails, std::slice::from_ref(&customer));
    assert_eq!(ticket.cc_emails, std::slice::from_ref(&cc));
    assert!(ticket.has_attachments);

    // One email to the customer, with the file, and one notice to the colleague.
    let sent = w.app.mail.sent_raw();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        (&sent[0].to, &sent[0].cc),
        (&vec![customer.clone()], &vec![cc])
    );
    let email = MessageParser::default().parse(&sent[0].raw).unwrap();
    let from = email.from().unwrap().first().unwrap();
    assert_eq!(from.address(), Some(w.address.as_str()));
    let text = email.body_text(0).unwrap();
    assert!(text.contains("Is it working again?") && text.contains("Thanks, Acme"));
    assert_eq!(email.attachments().len(), 1);
    let file = email.attachments().next().unwrap();
    assert_eq!(file.attachment_name(), Some("notes.txt"));
    assert_eq!(file.decoded().as_ref(), b"what we found");
    assert_eq!(sent[1].to, std::slice::from_ref(&w.colleague));
    assert!(String::from_utf8_lossy(&sent[1].raw).contains("Sender opened a ticket by emailing"));

    // Their answer is on the same ticket.
    let reply_to = email
        .reply_to()
        .unwrap()
        .first()
        .unwrap()
        .address()
        .unwrap();
    let answer = format!(
        "From: {customer}\r\nTo: {reply_to}\r\nSubject: Yes\r\n\
         Message-ID: <{}@example.com>\r\n\r\nIt is, thanks.\r\n",
        nanoid::nanoid!(10)
    );
    let ses_id = format!("ses-{}", nanoid::nanoid!(10));
    pipeline::process_raw_message(&w.app, &ses_id, answer.as_bytes(), None)
        .await
        .unwrap();
    assert_eq!(w.stored().await.len(), 1);
    let messages = w.app.db.list_ticket_messages(&ticket.id).await.unwrap();
    // Written in the same second, so in no particular order; the third is the
    // answer passed on to who was in Cc.
    let of = |kind| messages.iter().filter(move |m| m.kind == kind);
    assert_eq!(messages.len(), 3);
    assert_eq!(of(db::TicketMessageKind::Inbound).count(), 1);
    assert_eq!(of(db::TicketMessageKind::System).count(), 1);
    let first = of(db::TicketMessageKind::Reply).next().unwrap();
    assert_eq!(first.author_user_id.as_ref(), Some(&w.sender_id));
    assert!(first.rfc_message_id.is_some());
    let kept = &first.attachments[0];
    assert_eq!((kept.filename.as_str(), kept.size), ("notes.txt", 13));
    assert_eq!(
        w.app.storage.get_bytes(&kept.s3_key).await.unwrap(),
        b"what we found"
    );
}

#[tokio::test]
async fn a_reply_carries_its_files_too() {
    let Some(w) = world(mockmail::Handler::new()).await else {
        return;
    };
    let ticket = w.open(email_to(&unique_email("customer"))).await.unwrap();
    let id = &ticket.ticket.id;
    let keys = [
        w.upload("a.txt", b"one").await,
        w.upload("b.txt", b"two").await,
    ];
    w.app.mail.clear();
    let reply = tickets::reply(&w.app, writer(&w.sender), id, "Two files", &keys)
        .await
        .unwrap();
    assert_eq!(reply.attachments.len(), 2);
    let sent = w.app.mail.sent_raw();
    let email = MessageParser::default().parse(&sent[0].raw).unwrap();
    let files: Vec<_> = email
        .attachments()
        .map(|a| a.decoded().into_owned())
        .collect();
    assert_eq!(files, [b"one", b"two"]);
}

#[tokio::test]
async fn what_cannot_be_sent_is_refused_with_nothing_written() {
    let Some(w) = world(mockmail::Handler::new()).await else {
        return;
    };
    let ok = unique_email("customer").to_lowercase();
    let bounced = unique_email("bounced").to_lowercase();
    w.app
        .db
        .record_email_suppression(&bounced, db::SuppressionReason::HardBounce, None, 1)
        .await
        .unwrap();
    let big = vec![0; tickets::MAX_EMAILED_BYTES as usize / 2 + 1];
    let halves = vec![w.upload("a.bin", &big).await, w.upload("b.bin", &big).await];
    let with_files = |attachment_keys| OpenTicketInput {
        attachment_keys,
        ..email_to(&ok)
    };
    let refused = [
        ("at least one", email_to_all(vec![])),
        ("not a valid email", email_to("bob")),
        ("own addresses", email_to(&w.address)),
        ("undeliverable", email_to(&bounced)),
        (
            "too many",
            email_to_all((0..21).map(|n| format!("p{n}@example.com")).collect()),
        ),
        (
            "subject",
            OpenTicketInput {
                subject: " ".into(),
                ..email_to(&ok)
            },
        ),
        (
            "body",
            OpenTicketInput {
                body: " ".into(),
                ..email_to(&ok)
            },
        ),
        ("more than 10 MB", with_files(halves.clone())),
        (
            "given twice",
            with_files(vec![halves[0].clone(), halves[0].clone()]),
        ),
        (
            "not a pending upload",
            with_files(vec!["pending/other/x/secret.txt".into()]),
        ),
        (
            "isn't uploaded",
            with_files(vec![format!("pending/{}/x/gone.txt", w.instance.id)]),
        ),
    ];
    for (why, input) in refused {
        let error = format!("{:#}", w.open(input).await.unwrap_err());
        assert!(error.contains(why), "{why}: {error}");
    }

    // Nor by anyone who isn't a member, or from an instance that can't send.
    let outsider = member(&w.sender_id, "another-instance");
    let refused = tickets::open(&w.app, writer(&outsider), &w.instance.id, email_to(&ok)).await;
    assert!(refused.is_err());
    w.app.db.delete_inbound_address(&w.address).await.unwrap();
    let error = w.open(email_to(&ok)).await.unwrap_err().to_string();
    assert!(error.contains("no inbound address"), "{error}");

    assert_eq!(w.stored().await, []);
    assert!(w.app.mail.sent_raw().is_empty());
}

/// A mail provider that is down.
struct Down;

impl Handler for Down {
    async fn send_plain_text(&self, _: &str, _: &str, _: &str) -> Result<()> {
        anyhow::bail!("down")
    }
    async fn send_html(&self, _: &str, _: &str, _: &str) -> Result<()> {
        anyhow::bail!("down")
    }
    async fn send_raw(&self, _: &[u8], _: &[String], _: &[String]) -> Result<String> {
        anyhow::bail!("down")
    }
    async fn send_raw_tagged(
        &self,
        _: &[u8],
        _: &[String],
        _: &[String],
        _: &[(String, String)],
    ) -> Result<String> {
        anyhow::bail!("down")
    }
}

#[tokio::test]
async fn a_failed_send_leaves_the_ticket_open_and_says_so() {
    let Some(w) = world(Down).await else { return };
    let opened = w.open(email_to(&unique_email("customer"))).await.unwrap();
    assert!(!opened.email_sent);
    assert_eq!(w.stored().await, std::slice::from_ref(&opened.ticket));
    let messages = w.app.db.list_ticket_messages(&opened.ticket.id).await;
    let messages = messages.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].body_text.as_deref(),
        Some("Is it working again?")
    );
    assert_eq!(messages[0].rfc_message_id, None);
}
