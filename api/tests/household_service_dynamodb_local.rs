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
use toolbox::app::{self, HasStorage};
use toolbox::auth::{AuthInfo, Membership};
use toolbox::db;
use toolbox::db::prelude::*;
use toolbox::dynamodb;
use toolbox::error::{ApiError, ErrorCode};
use toolbox::household::checklist;
use toolbox::household::enrich::{Field, ReviewReason};
use toolbox::household::issues::Issue;
use toolbox::household::portfolio::{EventKind, parse_units};
use toolbox::household::service::accounts::{self, AccountInput};
use toolbox::household::service::enrichment::{self, Confirmation, EnrichmentInput, Proposal};
use toolbox::household::service::links::{self, LinkKind, SplitInput};
use toolbox::household::service::people::{self, PersonInput};
use toolbox::household::service::portfolio::{
    self, EventInput, HoldingInput, NewEvent, PriceInput,
};
use toolbox::household::service::provisional::{self, ProvisionalInput, ProvisionalUpdate};
use toolbox::household::service::receipts::{self, DetailsInput, ItemGroup, ItemInput};
use toolbox::household::service::rules::{self, RuleInput, RuleMatchInput};
use toolbox::household::service::spending::{self, SpendingFilter, SummaryInput};
use toolbox::household::service::transactions::{self, TransactionFilter};
use toolbox::household::service::{balances, events, fx, imports, merchants, review};
use toolbox::household::summary::{Basis, GroupBy};
use toolbox::mockmail;
use toolbox::mockqueue;
use toolbox::mockstorage;
use toolbox::storage::Handler as _;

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
    /// On "GROCER ONE", with a file and two lines.
    receipt_id: String,
    /// Open, dated before [`FROM`].
    provisional_id: String,
    /// The person's, with one purchase.
    holding_id: String,
    buy_id: String,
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

/// "SHOP", 12.50, from no known account.
fn purchase(date: &str) -> ProvisionalInput {
    ProvisionalInput {
        account_id: None,
        date: date.into(),
        amount_cents: -1_250,
        currency: Some("AUD".into()),
        description: "SHOP".into(),
        source_ref: None,
    }
}

fn details(text: &str) -> DetailsInput {
    DetailsInput {
        text: Some(text.into()),
        ..Default::default()
    }
}

fn line(name: &str, amount_cents: i64) -> ItemInput {
    ItemInput {
        kind: db::ReceiptLineKind::Product,
        name: name.into(),
        quantity: None,
        unit: None,
        unit_price_cents: None,
        amount_cents,
    }
}

fn holding_of(person_id: &str, symbol: &str) -> HoldingInput {
    HoldingInput {
        symbol: symbol.into(),
        name: symbol.into(),
        currency: None,
        owner_person_ids: vec![person_id.into()],
        account_id: None,
        notes: None,
    }
}

fn trade(kind: EventKind, date: &str, units: &str, unit_price: &str) -> EventInput {
    EventInput {
        kind,
        date: date.into(),
        units: Some(units.into()),
        unit_price: Some(unit_price.into()),
        amount_cents: None,
        fees_cents: None,
        parcels: vec![],
        new_units: None,
        old_units: None,
        person_ids: vec![],
        franked_cents: None,
        franking_credit_cents: None,
        tax_withheld_cents: None,
        fx_rate: None,
        note: None,
    }
}

fn price(unit_price: &str) -> PriceInput {
    PriceInput {
        symbol: "VAS.AX".into(),
        date: "2026-01-31".into(),
        unit_price: unit_price.into(),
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

    let imported = TransactionFilter {
        description_contains: Some("grocer one".into()),
        money_in: Some(false),
        ..Default::default()
    };
    let shop = transactions::list(&app, *who, &id, None, FROM, TO, &imported)
        .await
        .unwrap();
    // "hello", as a photo.
    let (jpeg, said) = ("image/jpeg", details("Apples and a cake"));
    let photo = Some(&said);
    let receipt = receipts::upload_inline(
        &app,
        who,
        &id,
        &shop[0].id,
        "r.jpg",
        jpeg,
        "aGVsbG8=",
        photo,
    )
    .await
    .unwrap();
    let receipt_id = receipt.receipt.id;
    let lines = [line("Red apples", 20_000), line("Cake", 10_000)];
    receipts::set_items(&app, who, &id, &receipt_id, &lines, 30_000)
        .await
        .unwrap();
    let entered = provisional::create(&app, who, &id, &purchase("2025-12-01"), None, None, false)
        .await
        .unwrap();
    let holding = portfolio::create(&app, who, &id, &holding_of(&sam.id, "VAS.AX"))
        .await
        .unwrap();
    let holding_id = holding.holding.id;
    let buy = NewEvent {
        holding_id: holding_id.clone(),
        event: trade(EventKind::Buy, "2024-08-01", "10", "80"),
    };
    let bought = portfolio::add_events(&app, who, &id, &[buy], false)
        .await
        .unwrap();
    Some(World {
        receipt_id,
        provisional_id: entered.transaction.unwrap().id,
        holding_id,
        buy_id: bought[0].holding.events[0].id.clone(),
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
                (
                    receipts::list(app, who, id, &[self.txn("GROCER ONE").await])
                        .await
                        .unwrap(),
                    receipts::counts(app, who, id).await.unwrap(),
                    provisional::list(app, who, id).await.unwrap(),
                    portfolio::overview(app, who, id, None).await.unwrap(),
                ),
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
    let (receipt, entered) = (w.receipt_id.as_str(), w.provisional_id.as_str());
    let (pdf, note) = ("application/pdf", details("A receipt"));
    let lines = [line("Everything", 30_000)];
    let apples = [ItemGroup {
        lines: vec![1],
        note: None,
        values: spending(),
    }];
    let cheaper = ProvisionalUpdate {
        amount_cents: Some(-1_200),
        ..Default::default()
    };
    let holding = holding_of(&w.person.id, "BHP.AX");
    let sale = [NewEvent {
        holding_id: w.holding_id.clone(),
        event: trade(EventKind::Sell, "2025-09-01", "4", "90"),
    }];
    let prices = [price("100")];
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
        "receipts::create_upload" =>
            receipts::create_upload(app, who, id, Some(&spend), "r.pdf", pdf),
        "receipts::attach" =>
            receipts::attach(app, who, id, &spend, None, None, Some(&note)),
        "receipts::upload_inline" =>
            receipts::upload_inline(app, who, id, &spend, "r.pdf", pdf, "aGVsbG8=", None),
        "receipts::update" => receipts::update(app, who, id, receipt, &note),
        "receipts::remove" => receipts::remove(app, who, id, receipt),
        "receipts::set_items" => receipts::set_items(app, who, id, receipt, &lines, 30_000),
        "receipts::split_by_items" =>
            receipts::split_by_items(app, who, id, &spend, receipt, &apples, None, false, 90),
        "provisional::create" =>
            provisional::create(app, who, id, &purchase("2025-12-02"), None, None, true),
        "provisional::update" => provisional::update(app, who, id, entered, &cheaper),
        "provisional::match_to" =>
            provisional::match_to(app, who, id, entered, &spend, 90, true),
        "provisional::unmatch" => provisional::unmatch(app, who, id, entered),
        "provisional::void" => provisional::void(app, who, id, entered, None),
        "portfolio::create" => portfolio::create(app, who, id, &holding),
        "portfolio::add_events" => portfolio::add_events(app, who, id, &sale, false),
        "portfolio::set_prices" => portfolio::set_prices(app, who, id, &prices),
    ]
}

/// Every write that names a record by its id alone.
async fn id_writes(w: &World, who: Writer<'_>) -> Attempts {
    let app = &w.app;
    let csv = nab_csv("111222333", &[("09 Mar 26", -100, "GUM")]);
    let account = w.account.id.as_str();
    let ignore = db::ConflictResolution::Ignore;
    let (holding, buy) = (w.holding_id.as_str(), w.buy_id.as_str());
    let renamed = holding_of(&w.person.id, "VAS.AX");
    let dearer = trade(EventKind::Buy, "2024-08-01", "10", "81");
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
        "portfolio::update" => portfolio::update(app, who, holding, &renamed),
        "portfolio::update_event" =>
            portfolio::update_event(app, who, holding, buy, &dearer),
        "portfolio::remove_event" => portfolio::remove_event(app, who, holding, buy),
        "portfolio::delete" => portfolio::delete(app, who, holding),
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
        "receipts::list" => receipts::list(app, who, id, &ids),
        "receipts::counts" => receipts::counts(app, who, id),
        "receipts::get" => receipts::get(app, who, id, &w.receipt_id),
        "receipts::file" => receipts::file(app, who, id, &w.receipt_id, true),
        "receipts::search_items" =>
            receipts::search_items(app, who, id, "apples", None, None, None),
        "provisional::list" => provisional::list(app, who, id),
        "portfolio::overview" => portfolio::overview(app, who, id, None),
        "portfolio::tax_year" => portfolio::tax_year(app, who, id, 2025, None),
        "portfolio::workbook" => portfolio::workbook(app, who, id, 2025, None),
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
            portfolio::get(app, who, &w.holding_id)
                .await
                .map(|h| h.is_some()),
            portfolio::get(app, who, "missing")
                .await
                .map(|h| h.is_some()),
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

#[tokio::test]
async fn a_receipt_is_kept_read_searched_and_split_by() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let (who, reader) = (writer(&w.agent), read_only(&w.agent));
    let AuthInfo::User { id: agent_id, .. } = &w.agent else {
        unreachable!()
    };
    let (shop, coffee) = (w.txn("GROCER ONE").await, w.txn("COFFEE").await);

    // Uploaded out of band, before anything says which transaction it is for.
    let upload = receipts::create_upload(app, who, id, None, "till.txt", "text/plain")
        .await
        .unwrap();
    assert!(upload.key.starts_with(&format!("household-receipts/{id}/")));
    let attach = |key: String| async move {
        let coffee = coffee.as_str();
        receipts::attach(app, who, id, coffee, Some(&key), Some("text/plain"), None).await
    };
    let early = attach.clone()(upload.key.clone()).await.unwrap_err();
    assert!(early.to_string().contains("hasn't finished uploading"));
    app.storage()
        .put_bytes(&upload.key, b"Coffee 10.00", "text/plain")
        .await
        .unwrap();
    let elsewhere = attach.clone()("household-receipts/other/x/till.txt".into()).await;
    assert_eq!(code(&elsewhere.unwrap_err()), ErrorCode::Forbidden);
    let till = attach.clone()(upload.key.clone()).await.unwrap().receipt;
    assert_eq!(till.created_by_user_id.as_ref(), Some(agent_id));
    let twice = attach(upload.key).await.unwrap_err();
    assert_eq!(code(&twice), ErrorCode::Conflict);

    let counts = receipts::counts(app, reader, id).await.unwrap();
    assert_eq!(counts.len(), 2);
    assert!(counts.iter().all(|(_, n)| *n == 1));
    let photo = receipts::file(app, reader, id, &w.receipt_id, true)
        .await
        .unwrap();
    assert_eq!(photo.content.as_deref(), Some(b"hello".as_slice()));
    assert!(photo.view_url.unwrap().ends_with("#inline"));
    let text = receipts::file(app, reader, id, &till.id, false)
        .await
        .unwrap();
    assert_eq!((text.content, text.view_url), (None, None));

    let found = receipts::search_items(app, reader, id, "APPLES red", Some(FROM), Some(TO), None)
        .await
        .unwrap();
    assert_eq!((found.total, found.items.len()), (1, 1));
    assert_eq!(found.items[0].txn_id, shop);
    assert_eq!(found.items[0].item.date, "2026-01-06");

    let cake = [ItemGroup {
        lines: vec![2],
        note: Some("Cake".into()),
        values: EnrichmentInput {
            category: Some("food.eating_out".into()),
            ..Default::default()
        },
    }];
    let rest = Some("Fruit");
    let split =
        receipts::split_by_items(app, who, id, &shop, &w.receipt_id, &cake, rest, false, 90)
            .await
            .unwrap();
    assert_eq!((split.receipt_total_cents, split.scaled), (30_000, false));
    let parts = split.result.txn.enrichment.splits;
    let amounts: Vec<i64> = parts.iter().map(|p| p.amount_cents).collect();
    assert_eq!(amounts, [-10_000, -20_000]);

    // The total belongs to the lines, so it can't be dropped on its own.
    let refused = receipts::update(app, who, id, &w.receipt_id, &details("Fruit")).await;
    assert!(refused.unwrap_err().to_string().contains("add up"));
    let updated = receipts::update(app, who, id, &till.id, &details("Coffee"))
        .await
        .unwrap();
    assert_eq!(updated.receipt.details.text.as_deref(), Some("Coffee"));

    receipts::remove(app, who, id, &w.receipt_id).await.unwrap();
    let gone = receipts::get(app, reader, id, &w.receipt_id).await;
    assert_eq!(code(&gone.unwrap_err()), ErrorCode::NotFound);
    assert!(
        receipts::list(app, reader, id, &[shop])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_provisional_purchase_is_corrected_matched_and_voided() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let (who, reader) = (writer(&w.agent), read_only(&w.agent));
    let coffee = w.txn("COFFEE").await;

    // The bank already has it: nothing is created unless asked, and the same
    // source again is the same transaction.
    let bought = ProvisionalInput {
        amount_cents: -1_000,
        source_ref: Some("order-1".into()),
        ..purchase("2026-02-01")
    };
    let stopped = provisional::create(app, who, id, &bought, None, None, false)
        .await
        .unwrap();
    assert!(!stopped.created && stopped.transaction.is_none());
    assert_eq!(stopped.candidates[0].id, coffee);
    let values = EnrichmentInput {
        kind: Some(db::TxnKind::Spend),
        ..Default::default()
    };
    let unsure = provisional::create(app, who, id, &bought, Some(&values), None, true).await;
    let unsure = unsure.unwrap_err().to_string();
    assert!(unsure.contains("confidence is required"), "{unsure}");
    let made = provisional::create(app, who, id, &bought, Some(&values), Some(90), true)
        .await
        .unwrap();
    assert!(made.created);
    let made = made.transaction.unwrap();
    let again = provisional::create(app, who, id, &bought, None, None, true)
        .await
        .unwrap();
    assert!(again.already_exists && !again.created);
    assert_eq!(again.transaction.unwrap().id, made.id);

    let open = provisional::list(app, reader, id).await.unwrap();
    assert_eq!(open.len(), 2);
    assert_eq!(open[1].candidates[0].id, coffee);

    // Moving it to an account doesn't touch its currency.
    let moved = ProvisionalUpdate {
        account_id: Some(w.account.id.clone()),
        description: Some("Coffee shop".into()),
        ..Default::default()
    };
    let moved = provisional::update(app, who, id, &made.id, &moved)
        .await
        .unwrap();
    assert_eq!(moved.account_id.as_ref(), Some(&w.account.id));
    assert_eq!(
        (moved.currency.as_str(), moved.amount_cents),
        ("AUD", -1_000)
    );

    let matched = provisional::match_to(app, who, id, &made.id, &coffee, 90, false)
        .await
        .unwrap();
    assert!(matched.changed);
    assert_eq!(matched.taken, [Field::Kind]);
    assert!(matched.provisional.superseded_at.is_some());
    let repeat = provisional::match_to(app, who, id, &made.id, &coffee, 90, false);
    assert!(!repeat.await.unwrap().changed);
    let held = provisional::void(app, who, id, &made.id, None).await;
    assert!(held.unwrap_err().to_string().contains("unmatch it first"));

    let undone = provisional::unmatch(app, who, id, &made.id).await.unwrap();
    assert_eq!(undone.transaction.id, coffee);
    assert_eq!(undone.transaction.enrichment.kind, None);
    let voided = provisional::void(app, who, id, &made.id, Some("Mistake"))
        .await
        .unwrap();
    assert!(voided.manual.unwrap().voided_at.is_some());
    let open = provisional::list(app, reader, id).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].transaction.id, w.provisional_id);
}

#[tokio::test]
async fn a_holding_is_traded_priced_corrected_and_deleted() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let (who, reader) = (writer(&w.agent), read_only(&w.agent));
    let sell = |date: &str, units: &str| NewEvent {
        holding_id: w.holding_id.clone(),
        event: trade(EventKind::Sell, date, units, "90"),
    };

    // More than is held: nothing is kept, the good entry included.
    let both = [sell("2025-09-01", "4"), sell("2025-09-02", "7")];
    let refused = portfolio::add_events(app, who, id, &both, false).await;
    refused.unwrap_err();
    let before = portfolio::get(app, reader, &w.holding_id).await.unwrap();
    assert_eq!(before.unwrap().holding.events.len(), 1);
    portfolio::add_events(app, who, id, &both[..1], false)
        .await
        .unwrap();
    let repeat = portfolio::add_events(app, who, id, &both[..1], false).await;
    let repeat = repeat.unwrap_err().to_string();
    assert!(repeat.contains("already recorded"), "{repeat}");

    let priced = portfolio::set_prices(app, who, id, &[price("100")])
        .await
        .unwrap();
    assert_eq!(priced.len(), 1);
    assert_eq!(priced[0].position.figures.market_value_cents, Some(60_000));
    assert_eq!(priced[0].held_twelve_months, [[true]]);
    let seen = portfolio::overview(app, reader, id, Some(&w.person.id))
        .await
        .unwrap();
    assert_eq!((seen.holdings.len(), seen.groups.len()), (1, 1));
    assert_eq!(seen.totals.realised_cents, 4_000);
    let nobody = portfolio::overview(app, reader, id, Some("nobody")).await;
    assert!(nobody.unwrap().holdings.is_empty());

    let year = portfolio::tax_year(app, reader, id, 2025, None)
        .await
        .unwrap();
    assert_eq!((year.year, year.gains.len()), (2025, 1));
    assert_eq!(year.gains[0].gain_cents, 4_000);
    // Only a rendering is written, so a read-only connection may have it.
    let link = portfolio::workbook(app, reader, id, 2025, Some(&w.person.id))
        .await
        .unwrap();
    assert!(link.contains(&format!("exports/{id}/")), "{link}");

    let fixed = trade(EventKind::Buy, "2024-08-01", "10", "70");
    let fixed = portfolio::update_event(app, who, &w.holding_id, &w.buy_id, &fixed)
        .await
        .unwrap();
    assert_eq!(fixed.position.figures.realised_cents, 8_000);
    let needed = portfolio::remove_event(app, who, &w.holding_id, &w.buy_id).await;
    needed.unwrap_err();
    let kept = portfolio::delete(app, who, &w.holding_id).await;
    assert_eq!(code(&kept.unwrap_err()), ErrorCode::Conflict);
    let sale = &fixed.holding.events[1].id;
    let unsold = portfolio::remove_event(app, who, &w.holding_id, sale)
        .await
        .unwrap();
    assert_eq!(unsold.position.replay.units(), parse_units("10").unwrap());

    let mut renamed = holding_of(&w.person.id, "VAS.AX");
    renamed.name = "Australian shares".into();
    let renamed = portfolio::update(app, who, &w.holding_id, &renamed)
        .await
        .unwrap();
    assert_eq!(renamed.holding.fields.name, "Australian shares");
    portfolio::remove_event(app, who, &w.holding_id, &w.buy_id)
        .await
        .unwrap();
    let deleted = portfolio::delete(app, who, &w.holding_id).await.unwrap();
    assert_eq!(deleted, w.holding_id);
    let gone = portfolio::get(app, reader, &w.holding_id).await.unwrap();
    assert!(gone.is_none());
}

#[tokio::test]
async fn a_receipts_lines_are_dated_as_it_is() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let (who, reader) = (writer(&w.agent), read_only(&w.agent));
    let find = |day: &'static str| async move {
        let found = receipts::search_items(app, reader, id, "apples", Some(day), Some(day), None);
        found.await.unwrap().total
    };
    let dated = |purchased_on: Option<&str>| DetailsInput {
        purchased_on: purchased_on.map(str::to_string),
        total_cents: Some(30_000),
        ..details("Apples and a cake")
    };
    // By its transaction until it says otherwise.
    assert_eq!(find("2026-01-06").await, 1);
    let updated = receipts::update(app, who, id, &w.receipt_id, &dated(Some("2026-01-04")))
        .await
        .unwrap();
    assert!(updated.items.iter().all(|i| i.date == "2026-01-04"));
    assert_eq!((find("2026-01-06").await, find("2026-01-04").await), (0, 1));
    let kept = receipts::get(app, reader, id, &w.receipt_id).await.unwrap();
    assert_eq!(kept.items, updated.items);
    assert_eq!(kept.receipt.item_count, 2);

    receipts::update(app, who, id, &w.receipt_id, &dated(None))
        .await
        .unwrap();
    assert_eq!((find("2026-01-06").await, find("2026-01-04").await), (1, 0));
}

#[tokio::test]
async fn a_full_transaction_takes_no_file() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let who = writer(&w.agent);
    let coffee = w.txn("COFFEE").await;
    for n in 0..db::MAX_HOUSEHOLD_RECEIPTS {
        let said = details(&format!("Receipt {n}"));
        receipts::attach(app, who, id, &coffee, None, None, Some(&said))
            .await
            .unwrap();
    }
    // Each file has a directory of its own, beside where this one would go.
    let upload = receipts::create_upload(app, who, id, None, "r.txt", "text/plain")
        .await
        .unwrap();
    let path = upload.upload_url.trim_start_matches("file://");
    let path = std::path::Path::new(path.split(['#', '?']).next().unwrap());
    let all = path.ancestors().nth(2).unwrap();
    let files = || std::fs::read_dir(all).unwrap().count();
    let before = files();
    let text = "text/plain";
    let full =
        receipts::upload_inline(app, who, id, &coffee, "r.txt", text, "aGVsbG8=", None).await;
    assert!(full.unwrap_err().to_string().contains("at most"));
    assert_eq!(files(), before);
}

#[tokio::test]
async fn a_match_counts_only_the_receipts_still_there() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let who = writer(&w.agent);
    let coffee = w.txn("COFFEE").await;
    let bought = ProvisionalInput {
        amount_cents: -1_000,
        ..purchase("2026-02-01")
    };
    let made = provisional::create(app, who, id, &bought, None, None, true)
        .await
        .unwrap();
    let made = made.transaction.unwrap().id;
    for text in ["Coffee", "The wrong one"] {
        let receipt = receipts::attach(app, who, id, &made, None, None, Some(&details(text)))
            .await
            .unwrap();
        if text != "Coffee" {
            receipts::remove(app, who, id, &receipt.receipt.id)
                .await
                .unwrap();
        }
    }
    let matched = provisional::match_to(app, who, id, &made, &coffee, 90, false)
        .await
        .unwrap();
    assert_eq!(matched.receipts_moved, 1);
    let undone = provisional::unmatch(app, who, id, &made).await.unwrap();
    assert_eq!(undone.receipts_moved, 1);
}

/// They reach GraphQL and MCP clients alike, so they name neither's operations.
#[tokio::test]
async fn refusals_are_worded_for_every_client() {
    let Some(w) = setup().await else { return };
    let (app, id) = (&w.app, w.instance_id.as_str());
    let who = writer(&w.agent);
    let shop = w.txn("GROCER ONE").await;
    let big = "A".repeat(2 * 1024 * 1024);
    let (name, text) = ("r.txt", "text/plain");
    let refusals = [
        receipts::upload_inline(app, who, id, &shop, name, text, &big, None)
            .await
            .unwrap_err(),
        receipts::upload_inline(app, who, id, &shop, name, text, "?", None)
            .await
            .unwrap_err(),
        receipts::update(app, who, id, &w.receipt_id, &details("x"))
            .await
            .unwrap_err(),
    ];
    for refusal in refusals.map(|e| e.to_string()) {
        assert!(!refusal.contains("ousehold"), "{refusal}");
        assert!(!refusal.contains("Base64"), "{refusal}");
    }

    let half = EnrichmentInput {
        spread: Some(toolbox::household::service::enrichment::SpreadInput {
            from: Some("2026-01-01".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let proposal = Proposal {
        txn_id: shop,
        values: half,
        confidence: 90,
    };
    let refused = enrichment::propose(app, who, id, &[proposal]).await;
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("runs back from the payment"), "{refused}");
}
