//! Integration tests for `household::service` called directly — no GraphQL
//! schema, so no field guard runs — against **DynamoDB Local**. Covers:
//!
//!   - every write and every read refuses each kind of caller it should
//!     (nobody, a requester, an integration token, another household's owner,
//!     a superuser, and an agent where it takes an owner), with the right
//!     code, changing nothing;
//!   - an operation naming an instance of another kind says so, plainly, to a
//!     member of it;
//!   - one path through each module, on a read-only connection for the reads.
//!
//! What each operation does in detail is covered through MCP in the
//! `mcp_household*` tests. Every bank row here is made up.
//!
//! # Running this test
//!
//! ```sh
//! make local-up
//! make local-tables
//! cd api
//! set -a && . ../local/local.env && set +a
//! cargo test --test household_service_dynamodb_local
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
use toolbox::household::checklist;
use toolbox::household::enrich::{Field, ReviewReason};
use toolbox::household::issues::Issue;
use toolbox::household::service::accounts::{self, AccountInput};
use toolbox::household::service::enrichment::{self, Confirmation, EnrichmentInput, Proposal};
use toolbox::household::service::links::{self, LinkKind, SplitInput};
use toolbox::household::service::people::{self, PersonInput};
use toolbox::household::service::rules::{self, RuleInput, RuleMatchInput};
use toolbox::household::service::spending::{self, SpendingFilter, SummaryInput};
use toolbox::household::service::transactions::{self, TransactionFilter};
use toolbox::household::service::{balances, events, fx, imports, merchants, review};
use toolbox::household::summary::{Basis, GroupBy};
use toolbox::mockmail;
use toolbox::mockqueue;
use toolbox::mockstorage;

const FROM: &str = "2026-01-01";
const TO: &str = "2026-02-28";

const FX_CSV: &str = "Series ID,FXRUSD\n05-Jan-2026,0.6500\n06-Jan-2026,0.6600\n";

/// A household with one of everything an operation can name.
struct World {
    app: TestApp,
    instance_id: String,
    owner: AuthInfo,
    agent: AuthInfo,
    person: db::HouseholdPerson,
    account: db::HouseholdAccount,
    savings: db::HouseholdAccount,
    merchant: db::HouseholdMerchant,
    event: db::HouseholdEvent,
    rule: db::HouseholdRule,
    check_id: String,
    conflict_id: String,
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

fn member_of(instance_id: &str, is_owner: bool) -> AuthInfo {
    let membership = Membership {
        instance_id: instance_id.into(),
        is_owner,
    };
    user(vec![membership], false)
}

fn read_only(auth: &AuthInfo) -> Actor<'_> {
    Actor::new(Some(auth), true)
}

fn writer(auth: &AuthInfo) -> Writer<'_> {
    Actor::new(Some(auth), false).writer().unwrap()
}

fn person(name: &str) -> PersonInput {
    PersonInput {
        name: name.into(),
        kind: db::HouseholdPersonKind::Adult,
    }
}

fn nab_account(name: &str, number: &str) -> AccountInput {
    AccountInput {
        name: name.into(),
        institution: "nab".into(),
        account_type: db::HouseholdAccountType::Transaction,
        currency: Some("AUD".into()),
        account_number: Some(number.into()),
        card_endings: vec![],
        holder_person_ids: vec![],
        offsets_account_id: None,
        opened_on: None,
        closed_on: None,
        notes: None,
    }
}

/// "GROCER is groceries".
fn grocer_rule() -> RuleInput {
    RuleInput {
        name: "Groceries".into(),
        priority: None,
        disabled: false,
        matcher: grocer(),
        set: EnrichmentInput {
            kind: Some(db::TxnKind::Spend),
            ..Default::default()
        },
    }
}

fn grocer() -> RuleMatchInput {
    RuleMatchInput {
        description_contains: Some("grocer".into()),
        ..Default::default()
    }
}

/// A NAB export of `rows` (`DD Mon YY`, cents, description), oldest first,
/// starting from nothing.
fn nab_csv(number: &str, rows: &[(&str, i64, &str)]) -> String {
    let money = |c: i64| {
        let sign = if c < 0 { "-" } else { "" };
        format!("{sign}{}.{:02}", c.abs() / 100, c.abs() % 100)
    };
    let mut balance = 0;
    let mut lines: Vec<String> = rows
        .iter()
        .map(|(date, cents, details)| {
            balance += cents;
            format!(
                "{date},{},{number},,TRANSFER,{details},{},,,{date}",
                money(*cents),
                money(balance)
            )
        })
        .collect();
    lines.reverse();
    format!(
        "Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,\
         Merchant Name,Processed On\n{}\n",
        lines.join("\n")
    )
}

const EVERYDAY: [(&str, i64, &str); 5] = [
    ("05 Jan 26", 100_000, "SALARY"),
    ("06 Jan 26", -30_000, "GROCER ONE"),
    ("07 Jan 26", -20_000, "TO SAVINGS"),
    ("08 Jan 26", 5_000, "GROCER ONE REFUND"),
    ("02 Feb 26", -1_000, "COFFEE"),
];

async fn setup() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let db = dynamodb::Handler::new(&prefix, false).await;
    let instance = db
        .create_instance(
            &unique("household"),
            &unique("household-slug").to_lowercase(),
            "Household",
            "",
            false,
            db::InstanceKind::Household,
        )
        .await
        .unwrap();
    let id = instance.id;
    let app = app::new(
        db,
        mockmail::Handler::new(),
        mockstorage::Storage::with_dir(std::env::temp_dir().join(unique("household-storage"))),
        mockqueue::Queue::new(),
        0,
    );
    let (owner, agent) = (member_of(&id, true), member_of(&id, false));
    let who = writer(&agent);

    let sam = people::create(&app, who, &id, &person("Sam"))
        .await
        .unwrap();
    let account = accounts::create(&app, who, &id, &nab_account("Everyday", "111222333"))
        .await
        .unwrap();
    let savings = accounts::create(&app, who, &id, &nab_account("Savings", "444555666"))
        .await
        .unwrap();
    let merchant = merchants::create(&app, who, &id, "Grocer").await.unwrap();
    let event = events::create(&app, who, &id, "Trip", None).await.unwrap();

    let everyday = nab_csv("111222333", &EVERYDAY);
    imports::import(&app, who, &account.id, "everyday.csv", &everyday)
        .await
        .unwrap();
    let interest = nab_csv("444555666", &[("07 Jan 26", 20_000, "FROM EVERYDAY")]);
    imports::import(&app, who, &savings.id, "savings.csv", &interest)
        .await
        .unwrap();
    // The bank rewords a description, which is a conflict.
    let reworded = everyday.replace("COFFEE", "COFFEE PTY");
    imports::import(&app, who, &account.id, "reworded.csv", &reworded)
        .await
        .unwrap();
    let conflicts = imports::list_conflicts(&app, *who, &id, false)
        .await
        .unwrap();
    assert_eq!(conflicts.len(), 1);

    let check = balances::record(&app, who, &account.id, "2026-01-08", 55_000, None)
        .await
        .unwrap();
    assert_eq!(check.evaluation.status, db::ReconciliationStatus::Ok);
    let rule = rules::create(&app, who, &id, &grocer_rule()).await.unwrap();
    Some(World {
        app,
        instance_id: id,
        person: sam,
        account,
        savings,
        merchant,
        event,
        rule,
        check_id: check.check.id,
        conflict_id: conflicts[0].id.clone(),
        owner,
        agent,
    })
}

impl World {
    async fn txns(&self) -> Vec<db::HouseholdTxn> {
        let all = TransactionFilter::default();
        let (who, id) = (read_only(&self.agent), &self.instance_id);
        transactions::list(&self.app, who, id, None, FROM, TO, &all)
            .await
            .unwrap()
    }

    /// The id of the transaction with this description.
    async fn txn(&self, description: &str) -> String {
        let txns = self.txns().await;
        let found = txns.iter().find(|t| t.raw_description == description);
        found.expect(description).id.clone()
    }

    /// Everything a write here could change, as text to compare.
    async fn everything(&self) -> String {
        let (app, id, who) = (&self.app, &self.instance_id, read_only(&self.agent));
        format!(
            "{:?}",
            (
                people::list(app, who, id, true).await.unwrap(),
                accounts::list(app, who, id, true, None).await.unwrap(),
                merchants::list(app, who, id).await.unwrap(),
                events::list(app, who, id, true).await.unwrap(),
                rules::list(app, who, id).await.unwrap(),
                balances::list(app, who, id, None).await.unwrap(),
                imports::list_batches(app, who, id, None).await.unwrap(),
                imports::list_conflicts(app, who, id, true).await.unwrap(),
                fx::rates_in_range(app, who, id, FROM, TO, "AUDUSD")
                    .await
                    .unwrap(),
                self.txns().await,
            )
        )
    }
}

fn code(e: &anyhow::Error) -> ErrorCode {
    e.downcast_ref::<ApiError>()
        .map_or(ErrorCode::Internal, |e| e.code)
}

/// What each operation tried answered: `None` for success.
type Attempts = Vec<(&'static str, Option<anyhow::Error>)>;

macro_rules! attempts {
    ($($what:literal => $call:expr),* $(,)?) => {
        vec![$(($what, $call.await.err())),*]
    };
}

fn assert_all(attempts: &Attempts, expected: ErrorCode, who: &str) {
    for (what, got) in attempts {
        assert_eq!(got.as_ref().map(code), Some(expected), "{what} as {who}");
    }
}

/// Every write that names an instance, of `id`, and takes any member.
async fn instance_writes(w: &World, who: Writer<'_>, id: &str) -> Attempts {
    let app = &w.app;
    let (spend, moved, received) = (
        w.txn("GROCER ONE").await,
        w.txn("TO SAVINGS").await,
        w.txn("FROM EVERYDAY").await,
    );
    let refunded = w.txn("GROCER ONE REFUND").await;
    let ids = [spend.clone()];
    let spending = || EnrichmentInput {
        kind: Some(db::TxnKind::Spend),
        ..Default::default()
    };
    let proposals = [Proposal {
        txn_id: spend.clone(),
        values: spending(),
        confidence: 90,
    }];
    let confirmations = [Confirmation {
        txn_id: spend.clone(),
        values: spending(),
        clear: vec![],
    }];
    let half = || SplitInput {
        amount_cents: -15_000,
        note: None,
        values: Default::default(),
    };
    let halves = [half(), half()];
    let expense = db::FinanceLinkKind::Expense;
    attempts![
        "people::create" => people::create(app, who, id, &person("Alex")),
        "accounts::create" => accounts::create(app, who, id, &nab_account("Third", "777888999")),
        "merchants::create" => merchants::create(app, who, id, "Cafe"),
        "events::create" => events::create(app, who, id, "Party", None),
        "events::update" => events::update(app, who, id, &w.event.id, Some("Tour"), None, None),
        "rules::create" => rules::create(app, who, id, &grocer_rule()),
        "rules::apply" => rules::apply(app, who, id),
        "enrichment::propose" => enrichment::propose(app, who, id, &proposals),
        "enrichment::confirm" => enrichment::confirm(app, who, id, &confirmations),
        "review::set_follow_up" => review::set_follow_up(app, who, id, &ids, true, Some("?")),
        "review::set_follow_up, off" => review::set_follow_up(app, who, id, &ids, false, None),
        "links::transfer" => links::transfer(app, who, id, &moved, &received, 90),
        "links::refund" => links::refund(app, who, id, &refunded, &spend, 90),
        "links::unlink" => links::unlink(app, who, id, &moved, LinkKind::Transfer),
        "links::split" => links::split(app, who, id, &spend, &halves, 90),
        "links::link_finance_record" =>
            links::link_finance_record(app, who, id, &spend, expense, "an-expense", 90),
        "links::set_aud_amount" => links::set_aud_amount(app, who, id, &spend, 30_000, 90),
    ]
}

/// Every write that names a record by its id alone.
async fn id_writes(w: &World, who: Writer<'_>) -> Attempts {
    let app = &w.app;
    let csv = nab_csv("111222333", &[("09 Mar 26", -100, "GUM")]);
    let account = w.account.id.as_str();
    let ignore = db::ConflictResolution::Ignore;
    attempts![
        "people::update" => people::update(app, who, &w.person.id, &person("Pat"), true),
        "accounts::update" =>
            accounts::update(app, who, account, &nab_account("Mine", "111222333")),
        "merchants::rename" => merchants::rename(app, who, &w.merchant.id, "Mine"),
        "rules::update" => rules::update(app, who, &w.rule.id, &grocer_rule()),
        "imports::import" => imports::import(app, who, account, "march.csv", &csv),
        "imports::resolve_conflict" =>
            imports::resolve_conflict(app, who, &w.conflict_id, ignore),
        "balances::record" => balances::record(app, who, account, "2026-01-06", 1, None),
        "balances::remove" => balances::remove(app, who, &w.check_id),
    ]
}

/// Every read that names an instance.
async fn instance_reads(w: &World, who: Actor<'_>, id: &str) -> Attempts {
    let (app, all) = (&w.app, TransactionFilter::default());
    let ids = [w.txn("COFFEE").await];
    let summary = by(GroupBy::Category);
    attempts![
        "people::list" => people::list(app, who, id, true),
        "accounts::list" => accounts::list(app, who, id, true, None),
        "merchants::list" => merchants::list(app, who, id),
        "events::list" => events::list(app, who, id, true),
        "fx::rate_on_or_before" => fx::rate_on_or_before(app, who, id, FROM, "AUDUSD"),
        "fx::rates_in_range" => fx::rates_in_range(app, who, id, FROM, TO, "AUDUSD"),
        "imports::list_batches" => imports::list_batches(app, who, id, None),
        "imports::list_conflicts" => imports::list_conflicts(app, who, id, true),
        "imports::coverage" => imports::coverage(app, who, id),
        "imports::checklist" => imports::checklist(app, who, id, None),
        "balances::list" => balances::list(app, who, id, None),
        "transactions::list" => transactions::list(app, who, id, None, FROM, TO, &all),
        "transactions::by_id" => transactions::by_id(app, who, id, &ids),
        "transactions::search_lines" =>
            transactions::search_lines(app, who, id, None, FROM, TO, Some("milk")),
        "transactions::issue_counts" =>
            transactions::issue_counts(app, who, id, None, FROM, TO),
        "review::queue" => review::queue(app, who, id, None, 80, 50),
        "review::unconfirmed" => review::unconfirmed(app, who, id),
        "review::follow_ups" => review::follow_ups(app, who, id),
        "rules::list" => rules::list(app, who, id),
        "rules::matches" => rules::matches(app, who, id, &grocer(), 10),
        "links::transfer_suggestions" =>
            links::transfer_suggestions(app, who, id, FROM, TO, 3, 10),
        "spending::summary" => spending::summary(app, who, id, &summary),
        "spending::lines" => spending::lines(app, who, id, FROM, TO, None, Basis::Paid),
    ]
}

fn by(group_by: GroupBy) -> SummaryInput {
    SummaryInput {
        from: FROM.into(),
        to: TO.into(),
        group_by,
        filter: SpendingFilter::default(),
        basis: Basis::Spread,
    }
}

#[tokio::test]
async fn every_operation_authorises_its_own_caller() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let txn = w.txn("COFFEE").await;
    let before = w.everything().await;

    let requester = AuthInfo::Requester {
        email: "someone@example.com".into(),
        instance_id: id.into(),
    };
    let api_token = AuthInfo::ApiToken {
        token_id: "token".into(),
        instance_id: id.into(),
    };
    let elsewhere = member_of("another-household", true);
    let superuser = user(vec![], true);

    use ErrorCode::{Forbidden, NotFound, Unauthenticated};
    // Who, and what an operation that names a record by id alone answers. One
    // that names the instance is UNAUTHENTICATED for all of them.
    for (name, auth, by_id) in [
        ("nobody", None, Forbidden),
        ("a requester", Some(&requester), Forbidden),
        ("an integration token", Some(&api_token), Forbidden),
        ("another household's owner", Some(&elsewhere), NotFound),
        ("a superuser", Some(&superuser), NotFound),
    ] {
        let who = Actor::new(auth, false);
        let writing = who.writer().unwrap();
        assert_all(
            &instance_writes(&w, writing, id).await,
            Unauthenticated,
            name,
        );
        assert_all(&id_writes(&w, writing).await, by_id, name);
        assert_all(&instance_reads(&w, who, id).await, Unauthenticated, name);
        let import = fx::import(app, writing, id, FX_CSV).await;
        assert_eq!(code(&import.unwrap_err()), Unauthenticated, "{name}");

        let history = enrichment::history(app, who, &txn).await;
        assert_eq!(code(&history.unwrap_err()), by_id, "history as {name}");
        // One record by id: refused to someone who isn't a user, and for a
        // user no different from one that doesn't exist.
        let got = [
            people::get(app, who, &w.person.id)
                .await
                .map(|p| p.is_some()),
            people::get(app, who, "missing").await.map(|p| p.is_some()),
            accounts::get(app, who, &w.account.id)
                .await
                .map(|a| a.is_some()),
        ];
        for got in got {
            match got {
                Ok(found) => assert!(!found && by_id == NotFound, "{name}"),
                Err(e) => assert_eq!((code(&e), by_id), (Forbidden, Forbidden), "{name}"),
            }
        }
    }

    // Exchange rates take an owner.
    let import = fx::import(app, writer(&w.agent), id, FX_CSV).await;
    assert_eq!(code(&import.unwrap_err()), Unauthenticated);
    assert_eq!(w.everything().await, before);

    // A read-only connection can't get a `Writer` at all.
    let refused = read_only(&w.owner).writer().err().unwrap();
    assert_eq!(refused.code, Forbidden);
}

#[tokio::test]
async fn an_instance_of_another_kind_is_said_to_be_one() {
    let Some(w) = setup().await else { return };
    let finance = w
        .app
        .db
        .create_instance(
            &unique("finance"),
            &unique("finance-slug").to_lowercase(),
            "Finance",
            "",
            false,
            db::InstanceKind::Finance,
        )
        .await
        .unwrap()
        .id;
    let before = w.everything().await;
    let member = member_of(&finance, true);
    let who = writer(&member);

    let mut all = instance_writes(&w, who, &finance).await;
    all.extend(instance_reads(&w, *who, &finance).await);
    let import = fx::import(&w.app, who, &finance, FX_CSV).await;
    all.push(("fx::import", import.err()));
    for (what, got) in all {
        let e = got.unwrap_or_else(|| panic!("{what} succeeded"));
        assert_eq!(code(&e), ErrorCode::Internal, "{what}");
        assert!(
            e.to_string().contains("has kind \"finance\""),
            "{what}: {e}"
        );
    }
    assert_eq!(w.everything().await, before);
}

#[tokio::test]
async fn people_accounts_merchants_and_events_are_edited_and_put_away() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let (who, reader) = (writer(&w.agent), read_only(&w.agent));

    people::update(app, who, &w.person.id, &person("Pat"), true)
        .await
        .unwrap();
    assert!(
        people::list(app, reader, id, false)
            .await
            .unwrap()
            .is_empty()
    );
    let pat = people::get(app, reader, &w.person.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((pat.fields.name.as_str(), pat.archived), ("Pat", true));

    let closed = AccountInput {
        closed_on: Some("2026-02-02".into()),
        card_endings: vec!["5037".into()],
        ..nab_account("Old everyday", "111222333")
    };
    accounts::update(app, who, &w.account.id, &closed)
        .await
        .unwrap();
    let open = accounts::list(app, reader, id, false, None).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, w.savings.id);
    let by_card = accounts::list(app, reader, id, true, Some("5037"))
        .await
        .unwrap();
    assert_eq!(by_card.len(), 1);
    assert_eq!(by_card[0].fields.name, "Old everyday");

    merchants::rename(app, who, &w.merchant.id, "Greengrocer")
        .await
        .unwrap();
    let names = merchants::list(app, reader, id).await.unwrap();
    assert_eq!(names[0].name, "Greengrocer");

    events::update(app, who, id, &w.event.id, None, None, Some(true))
        .await
        .unwrap();
    assert!(
        events::list(app, reader, id, false)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(events::list(app, reader, id, true).await.unwrap().len(), 1);
}

#[tokio::test]
async fn imports_are_covered_checked_and_their_conflicts_resolved() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let (who, reader) = (writer(&w.agent), read_only(&w.agent));

    let again = imports::import(
        app,
        who,
        &w.account.id,
        "again.csv",
        &nab_csv("111222333", &EVERYDAY),
    )
    .await
    .unwrap();
    assert!(again.already_imported);
    let batches = imports::list_batches(app, reader, id, Some(&w.account.id))
        .await
        .unwrap();
    assert_eq!(batches.len(), 2);

    let coverage = imports::coverage(app, reader, id).await.unwrap();
    let everyday = coverage.iter().find(|c| c.account.id == w.account.id);
    let everyday = everyday.unwrap();
    assert_eq!(everyday.last_date(), Some("2026-02-02"));
    assert_eq!(everyday.open_conflicts, 1);
    let list = imports::checklist(app, reader, id, None).await.unwrap();
    assert_eq!((list.items.len(), list.due_count), (2, 2));
    assert_eq!(list.items[0].next.status, checklist::Status::Due);

    let supersede = db::ConflictResolution::Supersede;
    imports::resolve_conflict(app, who, &w.conflict_id, supersede)
        .await
        .unwrap();
    w.txn("COFFEE PTY").await;
    assert_eq!(w.txns().await.len(), 6);
    let open = imports::list_conflicts(app, reader, id, false).await;
    assert!(open.unwrap().is_empty());

    let checks = balances::list(app, reader, id, Some(&w.account.id));
    assert_eq!(checks.await.unwrap().len(), 1);
    let removed = balances::remove(app, who, &w.check_id).await.unwrap();
    assert_eq!(removed, w.check_id);
    let checks = balances::list(app, reader, id, None).await.unwrap();
    assert!(checks.is_empty());
}

#[tokio::test]
async fn transactions_are_given_a_meaning_and_added_up() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let (who, reader) = (writer(&w.agent), read_only(&w.agent));
    let (spend, refund) = (w.txn("GROCER ONE").await, w.txn("GROCER ONE REFUND").await);
    let coffee = w.txn("COFFEE").await;

    // A rule, a proposal that gives way to it, and a person's word.
    let preview = rules::matches(app, reader, id, &grocer(), 1).await.unwrap();
    assert_eq!((preview.total, preview.txns.len()), (2, 1));
    let applied = rules::apply(app, who, id).await.unwrap();
    assert_eq!((applied.changed, applied.more), (2, false));
    let proposed = enrichment::propose(
        app,
        who,
        id,
        &[Proposal {
            txn_id: spend.clone(),
            values: EnrichmentInput {
                kind: Some(db::TxnKind::Fee),
                merchant_id: Some(w.merchant.id.clone()),
                ..Default::default()
            },
            confidence: 60,
        }],
    )
    .await
    .unwrap();
    assert_eq!(proposed[0].applied, [Field::Merchant]);
    assert_eq!(proposed[0].skipped, [Field::Kind]);
    let unconfirmed = review::unconfirmed(app, reader, id).await.unwrap();
    assert_eq!(unconfirmed.len(), 2);
    let queue = review::queue(app, reader, id, None, 80, 50).await.unwrap();
    let reason = queue.items.iter().find(|(t, _)| t.id == spend);
    assert_eq!(reason.unwrap().1, ReviewReason::LowConfidence);
    enrichment::confirm(
        app,
        who,
        id,
        &[Confirmation {
            txn_id: spend.clone(),
            values: Default::default(),
            clear: vec![],
        }],
    )
    .await
    .unwrap();
    let history = enrichment::history(app, reader, &spend).await.unwrap();
    assert_eq!(history.len(), 3);

    review::set_follow_up(app, who, id, std::slice::from_ref(&coffee), true, None)
        .await
        .unwrap();
    let flagged = review::follow_ups(app, reader, id).await.unwrap();
    assert_eq!(flagged.len(), 1);
    assert_eq!(flagged[0].id, coffee);

    // The two sides of a transfer are suggested, then linked, once.
    let found = links::transfer_suggestions(app, reader, id, FROM, TO, 3, 10)
        .await
        .unwrap();
    assert_eq!(found.total, 1);
    let (from, to) = (&found.suggestions[0].from.id, &found.suggestions[0].to.id);
    assert!(
        links::transfer(app, who, id, from, to, 90)
            .await
            .unwrap()
            .changed
    );
    assert!(
        !links::transfer(app, who, id, from, to, 90)
            .await
            .unwrap()
            .changed
    );
    let unlinked = links::unlink(app, who, id, to, LinkKind::Transfer);
    assert_eq!(unlinked.await.unwrap().txns.len(), 2);

    let part = |cents, category: &str| SplitInput {
        amount_cents: cents,
        note: None,
        values: EnrichmentInput {
            category: Some(category.into()),
            ..Default::default()
        },
    };
    let halves = [
        part(-10_000, "food.groceries"),
        part(-20_000, "food.eating_out"),
    ];
    let split = links::split(app, who, id, &spend, &halves, 90).await;
    assert_eq!(split.unwrap().applied, [Field::Splits]);

    // The rule made the refund spending: only its lines and the split count.
    let summary = spending::summary(app, reader, id, &by(GroupBy::Merchant))
        .await
        .unwrap();
    assert_eq!(summary.totals.groups.len(), summary.labels.len());
    assert!(summary.labels.contains(&"Grocer".to_string()));
    let lines = spending::lines(app, reader, id, FROM, TO, None, Basis::Spread)
        .await
        .unwrap()
        .lines;
    let spent: i64 = lines
        .iter()
        .filter(|l| l.spending)
        .map(|l| l.amount_cents)
        .sum();
    assert_eq!(spent.abs(), summary.totals.spend_cents.abs());
    let counts = transactions::issue_counts(app, reader, id, None, FROM, TO)
        .await
        .unwrap();
    assert!(counts.iter().any(|(i, n)| *i == Issue::Flagged && *n == 1));

    let grocers = TransactionFilter {
        search: Some("grocer".into()),
        money_in: Some(true),
        ..Default::default()
    };
    let found = transactions::list(app, reader, id, None, FROM, TO, &grocers)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, refund);
    let asked = [coffee.clone(), "missing".into(), spend.clone()];
    let by_id = transactions::by_id(app, reader, id, &asked).await.unwrap();
    let got: Vec<&str> = by_id.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(got, [coffee.as_str(), spend.as_str()]);
}

#[tokio::test]
async fn an_owner_loads_exchange_rates_anyone_reads() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let loaded = fx::import(app, writer(&w.owner), id, FX_CSV).await.unwrap();
    assert_eq!((loaded.imported, loaded.skipped), (2, 0));
    assert_eq!(loaded.last_date.as_deref(), Some("2026-01-06"));
    let reader = read_only(&w.agent);
    let rate = fx::rate_on_or_before(app, reader, id, "2026-01-10", "AUDUSD")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rate.rate, "0.6600");
    let rates = fx::rates_in_range(app, reader, id, FROM, TO, "AUDUSD");
    assert_eq!(rates.await.unwrap().len(), 2);
}
