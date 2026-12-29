//! Integration tests for `finance::service` called directly — no GraphQL
//! schema, so no field guard runs — against **DynamoDB Local**. Covers:
//!
//!   - every write refuses a non-member (`NOT_FOUND`), and a requester, an
//!     API token and nobody at all (`FORBIDDEN`), changing nothing — or, when
//!     it names an instance, all of them with `UNAUTHENTICATED`;
//!   - the reads do the same in their own ways;
//!   - settings refuse an agent and accept an owner or a superuser;
//!   - draft → finalize → send → pay → credit, end to end, and one path
//!     through each other module;
//!   - a read-only caller can't get a `Writer`, but can still download a PDF
//!     or the tax-year workbook.
//!
//! What each operation does in detail is covered over GraphQL in the other
//! finance tests.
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
use toolbox::finance::csv::Export;
use toolbox::finance::report::Basis;
use toolbox::finance::service::clients::{self, ClientInput};
use toolbox::finance::service::credit_notes::{self, CreditNoteInput, ListCreditNotesInput};
use toolbox::finance::service::documents::{self, SendDocumentInput};
use toolbox::finance::service::expenses::{self, ExpenseInput, ListExpensesInput, RebillInput};
use toolbox::finance::service::invoices::{
    self, CreateInvoiceInput, FinalizeInvoiceInput, InvoiceFilter, ListInvoicesInput,
};
use toolbox::finance::service::items::{self, BillableItemInput, ListBillableItemsInput};
use toolbox::finance::service::payments::{self, RecordPaymentInput};
use toolbox::finance::service::projects::{self, ProjectInput};
use toolbox::finance::service::reports::{self, ExportInput, GstReportInput};
use toolbox::finance::service::settings::{
    self, BrandInput, FinanceSettingsInput, NumberFormatInput,
};
use toolbox::mockmail;
use toolbox::mockqueue;
use toolbox::mockstorage;
use toolbox::page::PageRequest;
use toolbox::storage::Handler as _;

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

    let client_id = projects::get(&w.app, *member, &w.project_id)
        .await
        .unwrap()
        .unwrap()
        .client_id;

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
        // Fetching several by id leaves out the ones a user can't see.
        let ids = |id| vec![id, id, "no-such-id"];
        let several = [
            invoices::by_ids(&w.app, actor, ids(&issued.id))
                .await
                .map(|r| r.len()),
            items::by_ids(&w.app, actor, ids(&draft.item_ids[0]))
                .await
                .map(|r| r.len()),
            projects::by_ids(&w.app, actor, ids(&w.project_id))
                .await
                .map(|r| r.len()),
            clients::by_ids(&w.app, actor, ids(&client_id))
                .await
                .map(|r| r.len()),
            settings::get(&w.app, actor, &w.instance_id)
                .await
                .map(|r| r.iter().len()),
        ];
        for found in several {
            if expected == ErrorCode::NotFound {
                assert_eq!(found.unwrap(), 0, "{who}");
            } else {
                assert_eq!(code(&found.unwrap_err()), expected, "{who}");
            }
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

    // A member finds each, once.
    let ids = vec![issued.id.as_str(), &issued.id, "no-such-id", &draft.id];
    let mut found: Vec<_> = invoices::by_ids(&w.app, *member, ids)
        .await
        .unwrap()
        .into_keys()
        .collect();
    let mut both = vec![issued.id.clone(), draft.id.clone()];
    found.sort();
    both.sort();
    assert_eq!(found, both);
    assert!(
        settings::get(&w.app, *member, &w.instance_id)
            .await
            .unwrap()
            .is_some()
    );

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

fn client_input(name: &str) -> ClientInput {
    ClientInput {
        name: name.into(),
        ..Default::default()
    }
}

fn project_input(client_id: &str, name: &str) -> ProjectInput {
    ProjectInput {
        client_id: client_id.into(),
        name: name.into(),
        ..Default::default()
    }
}

/// A $110 purchase with $10 of GST in it.
fn purchase(project_id: Option<&str>) -> ExpenseInput {
    ExpenseInput {
        project_id: project_id.map(Into::into),
        brand_id: None,
        date: "2026-08-05".into(),
        category: db::ExpenseCategory::Materials,
        description: None,
        supplier: Some("Fictional Hardware".into()),
        amount_cents: Some(11_000),
        gst_cents: Some(1_000),
        business_use_percent: None,
        gst_not_claimable: false,
        asset: false,
        distance_km: None,
    }
}

fn trip(distance_km: &str) -> ExpenseInput {
    ExpenseInput {
        category: db::ExpenseCategory::VehicleKm,
        description: Some("Site visit".into()),
        supplier: None,
        amount_cents: None,
        gst_cents: None,
        distance_km: Some(distance_km.into()),
        ..purchase(None)
    }
}

fn brand(name: &str) -> BrandInput {
    BrandInput {
        name: name.into(),
        ..Default::default()
    }
}

fn seller(name: &str) -> FinanceSettingsInput {
    FinanceSettingsInput {
        business_name: name.into(),
        gst_registered: true,
        ..Default::default()
    }
}

fn number_format() -> NumberFormatInput {
    NumberFormatInput {
        invoice_prefix: "INV-".into(),
        credit_note_prefix: "CR-".into(),
        padding: 4,
    }
}

fn gst_period(from: &str, to: &str) -> GstReportInput {
    GstReportInput {
        from: from.into(),
        to: to.into(),
        basis: Basis::Accrual,
        brand_id: None,
    }
}

fn export_of(kind: Export) -> ExportInput {
    ExportInput {
        kind,
        from: "2026-07-01".into(),
        to: "2027-06-30".into(),
        brand_id: None,
    }
}

fn items_of(project_id: &str, first: Option<i32>) -> ListBillableItemsInput {
    ListBillableItemsInput {
        project_id: Some(project_id.into()),
        filter: db::BillableItemFilter::All,
        page: PageRequest { first, after: None },
    }
}

/// Upload and attach a receipt to an expense.
async fn with_receipt(w: &World, who: Writer<'_>, expense_id: &str) -> db::Expense {
    let upload =
        expenses::create_receipt_upload(&w.app, who, expense_id, "receipt.pdf", "application/pdf")
            .await
            .unwrap();
    let app = &w.app;
    app.storage
        .put_bytes(&upload.key, b"%PDF", "application/pdf")
        .await
        .unwrap();
    expenses::attach_receipt(app, who, expense_id, upload.key, "application/pdf")
        .await
        .unwrap()
}

/// The instance's own row, brands and settings included.
async fn instance(w: &World) -> db::Instance {
    let id = w.instance_id.as_str();
    let rows = w.app.db.get_instances(&[id]).await.unwrap();
    rows.into_iter().next().flatten().unwrap()
}

/// `(operation, how it failed)` for each `operation: call`.
macro_rules! errors {
    ($($name:literal: $call:expr),* $(,)?) => {
        vec![$(($name, $call.await.err())),*]
    };
}

/// Every settings change, as `who`.
async fn every_settings_write(
    w: &World,
    who: Writer<'_>,
    brand_id: &str,
) -> Vec<(&'static str, Option<anyhow::Error>)> {
    let (app, id) = (&w.app, w.instance_id.as_str());
    errors![
        "settings": settings::update(app, who, id, seller("Someone Else")),
        "add_brand": settings::add_brand(app, who, id, brand(&unique("brand"))),
        "update_brand": settings::update_brand(app, who, id, brand_id, brand("Renamed"), false),
        "set_next_invoice_number": settings::set_next_invoice_number(app, who, id, 50),
        "set_next_credit_note_number": settings::set_next_credit_note_number(app, who, id, 60),
        "set_number_format": settings::set_number_format(app, who, id, number_format()),
    ]
}

#[tokio::test]
async fn the_other_operations_authorise_their_own_callers() {
    let Some(w) = setup().await else { return };
    let app = &w.app;
    let member = read_write(&w.agent).writer().ok().unwrap();
    let (id, p) = (w.instance_id.as_str(), w.project_id.as_str());
    let project = projects::get(app, *member, p).await.unwrap().unwrap();
    let c = project.client_id.as_str();
    let client = clients::get(app, *member, c).await.unwrap().unwrap();
    let item = items::create(app, member, p, line("1")).await.unwrap();
    let expense = expenses::create(app, member, id, purchase(Some(p)))
        .await
        .unwrap();
    let expense = with_receipt(&w, member, &expense.id).await;
    let (i, e) = (item.id.as_str(), expense.id.as_str());
    let receipt = expense.receipts[0].id.as_str();
    let before = instance(&w).await;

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
    for (who, auth, by_id) in [
        ("a non-member", Some(&elsewhere), ErrorCode::NotFound),
        ("a superuser", Some(&superuser), ErrorCode::NotFound),
        ("a requester", Some(&requester), ErrorCode::Forbidden),
        ("an API token", Some(&api_token), ErrorCode::Forbidden),
        ("nobody", None, ErrorCode::Forbidden),
    ] {
        let actor = Actor::new(auth, false);
        let writer = actor.writer().ok().unwrap();
        let naming_a_record = errors![
            "client": clients::update(app, writer, c, client_input("X"), true),
            "project": projects::update(app, writer, p, project_input(c, "X"), true),
            "new item": items::create(app, writer, p, line("1")),
            "item": items::update(app, writer, i, line("2")),
            "delete item": items::delete(app, writer, i),
            "expense": expenses::update(app, writer, e, purchase(None)),
            "delete expense": expenses::delete(app, writer, e),
            "rebill": expenses::rebill(app, writer, e, RebillInput::default()),
            "receipt upload":
                expenses::create_receipt_upload(app, writer, e, "r.pdf", "application/pdf"),
            "attach": expenses::attach_receipt(app, writer, e, "key".into(), "application/pdf"),
            "remove receipt": expenses::remove_receipt(app, writer, e, receipt),
            "download receipt": expenses::download_receipt(app, actor, e, receipt),
        ];
        let naming_the_instance = errors![
            "new client": clients::create(app, writer, id, client_input("X")),
            "new project": projects::create(app, writer, id, project_input(c, "X")),
            "new expense": expenses::create(app, writer, id, purchase(None)),
            "clients": clients::list(app, actor, id, true),
            "projects": projects::list(app, actor, id, true),
            "items": items::list(app, actor, id, items_of(p, None)),
            "expenses": expenses::list(app, actor, id, ListExpensesInput::default()),
            "vehicle km": expenses::vehicle_km_summary(app, actor, id, Some(2026)),
            "gst": reports::gst(app, actor, id, gst_period("2026-07-01", "2026-09-30")),
            "receivables": reports::receivables(app, actor, id, None),
            "export": reports::export(app, actor, id, export_of(Export::Expenses)),
            "workbook": reports::tax_workbook(app, actor, id, 2026, Basis::Cash),
        ];
        for (errors, expected) in [
            (naming_a_record, by_id),
            (naming_the_instance, ErrorCode::Unauthenticated),
        ] {
            for (operation, error) in errors {
                let error = error.unwrap_or_else(|| panic!("{who} got through {operation}"));
                assert_eq!(code(&error), expected, "{who}, {operation}: {error}");
            }
        }

        let found_client = clients::get(app, actor, c).await;
        let found_project = projects::get(app, actor, p).await;
        if by_id == ErrorCode::NotFound {
            assert_eq!(found_client.unwrap(), None, "{who}");
            assert_eq!(found_project.unwrap(), None, "{who}");
        } else {
            assert_eq!(code(&found_client.unwrap_err()), by_id, "{who}");
            assert_eq!(code(&found_project.unwrap_err()), by_id, "{who}");
        }
    }

    // Settings are for an owner or a superuser: a plain member isn't enough.
    for (who, auth) in [
        ("an agent", Some(&w.agent)),
        ("a non-member", Some(&elsewhere)),
        ("a requester", Some(&requester)),
        ("an API token", Some(&api_token)),
        ("nobody", None),
    ] {
        let writer = Actor::new(auth, false).writer().ok().unwrap();
        for (operation, error) in every_settings_write(&w, writer, "some-brand").await {
            let error = error.unwrap_or_else(|| panic!("{who} got through {operation}"));
            let expected = ErrorCode::Unauthenticated;
            assert_eq!(code(&error), expected, "{who}, {operation}: {error}");
        }
    }

    // None of that changed anything.
    assert_eq!(instance(&w).await, before);
    assert_eq!(
        settings::next_invoice_number(app, &before).await.unwrap(),
        1
    );
    assert_eq!(
        clients::list(app, *member, id, true).await.unwrap(),
        [client]
    );
    assert_eq!(
        projects::list(app, *member, id, true).await.unwrap(),
        [project]
    );
    let items = items::list(app, *member, id, items_of(p, None))
        .await
        .unwrap();
    assert_eq!(
        items.rows.into_iter().map(|r| r.1).collect::<Vec<_>>(),
        [item]
    );
    let expenses = expenses::list(app, *member, id, ListExpensesInput::default())
        .await
        .unwrap();
    let expenses: Vec<_> = expenses.rows.into_iter().map(|r| r.1).collect();
    assert_eq!(expenses, [expense]);
}

#[tokio::test]
async fn an_owner_and_a_superuser_change_the_settings() {
    for is_superuser in [false, true] {
        let Some(w) = setup().await else { return };
        let memberships = if is_superuser {
            vec![]
        } else {
            vec![Membership {
                instance_id: w.instance_id.clone(),
                is_owner: true,
            }]
        };
        let auth = user(memberships, is_superuser);
        let who = read_write(&auth).writer().ok().unwrap();
        let added = settings::add_brand(&w.app, who, &w.instance_id, brand("Second Name"))
            .await
            .unwrap();
        let brand_id = added.brands[0].id.clone();
        for (operation, error) in every_settings_write(&w, who, &brand_id).await {
            assert!(error.is_none(), "{operation}: {error:?}");
        }

        let now = instance(&w).await;
        assert_eq!(now.business_name.as_deref(), Some("Someone Else"));
        // Blank clears it.
        assert_eq!(now.business_email, None);
        assert_eq!(now.number_format.invoice(7), "INV-0007");
        assert_eq!(
            settings::next_invoice_number(&w.app, &now).await.unwrap(),
            50
        );
        let next = settings::next_credit_note_number(&w.app, &now).await;
        assert_eq!(next.unwrap(), 60);
        let backward = settings::set_next_invoice_number(&w.app, who, &now.id, 49).await;
        assert_eq!(code(&backward.unwrap_err()), ErrorCode::Conflict);

        let brands = settings::brands(&now);
        assert_eq!(brands.len(), 3);
        assert_eq!(brands[0].id, db::DEFAULT_BRAND_ID);
        assert_eq!(brands[0].name, "Someone Else");
        assert_eq!(settings::brand(&now, Some(&brand_id)).name, "Renamed");
        assert_eq!(settings::brand(&now, None), brands[0]);
    }
}

#[tokio::test]
async fn a_client_and_its_project_are_edited_and_archived() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let who = read_write(&w.agent).writer().ok().unwrap();
    let client = clients::create(app, who, id, client_input(" New Client "))
        .await
        .unwrap();
    assert_eq!(client.fields.name, "New Client");
    let project = projects::create(app, who, id, project_input(&client.id, "New Job"))
        .await
        .unwrap();
    let all = app.db.list_projects_by_instance(id).await.unwrap();
    let of_client = projects::of_client(&client, &all);
    assert_eq!(of_client.len(), 1);
    assert_eq!(of_client[0], project);

    // Moving it to another brand re-stamps its drafts.
    let owner = user(
        vec![Membership {
            instance_id: id.into(),
            is_owner: true,
        }],
        false,
    );
    let owner = read_write(&owner).writer().ok().unwrap();
    let branded = settings::add_brand(app, owner, id, brand("Second Name"))
        .await
        .unwrap();
    let brand_id = Some(branded.brands[0].id.clone());
    let mut new_line = line("1");
    new_line.unit_price_cents = Some(5_000);
    let draft = invoices::create(app, who, &project.id, draft_of(vec![new_line]))
        .await
        .unwrap();
    assert_eq!(draft.brand_id, None);
    let mut input = project_input(&client.id, "New Job");
    input.brand_id = brand_id.clone();
    let project = projects::update(app, who, &project.id, input, false)
        .await
        .unwrap();
    assert_eq!(project.brand_id, brand_id);
    let draft = invoices::get(app, *who, &draft.id).await.unwrap().unwrap();
    assert_eq!(draft.brand_id, brand_id);

    invoices::finalize(app, who, &draft.id, finalize_on("2026-08-01"))
        .await
        .unwrap();
    expenses::create(app, who, id, purchase(Some(&project.id)))
        .await
        .unwrap();
    let figures = projects::financials(app, &project).await.unwrap();
    assert_eq!(figures.invoiced_cents, 5_000);
    assert_eq!(figures.outstanding_cents, 5_500);
    // Registered for GST, so its cost is what was paid less that.
    assert_eq!(figures.expenses_cents, 10_000);
    assert_eq!(figures.profit_cents, -5_000);

    // An archived client is hidden, and takes no new project.
    let archived = clients::update(app, who, &client.id, client_input("New Client"), true)
        .await
        .unwrap();
    assert!(archived.archived);
    assert_eq!(clients::list(app, *who, id, false).await.unwrap().len(), 1);
    assert_eq!(clients::list(app, *who, id, true).await.unwrap().len(), 2);
    let refused = projects::create(app, who, id, project_input(&client.id, "Another")).await;
    assert!(refused.unwrap_err().to_string().contains("archived"));
}

#[tokio::test]
async fn billable_items_are_edited_listed_and_deleted() {
    let Some(w) = setup().await else { return };
    let (app, p) = (&w.app, w.project_id.as_str());
    let who = read_write(&w.agent).writer().ok().unwrap();
    let item = items::create(app, who, p, line("1")).await.unwrap();
    // The project's default rate.
    assert_eq!(item.unit_price_cents, 10_000);
    let (updated, invoice) = items::update(app, who, &item.id, line("1.5"))
        .await
        .unwrap();
    assert_eq!((updated.amount_cents(), invoice), (15_000, None));

    // On a draft it stays editable, and comes back with that draft.
    let draft = invoices::create(app, who, p, draft_of(vec![line("1")]))
        .await
        .unwrap();
    let billed = draft.item_ids[0].as_str();
    let (_, invoice) = items::update(app, who, billed, line("3")).await.unwrap();
    assert_eq!(invoice.unwrap().id, draft.id);
    let refused = items::delete(app, who, billed).await.unwrap_err();
    assert_eq!(code(&refused), ErrorCode::Conflict);
    let now = invoices::get(app, *who, &draft.id).await.unwrap().unwrap();
    assert_eq!(now.version, draft.version + 1);
    let on_it = invoices::items(app, &now).await.unwrap();
    assert_eq!(on_it[0].quantity_hundredths, 300);

    let first = items::list(app, *who, &w.instance_id, items_of(p, Some(1)))
        .await
        .unwrap();
    assert!(first.has_next_page);
    let mut rest = items_of(p, Some(1));
    rest.page.after = Some(first.rows[0].0.clone());
    let second = items::list(app, *who, &w.instance_id, rest).await.unwrap();
    assert!(!second.has_next_page && second.has_previous_page);
    assert_ne!(first.rows[0].1.id, second.rows[0].1.id);

    assert_eq!(items::delete(app, who, &item.id).await.unwrap(), item.id);
}

#[tokio::test]
async fn an_expense_keeps_receipts_and_is_rebilled_once() {
    let Some(w) = setup().await else { return };
    let (app, id, p) = (&w.app, w.instance_id.as_str(), w.project_id.as_str());
    let who = read_write(&w.agent).writer().ok().unwrap();
    let created = expenses::create(app, who, id, purchase(None))
        .await
        .unwrap();
    let e = created.id.as_str();
    let updated = expenses::update(app, who, e, purchase(Some(p)))
        .await
        .unwrap();
    assert_eq!(updated.fields.project_id.as_deref(), Some(p));

    let kept = with_receipt(&w, who, e).await;
    let receipt = &kept.receipts[0];
    assert_eq!(
        (receipt.filename.as_str(), receipt.size),
        ("receipt.pdf", 4)
    );
    let url = expenses::download_receipt(app, *who, e, &receipt.id).await;
    assert!(url.unwrap().ends_with("/receipt.pdf"));
    let foreign = expenses::attach_receipt(app, who, e, "receipts/x/y/z/r.pdf".into(), "").await;
    assert_eq!(code(&foreign.unwrap_err()), ErrorCode::Forbidden);
    let removed = expenses::remove_receipt(app, who, e, &receipt.id).await;
    assert!(removed.unwrap().receipts.is_empty());

    // Its cost, ex-GST, plus 10%.
    let rebill = || RebillInput {
        markup_percent: Some("10".into()),
        ..Default::default()
    };
    let item = expenses::rebill(app, who, e, rebill()).await.unwrap();
    assert_eq!(item.amount_cents(), 11_000);
    assert_eq!(item.source_expense_id.as_deref(), Some(e));
    for refused in [
        expenses::rebill(app, who, e, rebill()).await.err(),
        expenses::delete(app, who, e).await.err(),
    ] {
        assert_eq!(code(&refused.unwrap()), ErrorCode::Conflict);
    }
    items::delete(app, who, &item.id).await.unwrap();
    assert_eq!(expenses::delete(app, who, e).await.unwrap(), e);

    // The cap is per person: a colleague's trips aren't in it.
    let colleague = user(
        vec![Membership {
            instance_id: id.into(),
            is_owner: false,
        }],
        false,
    );
    let colleague = read_write(&colleague).writer().ok().unwrap();
    for (driver, km) in [(who, "12.5"), (colleague, "100")] {
        expenses::create(app, driver, id, trip(km)).await.unwrap();
    }
    let summary = expenses::vehicle_km_summary(app, *who, id, Some(2026)).await;
    assert_eq!(summary.unwrap().distance_tenths_km, 125);
}

#[tokio::test]
async fn reports_read_the_period_even_on_a_read_only_connection() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let who = read_write(&w.agent).writer().ok().unwrap();
    let (issued, _) = issued_invoice(&w).await;
    expenses::create(app, who, id, purchase(None))
        .await
        .unwrap();

    let read_only = Actor::new(Some(&w.agent), true);
    let gst = reports::gst(app, read_only, id, gst_period("2026-07-01", "2026-09-30"))
        .await
        .unwrap();
    // $220 invoiced less $11 credited; $110 spent.
    assert_eq!(gst.summary.sales_cents, 20_900);
    assert_eq!(gst.summary.net_gst_cents(), 900);
    for (from, to) in [("2026-09-30", "2026-07-01"), ("2020-01-01", "2026-01-01")] {
        let refused = reports::gst(app, read_only, id, gst_period(from, to)).await;
        assert!(refused.is_err(), "{from} to {to}");
    }

    let owing = reports::receivables(app, read_only, id, None)
        .await
        .unwrap();
    assert_eq!(owing.aging.total_cents(), 8_900);
    assert_eq!(owing.invoices[0].id, issued.id);
    assert_eq!(owing.by_client[0].1.fields.name, "Fictional Client");
    let unknown = reports::receivables(app, read_only, id, Some("no-such-brand")).await;
    assert!(unknown.is_err());

    for (kind, contains) in [
        (Export::Invoices, "Fictional Client"),
        (Export::CreditNotes, "CN-001"),
        (Export::Payments, "120.00"),
        (Export::Expenses, "Fictional Hardware"),
    ] {
        let csv = reports::export(app, read_only, id, export_of(kind))
            .await
            .unwrap();
        assert!(csv.contains(contains), "{kind:?}: {csv}");
    }

    // A download, so it needs no `Writer`.
    let url = reports::tax_workbook(app, read_only, id, 2026, Basis::Cash)
        .await
        .unwrap();
    assert!(url.ends_with(".xlsx"), "{url}");
}

/// A total JavaScript can't hold exactly is refused before a line is saved,
/// rather than by finalize, once the number is taken.
#[tokio::test]
async fn an_edited_line_cannot_take_its_invoice_past_the_largest_total() {
    let Some(w) = setup().await else { return };
    let (app, p) = (&w.app, w.project_id.as_str());
    let who = read_write(&w.agent).writer().ok().unwrap();
    let largest = || BillableItemInput {
        unit_price_cents: Some(1_000_000_000),
        ..line("1000000")
    };
    let mut lines: Vec<_> = (0..8).map(|_| largest()).collect();
    lines.push(line("1"));
    let draft = invoices::create(app, who, p, draft_of(lines))
        .await
        .unwrap();
    let small = invoices::items(app, &draft).await.unwrap();
    let small = small.iter().find(|i| i.quantity_hundredths == 100).unwrap();

    let refused = items::update(app, who, &small.id, largest()).await;
    let entered = invoices::add_items(app, who, &draft.id, &[], &[largest()]).await;
    assert_eq!(
        refused.unwrap_err().to_string(),
        entered.unwrap_err().to_string()
    );
    let now = invoices::get(app, *who, &draft.id).await.unwrap().unwrap();
    assert_eq!(now.version, draft.version);
    // The line it replaces doesn't count, and one on no invoice has no total.
    let big = invoices::items(app, &draft).await.unwrap();
    let big = big.iter().find(|i| i.quantity_hundredths > 100).unwrap();
    items::update(app, who, &big.id, largest()).await.unwrap();
}

#[tokio::test]
async fn saving_a_project_again_repairs_a_draft_left_under_its_old_brand() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let who = read_write(&w.agent).writer().ok().unwrap();
    let owner = user(
        vec![Membership {
            instance_id: id.into(),
            is_owner: true,
        }],
        false,
    );
    let owner = read_write(&owner).writer().ok().unwrap();
    let branded = settings::add_brand(app, owner, id, brand("Second Name"))
        .await
        .unwrap();
    let brand_id = branded.brands[0].id.as_str();
    let project = projects::get(app, *who, &w.project_id).await.unwrap();
    let mut input = project_input(&project.unwrap().client_id, "Fictional Job");
    input.brand_id = Some(brand_id.into());
    input.default_unit_price_cents = Some(10_000);
    projects::update(app, who, &w.project_id, input.clone(), false)
        .await
        .unwrap();
    let draft = invoices::create(app, who, &w.project_id, draft_of(vec![line("1")]))
        .await
        .unwrap();
    let kept = invoices::create(app, who, &w.project_id, draft_of(vec![line("1")]))
        .await
        .unwrap();
    // What a failure between the project's write and its drafts' leaves.
    app.db
        .set_draft_invoice_brand(&draft.id, None)
        .await
        .unwrap();

    projects::update(app, who, &w.project_id, input, false)
        .await
        .unwrap();
    let after = invoices::get(app, *who, &draft.id).await.unwrap().unwrap();
    assert_eq!(after.brand_id.as_deref(), Some(brand_id));
    let kept_now = invoices::get(app, *who, &kept.id).await.unwrap().unwrap();
    assert_eq!(kept_now, kept);
}

#[tokio::test]
async fn a_credit_note_outside_a_finance_instance_is_not_there() {
    let Some(w) = setup().await else { return };
    let app = &w.app;
    let (issued, note) = issued_invoice(&w).await;
    let support = app
        .db
        .create_instance(
            &unique("support"),
            &unique("support-slug").to_lowercase(),
            "Support",
            "",
            false,
            db::InstanceKind::Support,
        )
        .await
        .unwrap();
    // Nothing writes one there; the row is planted.
    let stray = db::CreditNote {
        id: unique("note"),
        instance_id: support.id.clone(),
        ..note.clone()
    };
    let planted = app.db.create_credit_note(&stray, issued.version, None);
    assert!(planted.await.unwrap());
    let member = |instance_id: &str| {
        let instance_id = instance_id.to_string();
        user(
            vec![Membership {
                instance_id,
                is_owner: true,
            }],
            false,
        )
    };
    let theirs = member(&support.id);
    let got = credit_notes::get(app, read_write(&theirs), &stray.id).await;
    assert!(got.unwrap().is_none());
    let got = credit_notes::get(app, read_write(&w.agent), &note.id).await;
    assert_eq!(got.unwrap().unwrap().id, note.id);
}
