//! Integration tests for `finance::service` called directly — no GraphQL
//! schema, so no field guard runs — against **DynamoDB Local**. Covers:
//!
//!   - every write refuses a non-member (`NOT_FOUND`), and a requester, an
//!     API token and nobody at all (`FORBIDDEN`), changing nothing;
//!   - the reads do the same in their own ways;
//!   - draft → finalize → send → pay → credit, end to end;
//!   - a read-only caller can't get a `Writer`, but can still download a PDF.
//!
//! What each operation does in detail is covered over GraphQL in
//! `invoices_dynamodb_local.rs` and `finance_ledger_dynamodb_local.rs`.
//!
//! # Running this test
//!
//! ```sh
//! make local-up
//! make local-tables
//! cd api
//! set -a && . ../local/local.env && set +a
//! cargo test --test finance_service_dynamodb_local
//! ```
//!
//! Skips itself when no reachable local DynamoDB is configured, like every
//! other `*_dynamodb_local.rs` file.

mod common;

use common::mcp::{TestApp, local_db_prefix, unique};
use toolbox::access::{Actor, Writer};
use toolbox::app;
use toolbox::auth::{AuthInfo, Membership};
use toolbox::db;
use toolbox::db::prelude::*;
use toolbox::dynamodb;
use toolbox::error::{ApiError, ErrorCode};
use toolbox::finance::service::credit_notes::{self, CreditNoteInput, ListCreditNotesInput};
use toolbox::finance::service::documents::{self, SendDocumentInput};
use toolbox::finance::service::invoices::{
    self, CreateInvoiceInput, FinalizeInvoiceInput, InvoiceFilter, ListInvoicesInput,
};
use toolbox::finance::service::items::BillableItemInput;
use toolbox::finance::service::payments::{self, RecordPaymentInput};
use toolbox::mockmail;
use toolbox::mockqueue;
use toolbox::mockstorage;
use toolbox::page::PageRequest;

struct World {
    app: TestApp,
    instance_id: String,
    project_id: String,
    agent: AuthInfo,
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

/// A finance instance registered for GST, with one project. `None` (skip)
/// without a local DynamoDB.
async fn setup() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let db = dynamodb::Handler::new(&prefix, false).await;
    let instance = db
        .create_instance(
            &unique("service"),
            &unique("service-slug").to_lowercase(),
            "Service",
            "",
            false,
            db::InstanceKind::Finance,
        )
        .await
        .unwrap();
    db.update_instance(
        &instance.id,
        db::InstanceUpdateShape::SetFinanceSettings {
            business_name: Some("Fictional Trades Pty Ltd"),
            business_abn: None,
            business_address: None,
            business_phone: None,
            business_email: Some("accounts@fictional.example"),
            payment_details: None,
            gst_registered: true,
            currency: None,
            payment_terms_days: None,
        },
    )
    .await
    .unwrap();
    let client = db
        .create_client(
            &instance.id,
            &db::ClientFields {
                name: "Fictional Client".into(),
                email: Some("client@example.com".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let project = db
        .create_project(
            &instance.id,
            &db::ProjectFields {
                client_id: client.id,
                name: "Fictional Job".into(),
                default_unit_price_cents: Some(10_000),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let agent = user(
        vec![Membership {
            instance_id: instance.id.clone(),
            is_owner: false,
        }],
        false,
    );
    Some(World {
        app: app::new(
            db,
            mockmail::Handler::new(),
            mockstorage::Storage::with_dir(std::env::temp_dir().join(unique("service-storage"))),
            mockqueue::Queue::new(),
            0,
        ),
        instance_id: instance.id,
        project_id: project.id,
        agent,
    })
}

fn line(quantity: &str) -> BillableItemInput {
    BillableItemInput {
        date: "2026-08-01".into(),
        description: "Work".into(),
        quantity: quantity.into(),
        unit_price_cents: None,
        gst_free: false,
        unit: None,
        discount: false,
    }
}

fn draft_of(new_items: Vec<BillableItemInput>) -> CreateInvoiceInput {
    CreateInvoiceInput {
        item_ids: vec![],
        new_items,
        reference: None,
        notes: None,
    }
}

fn finalize_on(issue_date: &str) -> FinalizeInvoiceInput {
    FinalizeInvoiceInput {
        issue_date: issue_date.into(),
        number: None,
        due_date: None,
    }
}

fn payment(amount_cents: i64) -> RecordPaymentInput {
    RecordPaymentInput {
        date: "2026-08-10".into(),
        amount_cents,
        note: None,
    }
}

/// Credit the whole invoice.
fn credit() -> CreditNoteInput {
    CreditNoteInput {
        issue_date: "2026-08-12".into(),
        reason: "Goodwill".into(),
        lines: None,
        number: None,
    }
}

fn code(e: &anyhow::Error) -> ErrorCode {
    e.downcast_ref::<ApiError>()
        .map_or(ErrorCode::Internal, |e| e.code)
}

/// Every write, as `who`, on a real draft, finalized invoice and credit note.
async fn every_write(
    w: &World,
    who: Writer<'_>,
    draft: &db::Invoice,
    issued: &db::Invoice,
    note: &db::CreditNote,
) -> Vec<(&'static str, Option<anyhow::Error>)> {
    let app = &w.app;
    let (d, i) = (draft.id.as_str(), issued.id.as_str());
    let to_client = SendDocumentInput::default;
    vec![
        (
            "create",
            invoices::create(app, who, &w.project_id, draft_of(vec![line("1")]))
                .await
                .err(),
        ),
        (
            "update_details",
            invoices::update_details(app, who, d, Some("PO"), None)
                .await
                .err(),
        ),
        (
            "add_items",
            invoices::add_items(app, who, d, &[], &[line("1")])
                .await
                .err(),
        ),
        (
            "remove_items",
            invoices::remove_items(app, who, d, &draft.item_ids)
                .await
                .err(),
        ),
        (
            "finalize",
            invoices::finalize(app, who, d, finalize_on("2026-08-01"))
                .await
                .err(),
        ),
        ("delete", invoices::delete(app, who, d).await.err()),
        (
            "set_paid",
            payments::set_paid(app, who, i, Some("2026-08-10"))
                .await
                .err(),
        ),
        (
            "record",
            payments::record(app, who, i, payment(100)).await.err(),
        ),
        (
            "delete payment",
            payments::delete(app, who, i, &issued.payments[0].id)
                .await
                .err(),
        ),
        (
            "issue",
            credit_notes::issue(app, who, i, credit()).await.err(),
        ),
        (
            "send_invoice",
            documents::send_invoice(app, who, i, to_client())
                .await
                .err(),
        ),
        (
            "send_credit_note",
            documents::send_credit_note(app, who, &note.id, to_client())
                .await
                .err(),
        ),
        // Not writes to the type system, but refused the same way.
        (
            "download_invoice_pdf",
            documents::download_invoice_pdf(app, *who, i).await.err(),
        ),
        (
            "download_credit_note_pdf",
            documents::download_credit_note_pdf(app, *who, &note.id)
                .await
                .err(),
        ),
    ]
}

/// The flow every invoice goes through; returns a finalized invoice with one
/// payment and one credit note against it.
async fn issued_invoice(w: &World) -> (db::Invoice, db::CreditNote) {
    let who = read_write(&w.agent).writer().ok().unwrap();
    let app = &w.app;
    let draft = invoices::create(app, who, &w.project_id, draft_of(vec![line("2")]))
        .await
        .unwrap();
    assert_eq!(draft.status, db::InvoiceStatus::Draft);
    assert_eq!(draft.item_ids.len(), 1);

    let issued = invoices::finalize(app, who, &draft.id, finalize_on("2026-08-01"))
        .await
        .unwrap();
    assert_eq!(issued.status, db::InvoiceStatus::Finalized);
    // 2 × $100 at the project's default rate, plus GST.
    assert_eq!(issued.total_cents, Some(22_000));
    assert_eq!(issued.due_date.as_deref(), Some("2026-08-15"));

    let paid = payments::record(app, who, &issued.id, payment(12_000))
        .await
        .unwrap();
    assert_eq!(paid.balance_cents(), 10_000);
    assert_eq!(paid.settled_date, None);

    let mut input = credit();
    input.lines = Some(vec![credit_notes::CreditNoteLineInput {
        description: "Goodwill".into(),
        amount_cents: 1_000,
        gst_free: false,
    }]);
    let note = credit_notes::issue(app, who, &issued.id, input)
        .await
        .unwrap();
    assert_eq!(note.total_cents, 1_100);
    assert_eq!(credit_notes::snapshot(&note).unwrap().total_cents, 1_100);

    // What the operations returned is what was stored.
    let stored = invoices::get(app, *who, &issued.id).await.unwrap().unwrap();
    assert_eq!(stored.payments, paid.payments);
    assert_eq!(stored.balance_cents(), 8_900);
    let snapshot = invoices::snapshot(app, &stored).await.unwrap();
    assert_eq!(snapshot.total_cents, 22_000);
    (stored, note)
}

#[tokio::test]
async fn an_invoice_is_drafted_finalized_paid_credited_and_sent() {
    let Some(w) = setup().await else { return };
    let who = read_write(&w.agent).writer().ok().unwrap();
    let (issued, note) = issued_invoice(&w).await;

    let settled = payments::set_paid(&w.app, who, &issued.id, Some("2026-08-20"))
        .await
        .unwrap();
    assert_eq!(settled.balance_cents(), 0);
    assert_eq!(settled.settled_date.as_deref(), Some("2026-08-20"));

    let sent = documents::send_invoice(&w.app, who, &issued.id, SendDocumentInput::default())
        .await
        .unwrap();
    assert_eq!(sent.sent_to, ["client@example.com"]);
    documents::send_credit_note(&w.app, who, &note.id, SendDocumentInput::default())
        .await
        .unwrap();
    assert_eq!(w.app.mail.sent_raw().len(), 2);
}

#[tokio::test]
async fn every_operation_authorises_its_own_caller() {
    let Some(w) = setup().await else { return };
    let (issued, note) = issued_invoice(&w).await;
    let member = read_write(&w.agent).writer().ok().unwrap();
    let draft = invoices::create(&w.app, member, &w.project_id, draft_of(vec![line("1")]))
        .await
        .unwrap();

    let elsewhere = user(
        vec![Membership {
            instance_id: "another-instance".into(),
            is_owner: true,
        }],
        false,
    );
    let superuser = user(vec![], true);
    let requester = AuthInfo::Requester {
        email: "r@example.com".into(),
        instance_id: w.instance_id.clone(),
    };
    let api_token = AuthInfo::ApiToken {
        token_id: "tok".into(),
        instance_id: w.instance_id.clone(),
    };
    for (who, auth, expected) in [
        ("a non-member", Some(&elsewhere), ErrorCode::NotFound),
        ("a superuser", Some(&superuser), ErrorCode::NotFound),
        ("a requester", Some(&requester), ErrorCode::Forbidden),
        ("an API token", Some(&api_token), ErrorCode::Forbidden),
        ("nobody", None, ErrorCode::Forbidden),
    ] {
        let actor = Actor::new(auth, false);
        let writer = actor.writer().ok().unwrap();
        for (operation, error) in every_write(&w, writer, &draft, &issued, &note).await {
            let error = error.unwrap_or_else(|| panic!("{who} got through {operation}"));
            assert_eq!(code(&error), expected, "{who}, {operation}: {error}");
        }

        // Fetching by id is `None` for a user who can't see it, and an error
        // for anyone who isn't a user; the lists name the instance.
        let invoice = invoices::get(&w.app, actor, &issued.id).await;
        let credit_note = credit_notes::get(&w.app, actor, &note.id).await;
        if expected == ErrorCode::NotFound {
            assert_eq!(invoice.unwrap(), None, "{who}");
            assert_eq!(credit_note.unwrap(), None, "{who}");
        } else {
            assert_eq!(code(&invoice.unwrap_err()), expected, "{who}");
            assert_eq!(code(&credit_note.unwrap_err()), expected, "{who}");
        }
        let id = w.instance_id.as_str();
        for error in [
            invoices::list(&w.app, actor, id, ListInvoicesInput::default())
                .await
                .unwrap_err(),
            credit_notes::list(&w.app, actor, id, ListCreditNotesInput::default())
                .await
                .unwrap_err(),
        ] {
            assert_eq!(code(&error), ErrorCode::Unauthenticated, "{who}");
        }
    }

    // None of that changed or sent anything.
    for before in [&draft, &issued] {
        let now = invoices::get(&w.app, *member, &before.id).await.unwrap();
        let now = now.expect("still there");
        assert_eq!(
            (now.version, now.status, now.item_ids, now.payments),
            (
                before.version,
                before.status,
                before.item_ids.clone(),
                before.payments.clone()
            )
        );
    }
    assert!(w.app.mail.sent_raw().is_empty());
}

#[tokio::test]
async fn invoices_are_listed_a_page_at_a_time() {
    let Some(w) = setup().await else { return };
    let who = read_write(&w.agent).writer().ok().unwrap();
    let mut ids = Vec::new();
    for day in ["2026-08-01", "2026-08-02", "2026-08-03"] {
        let draft = invoices::create(&w.app, who, &w.project_id, draft_of(vec![line("1")]))
            .await
            .unwrap();
        invoices::finalize(&w.app, who, &draft.id, finalize_on(day))
            .await
            .unwrap();
        ids.push(draft.id);
    }
    ids.reverse(); // newest first

    let page = |after: Option<String>| ListInvoicesInput {
        project_id: Some(w.project_id.clone()),
        filter: InvoiceFilter::Unpaid,
        page: PageRequest {
            first: Some(2),
            after,
        },
        ..Default::default()
    };
    let first = invoices::list(&w.app, *who, &w.instance_id, page(None))
        .await
        .unwrap();
    assert!(first.has_next_page && !first.has_previous_page);
    let cursor = first.rows.last().unwrap().0.clone();
    let second = invoices::list(&w.app, *who, &w.instance_id, page(Some(cursor)))
        .await
        .unwrap();
    assert!(!second.has_next_page && second.has_previous_page);
    let listed: Vec<String> = first
        .rows
        .into_iter()
        .chain(second.rows)
        .map(|(_, i)| i.id)
        .collect();
    assert_eq!(listed, ids);
}

#[tokio::test]
async fn a_read_only_caller_reads_and_downloads_but_never_writes() {
    let Some(w) = setup().await else { return };
    let (issued, note) = issued_invoice(&w).await;
    let member = read_write(&w.agent).writer().ok().unwrap();
    let draft = invoices::create(&w.app, member, &w.project_id, draft_of(vec![line("1")]))
        .await
        .unwrap();

    let read_only = Actor::new(Some(&w.agent), true);
    let refused = read_only.writer().err().expect("no Writer");
    assert_eq!(refused.code, ErrorCode::Forbidden);

    // Rendered and cached by the first call, served from the cache by the
    // second.
    let url = documents::download_invoice_pdf(&w.app, read_only, &issued.id)
        .await
        .unwrap();
    assert!(url.ends_with(".pdf"), "{url}");
    let again = documents::download_invoice_pdf(&w.app, read_only, &issued.id)
        .await
        .unwrap();
    assert_eq!(again, url);
    let stored = invoices::get(&w.app, read_only, &issued.id).await.unwrap();
    assert!(stored.unwrap().pdf_s3_key.is_some());

    let url = documents::download_invoice_pdf(&w.app, read_only, &draft.id)
        .await
        .unwrap();
    assert!(url.ends_with("/Invoice-DRAFT.pdf"), "{url}");
    let url = documents::download_credit_note_pdf(&w.app, read_only, &note.id)
        .await
        .unwrap();
    assert!(url.contains("Credit-Note-"), "{url}");
}
