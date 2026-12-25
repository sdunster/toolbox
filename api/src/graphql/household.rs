//! GraphQL types for household instances (see CLAUDE.md's "Household" entry)
//! and their conversions from and to `household::service`, which holds the
//! operations and authorises the caller. The resolvers themselves sit on
//! `QueryRoot`/`MutationRoot` like everything else.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb};
use crate::auth::AuthInfo;
use crate::db;
use crate::db::prelude::*;
use crate::household::{self, service};

/// Convert every row of a list.
pub(super) fn into_all<T, U: From<T>>(rows: Vec<T>) -> Vec<U> {
    rows.into_iter().map(U::from).collect()
}

/// The ids a caller listed, as the services take them.
pub(super) fn id_strings(ids: Vec<ID>) -> Vec<String> {
    ids.into_iter().map(|id| id.0).collect()
}

/// `household_person.kind`.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdPersonKindType {
    Adult,
    Child,
}

impl From<db::HouseholdPersonKind> for HouseholdPersonKindType {
    fn from(k: db::HouseholdPersonKind) -> Self {
        match k {
            db::HouseholdPersonKind::Adult => Self::Adult,
            db::HouseholdPersonKind::Child => Self::Child,
        }
    }
}

impl From<HouseholdPersonKindType> for db::HouseholdPersonKind {
    fn from(k: HouseholdPersonKindType) -> Self {
        match k {
            HouseholdPersonKindType::Adult => Self::Adult,
            HouseholdPersonKindType::Child => Self::Child,
        }
    }
}

/// `household_account.account_type`.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdAccountTypeEnum {
    Transaction,
    Savings,
    Offset,
    CreditCard,
    Mortgage,
    Loan,
    Brokerage,
    Other,
}

impl From<db::HouseholdAccountType> for HouseholdAccountTypeEnum {
    fn from(t: db::HouseholdAccountType) -> Self {
        use db::HouseholdAccountType as T;
        match t {
            T::Transaction => Self::Transaction,
            T::Savings => Self::Savings,
            T::Offset => Self::Offset,
            T::CreditCard => Self::CreditCard,
            T::Mortgage => Self::Mortgage,
            T::Loan => Self::Loan,
            T::Brokerage => Self::Brokerage,
            T::Other => Self::Other,
        }
    }
}

impl From<HouseholdAccountTypeEnum> for db::HouseholdAccountType {
    fn from(t: HouseholdAccountTypeEnum) -> Self {
        use HouseholdAccountTypeEnum as T;
        match t {
            T::Transaction => Self::Transaction,
            T::Savings => Self::Savings,
            T::Offset => Self::Offset,
            T::CreditCard => Self::CreditCard,
            T::Mortgage => Self::Mortgage,
            T::Loan => Self::Loan,
            T::Brokerage => Self::Brokerage,
            T::Other => Self::Other,
        }
    }
}

/// `createHouseholdPerson`/`updateHouseholdPerson`'s argument (update is a
/// full replace).
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdPersonInput {
    pub name: String,
    pub kind: HouseholdPersonKindType,
}

/// `createHouseholdAccount`/`updateHouseholdAccount`'s argument (update is
/// a full replace — every field is written, a blank or `null` optional one
/// is removed).
///
/// - `institution`: a lowercase slug (`nab`, `chase`) — what an import's
///   parser is chosen by.
/// - `currency`: ISO code; `null`/blank means `AUD`.
/// - `accountNumber`: spaces and `-` are stripped; unique in the household.
/// - `cardEndings`: the last four digits of each card that draws on the
///   account (`5037`; `•••• 5037` is accepted) — what a receipt prints.
///   Replaces the whole list; no other account may list the same one.
/// - `holderPersonIds`: people of this household (two for a joint account).
/// - `offsetsAccountId`: the mortgage/loan this deposit account offsets.
/// - `openedOn`/`closedOn`: `YYYY-MM-DD`; a `closedOn` marks it closed or
///   no longer used.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdAccountInput {
    pub name: String,
    pub institution: String,
    pub account_type: HouseholdAccountTypeEnum,
    pub currency: Option<String>,
    pub account_number: Option<String>,
    #[graphql(default)]
    pub card_endings: Vec<String>,
    #[graphql(default)]
    pub holder_person_ids: Vec<ID>,
    pub offsets_account_id: Option<ID>,
    pub opened_on: Option<String>,
    pub closed_on: Option<String>,
    pub notes: Option<String>,
}

impl From<HouseholdPersonInput> for service::people::PersonInput {
    fn from(p: HouseholdPersonInput) -> Self {
        Self {
            name: p.name,
            kind: p.kind.into(),
        }
    }
}

impl From<HouseholdAccountInput> for service::accounts::AccountInput {
    fn from(a: HouseholdAccountInput) -> Self {
        Self {
            name: a.name,
            institution: a.institution,
            account_type: a.account_type.into(),
            currency: a.currency,
            account_number: a.account_number,
            card_endings: a.card_endings,
            holder_person_ids: a.holder_person_ids.into_iter().map(|i| i.0).collect(),
            offsets_account_id: a.offsets_account_id.map(|i| i.0),
            opened_on: a.opened_on,
            closed_on: a.closed_on,
            notes: a.notes,
        }
    }
}

/// One day's exchange rate (`household_fx_rate`).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdFxRate {
    /// `AUDUSD` — base AUD, quote USD: `rate` is USD per 1 AUD.
    pub pair: String,
    /// `YYYY-MM-DD`. For a lookup this is the rate's own date, which is
    /// before the asked-for one when that day (a weekend, a holiday) has none.
    pub date: String,
    /// As published, e.g. `"0.6828"`.
    pub rate: String,
    /// `rate` × 1,000,000 — what conversions use, never a float.
    pub rate_micros: i64,
    /// Where it was loaded from, e.g. `rba_f11`.
    pub source: String,
}

impl From<db::FxRate> for HouseholdFxRate {
    fn from(r: db::FxRate) -> Self {
        Self {
            pair: r.pair,
            date: r.date,
            rate: r.rate,
            rate_micros: r.rate_micros as i64,
            source: r.source,
        }
    }
}

/// `importHouseholdFxRates`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct FxImportResult {
    pub pair: String,
    /// Distinct dates written (re-importing a date overwrites it).
    pub imported: i32,
    /// Rows with a date but no usable rate (empty cell, `CLOSED`, …).
    pub skipped: i32,
    pub first_date: Option<String>,
    pub last_date: Option<String>,
}

/// A `household_person` row. See `db::HouseholdPerson`.
pub struct HouseholdPerson<A> {
    _marker: PhantomData<A>,
    rec: db::HouseholdPerson,
}

impl<A> HouseholdPerson<A> {
    pub fn new(rec: db::HouseholdPerson) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> HouseholdPerson<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.fields.name
    }
    async fn kind(&self) -> HouseholdPersonKindType {
        self.rec.fields.kind.into()
    }
    async fn archived(&self) -> bool {
        self.rec.archived
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

/// A `household_account` row. See `db::HouseholdAccount`.
pub struct HouseholdAccount<A> {
    _marker: PhantomData<A>,
    rec: db::HouseholdAccount,
}

impl<A> HouseholdAccount<A> {
    pub fn new(rec: db::HouseholdAccount) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> HouseholdAccount<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.fields.name
    }
    /// Lowercase slug (`nab`, `chase`).
    async fn institution(&self) -> &str {
        &self.rec.fields.institution
    }
    async fn account_type(&self) -> HouseholdAccountTypeEnum {
        self.rec.fields.account_type.into()
    }
    /// ISO code; every amount on the account is in it.
    async fn currency(&self) -> &str {
        &self.rec.fields.currency
    }
    /// Letters and digits only.
    async fn account_number(&self) -> Option<&str> {
        self.rec.fields.account_number.as_deref()
    }
    /// The last four digits of each card that draws on it, sorted; empty
    /// when none are recorded.
    async fn card_endings(&self) -> &[String] {
        &self.rec.fields.card_endings
    }
    /// Who holds it — two people for a joint account.
    async fn holders(&self, ctx: &Context<'_>) -> Result<Vec<HouseholdPerson<A>>> {
        if self.rec.fields.holder_person_ids.is_empty() {
            return Ok(Vec::new());
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_household_people(&self.rec.fields.holder_person_ids)
            .await?
            .into_iter()
            .flatten()
            .map(HouseholdPerson::new)
            .collect())
    }
    /// The mortgage/loan this account offsets, if any.
    async fn offsets_account(&self, ctx: &Context<'_>) -> Result<Option<HouseholdAccount<A>>> {
        let Some(id) = &self.rec.fields.offsets_account_id else {
            return Ok(None);
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_household_accounts(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .map(HouseholdAccount::new))
    }
    /// `YYYY-MM-DD`.
    async fn opened_on(&self) -> Option<&str> {
        self.rec.fields.opened_on.as_deref()
    }
    /// `YYYY-MM-DD`; set means closed or no longer used.
    async fn closed_on(&self) -> Option<&str> {
        self.rec.fields.closed_on.as_deref()
    }
    async fn notes(&self) -> Option<&str> {
        self.rec.fields.notes.as_deref()
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

// ── FX rates ────────────────────────────────────────────────────────────────

impl From<service::fx::FxImport> for FxImportResult {
    fn from(r: service::fx::FxImport) -> Self {
        Self {
            pair: r.pair,
            imported: r.imported as i32,
            skipped: r.skipped as i32,
            first_date: r.first_date,
            last_date: r.last_date,
        }
    }
}

// ── Statement imports and transactions ──────────────────────────────────────

/// Whether an import's balances agree with the account's other transactions.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum ReconciliationStatusType {
    /// The balances line up with the transactions either side.
    Ok,
    /// They don't: a gap or a duplicate — see `reconciliationDetail`.
    Mismatch,
    /// Nothing to compare with (no balances, or no neighbours yet).
    Unchecked,
}

impl From<db::ReconciliationStatus> for ReconciliationStatusType {
    fn from(s: db::ReconciliationStatus) -> Self {
        match s {
            db::ReconciliationStatus::Ok => Self::Ok,
            db::ReconciliationStatus::Mismatch => Self::Mismatch,
            db::ReconciliationStatus::Unchecked => Self::Unchecked,
        }
    }
}

/// A row of an export the parser left out.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdExcludedRow {
    /// The line in the file (the header is line 1).
    pub line_no: i32,
    pub reason: String,
}

/// One bank export imported into one account (`household_import_batch`).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdImportBatch {
    pub id: ID,
    pub account_id: ID,
    pub filename: String,
    pub file_sha256: String,
    /// e.g. `nab_csv`.
    pub parser: String,
    pub parser_version: i32,
    /// `YYYY-MM-DD`: the days this file is authoritative for.
    pub range_start: String,
    pub range_end: String,
    /// `true` once every transaction is in; an unfinished import resumes
    /// when the same file is imported again.
    pub complete: bool,
    /// Data rows in the file, excluded ones included.
    pub row_count: i32,
    pub excluded: Vec<HouseholdExcludedRow>,
    pub opening_balance_cents: Option<i64>,
    pub closing_balance_cents: Option<i64>,
    /// Transactions this import added.
    pub inserted_count: Option<i32>,
    /// Transactions already there (overlap with an earlier file).
    pub existing_count: Option<i32>,
    /// Conflicts this import raised (see `householdConflicts`).
    pub conflict_count: Option<i32>,
    pub reconciliation: Option<ReconciliationStatusType>,
    pub reconciliation_detail: Option<String>,
    pub created_at: i64,
    pub completed_at: Option<i64>,
}

impl From<db::HouseholdImportBatch> for HouseholdImportBatch {
    fn from(b: db::HouseholdImportBatch) -> Self {
        let r = b.result.as_ref();
        Self {
            id: ID(b.id.clone()),
            account_id: ID(b.account_id.clone()),
            filename: b.filename.clone(),
            file_sha256: b.file_sha256.clone(),
            parser: b.parser.clone(),
            parser_version: b.parser_version as i32,
            range_start: b.range_start.clone(),
            range_end: b.range_end.clone(),
            complete: b.status == db::ImportBatchStatus::Complete,
            row_count: b.row_count as i32,
            excluded: b
                .excluded
                .iter()
                .map(|e| HouseholdExcludedRow {
                    line_no: e.line_no as i32,
                    reason: e.reason.clone(),
                })
                .collect(),
            opening_balance_cents: b.opening_balance_cents,
            closing_balance_cents: b.closing_balance_cents,
            inserted_count: r.map(|r| r.inserted_count as i32),
            existing_count: r.map(|r| r.existing_count as i32),
            conflict_count: r.map(|r| r.conflict_count as i32),
            reconciliation: r.map(|r| r.reconciliation.into()),
            reconciliation_detail: r.and_then(|r| r.reconciliation_detail.clone()),
            created_at: b.created_at as i64,
            completed_at: r.map(|r| r.completed_at as i64),
        }
    }
}

/// `importHouseholdStatement`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdImportResult {
    pub batch: HouseholdImportBatch,
    /// The same file had already been imported into this account: nothing
    /// was written, and `batch` is that earlier import.
    pub already_imported: bool,
    /// Provisional transactions (entered from a receipt) that one of this
    /// account's imported transactions could be the bank side of — for
    /// `matchHouseholdProvisionalTransaction`. Suggestions only; nothing
    /// is matched by an import.
    pub provisional_suggestions: Vec<super::household_provisional::HouseholdProvisionalSuggestion>,
}

/// One transaction (`household_txn`) — what the bank's export says, never
/// edited.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTransaction {
    pub id: ID,
    /// Always set on an imported transaction. On a provisional one, the
    /// account it is expected to be paid from — `null` when that wasn't
    /// known; matching it to its bank transaction settles it.
    pub account_id: Option<ID>,
    /// `YYYY-MM-DD`.
    pub posted_date: String,
    /// Signed from the account's perspective (a purchase is negative), in
    /// `currency`.
    pub amount_cents: i64,
    pub currency: String,
    /// As the bank wrote it.
    pub description: String,
    pub balance_after_cents: Option<i64>,
    /// The bank's own type (`EFTPOS DEBIT`), category and merchant name.
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub bank_merchant: Option<String>,
    /// The import that added it, and its line in that file; `null` for a
    /// transaction entered by hand (`manual`).
    pub batch_id: Option<ID>,
    pub line_no: Option<i32>,
    /// Entered from a receipt and still waiting for its bank transaction
    /// (`createHouseholdProvisionalTransaction`): counted as spending like
    /// any other, but nothing a bank has said yet.
    pub provisional: bool,
    /// Entered by hand rather than imported — still `true` once it has
    /// been matched or voided (when `provisional` is `false`).
    pub manual: bool,
    /// What a manual transaction was entered from, as its creator gave it.
    pub source_ref: Option<String>,
    /// On a manual transaction that was matched: the imported transaction
    /// that took its place, with its values and receipts.
    pub matched_txn_id: Option<ID>,
    /// Unix seconds; set on a manual transaction that was voided.
    pub voided_at: Option<i64>,
    pub void_reason: Option<String>,
    /// On an imported transaction: the provisional one matched to it.
    pub provisional_match: Option<HouseholdProvisionalMatchInfo>,
    /// What it means — see `proposeHouseholdEnrichment`. Every field is
    /// `null`/empty until something sets it.
    #[graphql(flatten)]
    pub enrichment: HouseholdEnrichmentValues,
    /// Its links to other transactions and its split, if any.
    #[graphql(flatten)]
    pub links: HouseholdTxnLinks,
    /// Where each set enrichment field came from.
    pub provenance: Vec<HouseholdFieldProvenance>,
    /// Set while a person has flagged it for follow-up
    /// (`flagHouseholdFollowUp`): they want to be asked about it.
    pub follow_up: Option<HouseholdFollowUp>,
}

/// The provisional transaction an imported one took over from.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalMatchInfo {
    pub provisional_txn_id: ID,
    /// 0–100: how sure whoever matched them was.
    pub confidence: i32,
    /// Unix seconds.
    pub matched_at: i64,
}

/// A person's "ask me about this one" mark on a transaction.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdFollowUp {
    /// What they want to be asked, if they said.
    pub note: Option<String>,
    /// Unix seconds.
    pub flagged_at: i64,
    pub flagged_by_user_id: Option<ID>,
}

impl From<db::HouseholdTxn> for HouseholdTransaction {
    fn from(t: db::HouseholdTxn) -> Self {
        let provisional = t.is_provisional();
        Self {
            id: ID(t.id),
            account_id: t.account_id.map(ID),
            posted_date: t.posted_date,
            amount_cents: t.amount_cents,
            currency: t.currency,
            description: t.raw_description,
            balance_after_cents: t.balance_after_cents,
            bank_txn_type: t.bank_txn_type,
            bank_category: t.bank_category,
            bank_merchant: t.bank_merchant,
            provisional,
            manual: t.manual.is_some(),
            batch_id: t.manual.is_none().then(|| ID(t.batch_id.clone())),
            line_no: t.manual.is_none().then_some(t.line_no as i32),
            source_ref: t.manual.as_ref().and_then(|m| m.source_ref.clone()),
            matched_txn_id: t
                .manual
                .as_ref()
                .and_then(|m| m.matched_txn_id.clone())
                .map(ID),
            voided_at: t
                .manual
                .as_ref()
                .and_then(|m| m.voided_at)
                .map(|v| v as i64),
            void_reason: t.manual.as_ref().and_then(|m| m.void_reason.clone()),
            provisional_match: t.matched.as_ref().map(|m| HouseholdProvisionalMatchInfo {
                provisional_txn_id: ID(m.provisional_txn_id.clone()),
                confidence: m.confidence.into(),
                matched_at: m.matched_at as i64,
            }),
            provenance: provenance_of(&t.enrichment),
            follow_up: t.enrichment.follow_up.as_ref().map(|f| HouseholdFollowUp {
                note: f.note.clone(),
                flagged_at: f.flagged_at as i64,
                flagged_by_user_id: f.flagged_by_user_id.clone().map(ID),
            }),
            links: (&t.enrichment).into(),
            enrichment: (&t.enrichment).into(),
        }
    }
}

impl From<service::imports::StatementImport> for HouseholdImportResult {
    fn from(r: service::imports::StatementImport) -> Self {
        Self {
            batch: r.batch.into(),
            already_imported: r.already_imported,
            provisional_suggestions: into_all(r.provisional_suggestions),
        }
    }
}

/// What `householdTransactions` narrows its listing by; every condition
/// given must hold.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdTransactionFilter {
    /// Words (at most 8, ignoring case and order) looked for in everything
    /// the transaction is known by: the bank's description and merchant
    /// name, its merchant, tags and split notes, its receipts' merchant
    /// names, and the lines on its receipts. Each must appear in its own
    /// text or, with the others, in one receipt line
    /// (`householdTransactionSearchLines` says which).
    pub search: Option<String>,
    /// Words (at most 8) that must each appear in the description or the
    /// bank's merchant name, ignoring case and order.
    pub description_contains: Option<String>,
    /// Bounds on the amount's magnitude, in cents, inclusive: the sign is
    /// ignored, so a purchase of -42.10 and its refund both match 4210.
    /// Give both the same to look for one amount.
    pub min_amount_cents: Option<i64>,
    pub max_amount_cents: Option<i64>,
    /// Only transactions given this merchant.
    pub merchant_id: Option<ID>,
    /// `true`: only those with a receipt; `false`: only those without.
    pub has_receipt: Option<bool>,
    /// Only transactions of this kind.
    pub kind: Option<HouseholdTxnKind>,
    /// A category id (`food.groceries`), or a group (`food`) for every
    /// category in it. A split transaction matches when any part does.
    pub category: Option<String>,
    /// Only transactions of this event (any part of a split one).
    pub event_id: Option<ID>,
    /// Only transactions for this person (any part of a split one).
    pub beneficiary_person_id: Option<ID>,
    /// Only the transactions this statement import added.
    pub batch_id: Option<ID>,
    /// `true`: money in only; `false`: money out only.
    pub money_in: Option<bool>,
    /// `true`: only those with a value still waiting for a person's yes;
    /// `false`: only those with none.
    pub unconfirmed: Option<bool>,
    /// `true`: only those flagged for follow-up; `false`: only the others.
    pub flagged: Option<bool>,
    /// `true`: only open provisional transactions; `false`: only the
    /// bank's.
    pub provisional: Option<bool>,
    /// Only those that need this attention (`householdTransactionIssueCounts`
    /// says how many each issue has).
    pub issue: Option<HouseholdTxnIssue>,
}

/// A receipt line that made a transaction match a search.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSearchLine {
    pub txn_id: ID,
    pub receipt_id: ID,
    /// 1-based, in the receipt's order.
    pub line: i32,
    pub name: String,
    /// As printed, in the receipt's currency.
    pub amount_cents: i64,
}

/// Something about a transaction that still needs attention. A check is
/// dismissed for one transaction with a tag: `no-link` (an unlinked
/// transfer, refund or business expense that is right as it is),
/// `no-receipt` or `no-spread`.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdTxnIssue {
    /// No kind yet, so counted nowhere.
    NoKind,
    /// Spending or a refund with no category (or a split part without one).
    NoCategory,
    /// A transfer not linked to its other side (a transfer to an account
    /// nobody imports belongs in `transfer.external`).
    UnlinkedTransfer,
    /// Money in, as spending or a refund, not linked to its purchase.
    UnlinkedRefund,
    /// Spending of $100 or more in a category that calls for a receipt
    /// (or business spending) with none attached.
    MissingReceipt,
    /// Spending of $200 or more in a category usually paid for a period
    /// (insurance, registration, rates, water, accounting) that isn't
    /// spread.
    NotSpread,
    /// Entered by hand and not yet matched to its bank transaction.
    Provisional,
    /// Another currency with neither an exact AUD amount nor a rate.
    Unconverted,
    /// Flagged for follow-up.
    Flagged,
    /// Business spending not linked to an expense in a finance instance.
    BusinessUnlinked,
}

impl From<HouseholdTxnIssue> for household::issues::Issue {
    fn from(i: HouseholdTxnIssue) -> Self {
        use household::issues::Issue as I;
        match i {
            HouseholdTxnIssue::NoKind => I::NoKind,
            HouseholdTxnIssue::NoCategory => I::NoCategory,
            HouseholdTxnIssue::UnlinkedTransfer => I::UnlinkedTransfer,
            HouseholdTxnIssue::UnlinkedRefund => I::UnlinkedRefund,
            HouseholdTxnIssue::MissingReceipt => I::MissingReceipt,
            HouseholdTxnIssue::NotSpread => I::NotSpread,
            HouseholdTxnIssue::Provisional => I::Provisional,
            HouseholdTxnIssue::Unconverted => I::Unconverted,
            HouseholdTxnIssue::Flagged => I::Flagged,
            HouseholdTxnIssue::BusinessUnlinked => I::BusinessUnlinked,
        }
    }
}

impl From<household::issues::Issue> for HouseholdTxnIssue {
    fn from(i: household::issues::Issue) -> Self {
        use household::issues::Issue as I;
        match i {
            I::NoKind => Self::NoKind,
            I::NoCategory => Self::NoCategory,
            I::UnlinkedTransfer => Self::UnlinkedTransfer,
            I::UnlinkedRefund => Self::UnlinkedRefund,
            I::MissingReceipt => Self::MissingReceipt,
            I::NotSpread => Self::NotSpread,
            I::Provisional => Self::Provisional,
            I::Unconverted => Self::Unconverted,
            I::Flagged => Self::Flagged,
            I::BusinessUnlinked => Self::BusinessUnlinked,
        }
    }
}

/// How many transactions in a range have one issue.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTxnIssueCount {
    pub issue: HouseholdTxnIssue,
    pub count: i32,
}

impl From<(household::issues::Issue, i32)> for HouseholdTxnIssueCount {
    fn from((issue, count): (household::issues::Issue, i32)) -> Self {
        Self {
            issue: issue.into(),
            count,
        }
    }
}

impl From<HouseholdTransactionFilter> for service::transactions::TransactionFilter {
    fn from(f: HouseholdTransactionFilter) -> Self {
        Self {
            search: f.search,
            description_contains: f.description_contains,
            min_amount_cents: f.min_amount_cents,
            max_amount_cents: f.max_amount_cents,
            merchant_id: f.merchant_id.map(|i| i.0),
            has_receipt: f.has_receipt,
            kind: f.kind.map(Into::into),
            category: f.category,
            event_id: f.event_id.map(|i| i.0),
            beneficiary_person_id: f.beneficiary_person_id.map(|i| i.0),
            batch_id: f.batch_id.map(|i| i.0),
            money_in: f.money_in,
            unconfirmed: f.unconfirmed,
            flagged: f.flagged,
            provisional: f.provisional,
            issue: f.issue.map(Into::into),
        }
    }
}

impl From<service::transactions::SearchLine> for HouseholdSearchLine {
    fn from(l: service::transactions::SearchLine) -> Self {
        Self {
            txn_id: ID(l.txn_id),
            receipt_id: ID(l.item.receipt_id),
            line: l.item.line as i32,
            name: l.item.name,
            amount_cents: l.item.amount_cents,
        }
    }
}

/// When `householdSpendingSummary` and `householdSpendingLines` count a
/// payment that has a spread.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum HouseholdSpendingBasis {
    /// Over the days it covers, pro rata by day.
    #[default]
    Spread,
    /// On the day it was paid, as the bank shows it.
    Paid,
}

impl From<household::summary::Basis> for HouseholdSpendingBasis {
    fn from(b: household::summary::Basis) -> Self {
        match b {
            household::summary::Basis::Spread => Self::Spread,
            household::summary::Basis::Paid => Self::Paid,
        }
    }
}

impl From<HouseholdSpendingBasis> for household::summary::Basis {
    fn from(b: HouseholdSpendingBasis) -> Self {
        match b {
            HouseholdSpendingBasis::Spread => Self::Spread,
            HouseholdSpendingBasis::Paid => Self::Paid,
        }
    }
}

// ── Conflicts and coverage ──────────────────────────────────────────────────

#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdConflictKind {
    /// Stored transactions on a day the file covers aren't in it.
    MissingInExport,
    /// The file and the stored transactions differ both ways on a day —
    /// usually a reworded description. The file's rows are held.
    Changed,
    /// The file's balances don't line up with the account's other
    /// transactions.
    BalanceMismatch,
}

impl From<db::ConflictKind> for HouseholdConflictKind {
    fn from(k: db::ConflictKind) -> Self {
        match k {
            db::ConflictKind::MissingInExport => Self::MissingInExport,
            db::ConflictKind::Changed => Self::Changed,
            db::ConflictKind::BalanceMismatch => Self::BalanceMismatch,
        }
    }
}

#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdConflictResolution {
    /// Keep the stored transactions; drop the held rows.
    Ignore,
    /// Insert the held rows beside the stored ones (CHANGED only).
    Insert,
    /// Insert the held rows, if any, and supersede the stored ones
    /// (MISSING_IN_EXPORT and CHANGED).
    Supersede,
}

impl From<HouseholdConflictResolution> for db::ConflictResolution {
    fn from(r: HouseholdConflictResolution) -> Self {
        match r {
            HouseholdConflictResolution::Ignore => Self::Ignore,
            HouseholdConflictResolution::Insert => Self::Insert,
            HouseholdConflictResolution::Supersede => Self::Supersede,
        }
    }
}

impl From<db::ConflictResolution> for HouseholdConflictResolution {
    fn from(r: db::ConflictResolution) -> Self {
        match r {
            db::ConflictResolution::Ignore => Self::Ignore,
            db::ConflictResolution::Insert => Self::Insert,
            db::ConflictResolution::Supersede => Self::Supersede,
        }
    }
}

/// A row of an export a conflict held back.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdHeldRow {
    pub line_no: i32,
    pub posted_date: String,
    pub amount_cents: i64,
    pub description: String,
    pub balance_after_cents: Option<i64>,
}

/// Something an import couldn't settle (`household_conflict`).
pub struct HouseholdConflict<A> {
    rec: db::HouseholdConflict,
    _app: PhantomData<A>,
}

impl<A> HouseholdConflict<A> {
    pub fn new(rec: db::HouseholdConflict) -> Self {
        Self {
            rec,
            _app: PhantomData,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> HouseholdConflict<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn account_id(&self) -> ID {
        ID(self.rec.account_id.clone())
    }
    /// The import that raised it.
    async fn batch_id(&self) -> ID {
        ID(self.rec.batch_id.clone())
    }
    async fn kind(&self) -> HouseholdConflictKind {
        self.rec.kind.into()
    }
    /// The day it's about (none for a balance mismatch).
    async fn posted_date(&self) -> Option<&str> {
        self.rec.posted_date.as_deref()
    }
    async fn detail(&self) -> Option<&str> {
        self.rec.detail.as_deref()
    }
    /// The stored transactions the file disagrees with.
    async fn existing_transactions(&self, ctx: &Context<'_>) -> Result<Vec<HouseholdTransaction>> {
        if self.rec.existing_txn_ids.is_empty() {
            return Ok(Vec::new());
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_household_txns(&self.rec.existing_txn_ids)
            .await?
            .into_iter()
            .flatten()
            .map(HouseholdTransaction::from)
            .collect())
    }
    /// The file's rows held back.
    async fn held_rows(&self) -> Vec<HouseholdHeldRow> {
        self.rec
            .held
            .iter()
            .map(|h| HouseholdHeldRow {
                line_no: h.line_no as i32,
                posted_date: h.posted_date.clone(),
                amount_cents: h.amount_cents,
                description: h.raw_description.clone(),
                balance_after_cents: h.balance_after_cents,
            })
            .collect()
    }
    async fn resolved(&self) -> bool {
        self.rec.resolution.is_some()
    }
    async fn resolution(&self) -> Option<HouseholdConflictResolution> {
        self.rec.resolution.map(Into::into)
    }
    async fn resolved_at(&self) -> Option<i64> {
        self.rec.resolved_at.map(|v| v as i64)
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
}

/// An inclusive span of days.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdDateRange {
    pub start: String,
    pub end: String,
}

/// What one account's imports cover.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdAccountCoverage {
    pub account_id: ID,
    pub account_name: String,
    /// Merged import ranges, oldest first.
    pub ranges: Vec<HouseholdDateRange>,
    /// Days between them no import covers.
    pub gaps: Vec<HouseholdDateRange>,
    /// The last day covered — export from about a week before it next time.
    pub last_date: Option<String>,
    pub open_conflicts: i32,
}

fn date_range((start, end): (String, String)) -> HouseholdDateRange {
    HouseholdDateRange { start, end }
}

impl From<service::imports::AccountCoverage> for HouseholdAccountCoverage {
    fn from(c: service::imports::AccountCoverage) -> Self {
        Self {
            last_date: c.last_date().map(str::to_string),
            account_id: ID(c.account.id),
            account_name: c.account.fields.name,
            ranges: c.ranges.into_iter().map(date_range).collect(),
            gaps: c.gaps.into_iter().map(date_range).collect(),
            open_conflicts: c.open_conflicts,
        }
    }
}

// ── Import checklist ────────────────────────────────────────────────────────

/// Where an account stands for the next statement export.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdImportStatus {
    /// Nothing imported yet: export everything the bank offers.
    NeverImported,
    /// Its imports end more than `dueAfterDays` before today (or the day it closed).
    Due,
    /// Covered to within `dueAfterDays`.
    UpToDate,
}

impl From<household::checklist::Status> for HouseholdImportStatus {
    fn from(s: household::checklist::Status) -> Self {
        use household::checklist::Status;
        match s {
            Status::NeverImported => Self::NeverImported,
            Status::Due => Self::Due,
            Status::UpToDate => Self::UpToDate,
        }
    }
}

/// One account on the import checklist.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdImportChecklistItem {
    pub account_id: ID,
    pub account_name: String,
    pub institution: String,
    pub currency: String,
    pub status: HouseholdImportStatus,
    /// The last day its imports cover.
    pub last_date: Option<String>,
    /// Days from `lastDate` to `exportTo`.
    pub days_behind: Option<i32>,
    /// First day the next export should include — a week before `lastDate`
    /// (overlap is safe). None when never imported: export everything.
    pub export_from: Option<String>,
    /// Last day it should include: today, or the day the account closed.
    pub export_to: String,
    /// What to download. None when no importer exists for the institution.
    pub file_format: Option<String>,
    /// Whether the export carries a running balance. If not, a recorded
    /// statement balance is the only check that nothing is missing.
    pub running_balance: bool,
    /// The latest day a balance is recorded for.
    pub last_balance_check_date: Option<String>,
    /// A statement balance should be recorded (`recordHouseholdBalance`).
    pub balance_check_due: bool,
    /// Days between imports that no import covers (a backfill, not this month's export).
    pub gaps: Vec<HouseholdDateRange>,
    pub open_conflicts: i32,
}

/// `householdImportChecklist`.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdImportChecklist {
    /// The day it was worked out for (UTC).
    pub as_of: String,
    pub due_after_days: i32,
    /// Every open account by name, and every closed one whose imports don't
    /// yet reach the day it closed.
    pub items: Vec<HouseholdImportChecklistItem>,
    /// How many items need an export (`DUE` or `NEVER_IMPORTED`).
    pub due_count: i32,
    /// How many need a statement balance recorded.
    pub balance_checks_due: i32,
    /// Open conflicts across every account.
    pub open_conflicts: i32,
}

impl From<service::imports::ChecklistItem> for HouseholdImportChecklistItem {
    fn from(i: service::imports::ChecklistItem) -> Self {
        let (c, next) = (i.coverage, i.next);
        Self {
            last_date: c.last_date().map(str::to_string),
            account_id: ID(c.account.id),
            account_name: c.account.fields.name,
            institution: c.account.fields.institution,
            currency: c.account.fields.currency,
            status: next.status.into(),
            days_behind: next.days_behind.map(|d| d as i32),
            export_from: next.export_from,
            export_to: next.export_to,
            file_format: next.format.map(|f| f.format.to_string()),
            running_balance: next.format.is_some_and(|f| f.running_balance),
            last_balance_check_date: i.last_balance_check_date,
            balance_check_due: next.balance_check_due,
            gaps: c.gaps.into_iter().map(date_range).collect(),
            open_conflicts: c.open_conflicts,
        }
    }
}

impl From<service::imports::ImportChecklist> for HouseholdImportChecklist {
    fn from(c: service::imports::ImportChecklist) -> Self {
        Self {
            as_of: c.as_of,
            due_after_days: c.due_after_days as i32,
            due_count: c.due_count as i32,
            balance_checks_due: c.balance_checks_due as i32,
            open_conflicts: c.open_conflicts,
            items: into_all(c.items),
        }
    }
}

// ── Balance checks ──────────────────────────────────────────────────────────

/// A closing balance read off a statement (`household_balance_check`), with
/// what the imported transactions say about it — worked out on every read.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdBalanceCheck {
    pub id: ID,
    pub account_id: ID,
    /// `YYYY-MM-DD`: the balance is the account's at the end of this day.
    pub date: String,
    /// Signed from the account's perspective (money owed is negative).
    pub balance_cents: i64,
    pub note: Option<String>,
    /// `OK`: the transactions agree. `MISMATCH`: they give `expectedCents`.
    /// `UNCHECKED`: nothing to compare with yet — see `detail`.
    pub status: ReconciliationStatusType,
    /// The balance the transactions give (none when unchecked).
    pub expected_cents: Option<i64>,
    /// `balanceCents − expectedCents` (none when unchecked).
    pub difference_cents: Option<i64>,
    pub detail: Option<String>,
    pub created_at: i64,
}

impl From<service::balances::EvaluatedCheck> for HouseholdBalanceCheck {
    fn from(e: service::balances::EvaluatedCheck) -> Self {
        let (c, e) = (e.check, e.evaluation);
        Self {
            id: ID(c.id),
            account_id: ID(c.account_id),
            date: c.date,
            balance_cents: c.balance_cents,
            note: c.note,
            status: e.status.into(),
            expected_cents: e.expected_cents,
            difference_cents: e.expected_cents.map(|x| c.balance_cents - x),
            detail: e.detail,
            created_at: c.created_at as i64,
        }
    }
}

// ── Enrichment ──────────────────────────────────────────────────────────────

/// What a transaction is, for reporting. Only `SPEND` (net of `REFUND`) is
/// spending.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdTxnKind {
    Spend,
    Income,
    /// Money moving between accounts — never spending or income by itself.
    Transfer,
    Refund,
    Fee,
    Interest,
    /// Buying or selling investments.
    Investment,
    Tax,
    /// A zero-amount line the bank uses for a message; counted nowhere.
    Notice,
}

impl From<db::TxnKind> for HouseholdTxnKind {
    fn from(k: db::TxnKind) -> Self {
        use db::TxnKind as K;
        match k {
            K::Spend => Self::Spend,
            K::Income => Self::Income,
            K::Transfer => Self::Transfer,
            K::Refund => Self::Refund,
            K::Fee => Self::Fee,
            K::Interest => Self::Interest,
            K::Investment => Self::Investment,
            K::Tax => Self::Tax,
            K::Notice => Self::Notice,
        }
    }
}

impl From<HouseholdTxnKind> for db::TxnKind {
    fn from(k: HouseholdTxnKind) -> Self {
        use HouseholdTxnKind as K;
        match k {
            K::Spend => Self::Spend,
            K::Income => Self::Income,
            K::Transfer => Self::Transfer,
            K::Refund => Self::Refund,
            K::Fee => Self::Fee,
            K::Interest => Self::Interest,
            K::Investment => Self::Investment,
            K::Tax => Self::Tax,
            K::Notice => Self::Notice,
        }
    }
}

/// An enrichment field.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdEnrichmentField {
    Kind,
    Category,
    Merchant,
    Tags,
    Beneficiary,
    Essential,
    Business,
    Event,
    /// The link to the other side of a transfer (`transferTxnId`).
    Transfer,
    /// A refund's link to its purchase (`refundOfTxnId`).
    Refund,
    /// The parts it is split into (`splits`).
    Splits,
    /// The link to a finance instance's record (`financeLink`).
    Finance,
    /// The days it covers (`spread`).
    Spread,
    /// What it came to in AUD, exactly (`audCents`).
    AudAmount,
}

impl From<household::enrich::Field> for HouseholdEnrichmentField {
    fn from(f: household::enrich::Field) -> Self {
        use household::enrich::Field as F;
        match f {
            F::Kind => Self::Kind,
            F::Category => Self::Category,
            F::Merchant => Self::Merchant,
            F::Tags => Self::Tags,
            F::Beneficiary => Self::Beneficiary,
            F::Essential => Self::Essential,
            F::Business => Self::Business,
            F::Event => Self::Event,
            F::Transfer => Self::Transfer,
            F::Refund => Self::Refund,
            F::Splits => Self::Splits,
            F::Finance => Self::Finance,
            F::Spread => Self::Spread,
            F::AudAmount => Self::AudAmount,
        }
    }
}

impl From<HouseholdEnrichmentField> for household::enrich::Field {
    fn from(f: HouseholdEnrichmentField) -> Self {
        use HouseholdEnrichmentField as F;
        match f {
            F::Kind => Self::Kind,
            F::Category => Self::Category,
            F::Merchant => Self::Merchant,
            F::Tags => Self::Tags,
            F::Beneficiary => Self::Beneficiary,
            F::Essential => Self::Essential,
            F::Business => Self::Business,
            F::Event => Self::Event,
            F::Transfer => Self::Transfer,
            F::Refund => Self::Refund,
            F::Splits => Self::Splits,
            F::Finance => Self::Finance,
            F::Spread => Self::Spread,
            F::AudAmount => Self::AudAmount,
        }
    }
}

/// Who set an enrichment field.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdEnrichmentSource {
    /// A deterministic rule.
    Rule,
    /// Proposed by an AI client.
    Llm,
    /// A person.
    Human,
}

impl From<db::EnrichmentSource> for HouseholdEnrichmentSource {
    fn from(s: db::EnrichmentSource) -> Self {
        match s {
            db::EnrichmentSource::Rule => Self::Rule,
            db::EnrichmentSource::Llm => Self::Llm,
            db::EnrichmentSource::Human => Self::Human,
        }
    }
}

/// Where one enrichment field's value came from.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdFieldProvenance {
    pub field: HouseholdEnrichmentField,
    pub source: HouseholdEnrichmentSource,
    /// 0–100.
    pub confidence: i32,
    /// A person confirmed it; a proposal never overwrites it.
    pub confirmed: bool,
    /// The rule that set it, when `source` is `RULE`.
    pub rule_id: Option<ID>,
}

fn provenance_of(e: &db::TxnEnrichment) -> Vec<HouseholdFieldProvenance> {
    household::enrich::Field::ALL
        .into_iter()
        .filter_map(|f| {
            e.prov.get(f.as_str()).map(|p| HouseholdFieldProvenance {
                field: f.into(),
                source: p.source.into(),
                confidence: p.confidence.into(),
                confirmed: p.confirmed,
                rule_id: p.rule_id.clone().map(ID),
            })
        })
        .collect()
}

/// A transaction's enrichment values.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdEnrichmentValues {
    pub kind: Option<HouseholdTxnKind>,
    /// A category id from `householdCategories` (`food.groceries`).
    pub category: Option<String>,
    pub merchant_id: Option<ID>,
    pub tags: Vec<String>,
    /// Who it was for; `null` means the household.
    pub beneficiary_person_id: Option<ID>,
    pub essential: Option<bool>,
    /// For the sole-trader business, not the household.
    pub business: Option<bool>,
    /// The event it belongs to — a one-off such as a trip or a build
    /// (`householdEvents`).
    pub event_id: Option<ID>,
    /// The days it covers, when that isn't just the day it was paid: its
    /// spending is counted over them, pro rata by day.
    pub spread: Option<HouseholdSpread>,
    /// Only on a rule's `set`: the spread it gives each transaction, in
    /// months from that transaction's date.
    pub spread_months: Option<HouseholdSpreadMonths>,
    /// On a transaction in another currency: what it came to in AUD,
    /// exactly, as a receipt or purchase confirmation says
    /// (`setHouseholdAudAmount`). A magnitude, always positive — the sign
    /// is `amountCents`'s. Reports use it in place of a converted figure.
    /// Never on a rule's `set`.
    pub aud_cents: Option<i64>,
}

/// The days a payment covers, both inclusive.
#[derive(SimpleObject, Clone, Debug, PartialEq, Eq)]
pub struct HouseholdSpread {
    pub from: String,
    pub to: String,
}

/// A rule's spread: a number of months from each transaction's posted
/// date — forward from it, or back to it when `backward`.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpreadMonths {
    pub months: i32,
    pub backward: bool,
}

impl From<&db::TxnSpread> for HouseholdSpread {
    fn from(s: &db::TxnSpread) -> Self {
        Self {
            from: s.from.clone(),
            to: s.to.clone(),
        }
    }
}

/// The days a payment covers, given one of two ways: `from` and `to`
/// (both inclusive, anywhere relative to the payment), or `months` from
/// the transaction's posted date — forward from it (12 months paid on 14
/// March cover to 13 March), or back to it with `backward` (a bill paid in
/// arrears). Stored as dates. At most three years.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdSpreadInput {
    /// `YYYY-MM-DD`; with `to`, instead of `months`.
    pub from: Option<String>,
    pub to: Option<String>,
    /// 1–36; instead of `from` and `to`.
    pub months: Option<i32>,
    /// With `months`: the months end on the posted date instead of
    /// starting on it. Default false.
    pub backward: Option<bool>,
}

impl From<HouseholdSpreadInput> for service::enrichment::SpreadInput {
    fn from(s: HouseholdSpreadInput) -> Self {
        Self {
            from: s.from,
            to: s.to,
            months: s.months,
            backward: s.backward,
        }
    }
}

/// What ties a transaction to others, and how it is divided up.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTxnLinks {
    /// The other side of a transfer between two of the household's
    /// accounts (`linkHouseholdTransfer`); that transaction names this one.
    pub transfer_txn_id: Option<ID>,
    /// On a refund: the purchase it gives money back for
    /// (`linkHouseholdRefund`).
    pub refund_of_txn_id: Option<ID>,
    /// On a purchase: the refunds linked to it.
    pub refunded_by_txn_ids: Vec<ID>,
    /// The parts it is split into (`splitHouseholdTransaction`); they sum
    /// to `amountCents`. Empty when it isn't split.
    pub splits: Vec<HouseholdTxnSplit>,
    /// The invoice or expense in a finance instance this transaction is
    /// the bank's side of (`linkHouseholdFinanceRecord`). Ids only: read
    /// the record itself through the finance API, which needs a
    /// membership of that instance.
    pub finance_link: Option<HouseholdFinanceLink>,
}

/// What a linked finance record is.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdFinanceLinkKind {
    /// Money received against a finalized invoice; the record is the invoice.
    InvoicePayment,
    /// The payment of an expense.
    Expense,
}

impl From<HouseholdFinanceLinkKind> for db::FinanceLinkKind {
    fn from(k: HouseholdFinanceLinkKind) -> Self {
        match k {
            HouseholdFinanceLinkKind::InvoicePayment => Self::InvoicePayment,
            HouseholdFinanceLinkKind::Expense => Self::Expense,
        }
    }
}

/// A transaction's pointer to a record in a finance instance.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdFinanceLink {
    /// The finance instance the record is in.
    pub instance_id: ID,
    pub kind: HouseholdFinanceLinkKind,
    /// The invoice's or expense's id.
    pub record_id: ID,
}

/// One part of a split transaction. A value left `null` is the
/// transaction's own.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTxnSplit {
    /// Signed like the transaction's amount.
    pub amount_cents: i64,
    pub note: Option<String>,
    pub kind: Option<HouseholdTxnKind>,
    pub category: Option<String>,
    pub merchant_id: Option<ID>,
    pub tags: Option<Vec<String>>,
    pub beneficiary_person_id: Option<ID>,
    pub essential: Option<bool>,
    pub business: Option<bool>,
    pub event_id: Option<ID>,
    /// The days this part covers; `null` is the transaction's own spread,
    /// if it has one.
    pub spread: Option<HouseholdSpread>,
}

impl From<&db::TxnSplit> for HouseholdTxnSplit {
    fn from(s: &db::TxnSplit) -> Self {
        let v = &s.values;
        Self {
            amount_cents: s.amount_cents,
            note: s.note.clone(),
            kind: v.kind.map(Into::into),
            category: v.category.clone(),
            merchant_id: v.merchant_id.clone().map(ID),
            tags: v.tags.clone(),
            beneficiary_person_id: v.beneficiary_person_id.clone().map(ID),
            essential: v.essential,
            business: v.business,
            event_id: v.event_id.clone().map(ID),
            spread: v
                .spread
                .as_ref()
                .and_then(db::SpreadSpec::dates)
                .map(Into::into),
        }
    }
}

impl From<&db::TxnEnrichment> for HouseholdEnrichmentValues {
    fn from(e: &db::TxnEnrichment) -> Self {
        Self {
            kind: e.kind.map(Into::into),
            category: e.category.clone(),
            merchant_id: e.merchant_id.clone().map(ID),
            tags: e.tags.clone(),
            beneficiary_person_id: e.beneficiary_person_id.clone().map(ID),
            essential: e.essential,
            business: e.business,
            event_id: e.event_id.clone().map(ID),
            spread: e.spread.as_ref().map(Into::into),
            spread_months: None,
            aud_cents: e.aud_cents,
        }
    }
}

impl From<&db::TxnEnrichment> for HouseholdTxnLinks {
    fn from(e: &db::TxnEnrichment) -> Self {
        Self {
            transfer_txn_id: e.transfer_txn_id.clone().map(ID),
            refund_of_txn_id: e.refund_of_txn_id.clone().map(ID),
            refunded_by_txn_ids: e.refunded_by_txn_ids.iter().cloned().map(ID).collect(),
            splits: e.splits.iter().map(Into::into).collect(),
            finance_link: e.finance_link.as_ref().map(|l| HouseholdFinanceLink {
                instance_id: ID(l.instance_id.clone()),
                kind: match l.kind {
                    db::FinanceLinkKind::InvoicePayment => HouseholdFinanceLinkKind::InvoicePayment,
                    db::FinanceLinkKind::Expense => HouseholdFinanceLinkKind::Expense,
                },
                record_id: ID(l.id.clone()),
            }),
        }
    }
}

/// Enrichment values to set; a field left out is left alone. A blank string
/// or an empty `tags` is refused — clearing is `clear` on a confirmation.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdEnrichmentInput {
    pub kind: Option<HouseholdTxnKind>,
    /// A category id from `householdCategories`.
    pub category: Option<String>,
    /// A merchant of this household (`householdMerchants`).
    pub merchant_id: Option<ID>,
    /// Lowercased and de-duplicated; at most 10.
    pub tags: Option<Vec<String>>,
    /// A person of this household.
    pub beneficiary_person_id: Option<ID>,
    pub essential: Option<bool>,
    pub business: Option<bool>,
    /// An event of this household (`householdEvents`), not archived.
    pub event_id: Option<ID>,
    /// The days it covers, so its spending is counted over them instead
    /// of on the day it was paid. Not on a linked transfer; on a rule,
    /// `months` only.
    pub spread: Option<HouseholdSpreadInput>,
}

/// One transaction's proposed enrichment.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdEnrichmentProposal {
    pub txn_id: ID,
    #[graphql(flatten)]
    pub values: HouseholdEnrichmentInput,
    /// 0–100: how sure the proposer is, across the fields given.
    pub confidence: i32,
}

/// One transaction's confirmation: `values` are set as the person's own,
/// `clear` removes fields, and every other field already set is confirmed.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdEnrichmentConfirmation {
    pub txn_id: ID,
    #[graphql(flatten)]
    pub values: HouseholdEnrichmentInput,
    #[graphql(default)]
    pub clear: Vec<HouseholdEnrichmentField>,
}

/// What a propose/confirm did to one transaction.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdEnrichmentResult {
    pub transaction: HouseholdTransaction,
    /// Fields that changed (set, cleared or confirmed).
    pub applied: Vec<HouseholdEnrichmentField>,
    /// Proposed fields left alone because a person set or confirmed them.
    pub skipped: Vec<HouseholdEnrichmentField>,
}

/// An assignable category (the list is fixed in code).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdCategory {
    /// `group.leaf` — what a transaction stores.
    pub id: String,
    pub group: String,
    pub label: String,
}

/// `householdCategories`.
pub fn categories() -> Vec<HouseholdCategory> {
    household::category::CATEGORIES
        .iter()
        .map(|c| HouseholdCategory {
            id: c.id.to_string(),
            group: c.group_label.to_string(),
            label: c.label.to_string(),
        })
        .collect()
}

/// Who a transaction was with (`household_merchant`).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdMerchant {
    pub id: ID,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<db::HouseholdMerchant> for HouseholdMerchant {
    fn from(m: db::HouseholdMerchant) -> Self {
        Self {
            id: ID(m.id),
            name: m.name,
            created_at: m.created_at as i64,
            updated_at: m.updated_at as i64,
        }
    }
}

/// A one-off a household's transactions can belong to — a trip, a build
/// (`householdEvents`). A transaction's `eventId` is one of these.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdEvent {
    pub id: ID,
    /// Unique in the household, ignoring case.
    pub name: String,
    /// What belongs to it: dates, places, the kinds of transaction.
    pub description: Option<String>,
    /// Hidden, and no longer given to transactions; those that have it keep
    /// it.
    pub archived: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<db::HouseholdEvent> for HouseholdEvent {
    fn from(e: db::HouseholdEvent) -> Self {
        Self {
            id: ID(e.id),
            name: e.name,
            description: e.description,
            archived: e.archived,
            created_at: e.created_at as i64,
            updated_at: e.updated_at as i64,
        }
    }
}

impl From<HouseholdEnrichmentInput> for service::enrichment::EnrichmentInput {
    fn from(v: HouseholdEnrichmentInput) -> Self {
        Self {
            kind: v.kind.map(Into::into),
            category: v.category,
            merchant_id: v.merchant_id.map(|i| i.0),
            tags: v.tags,
            beneficiary_person_id: v.beneficiary_person_id.map(|i| i.0),
            essential: v.essential,
            business: v.business,
            event_id: v.event_id.map(|i| i.0),
            spread: v.spread.map(Into::into),
        }
    }
}

impl From<HouseholdEnrichmentProposal> for service::enrichment::Proposal {
    fn from(p: HouseholdEnrichmentProposal) -> Self {
        Self {
            txn_id: p.txn_id.0,
            values: p.values.into(),
            confidence: p.confidence,
        }
    }
}

impl From<HouseholdEnrichmentConfirmation> for service::enrichment::Confirmation {
    fn from(c: HouseholdEnrichmentConfirmation) -> Self {
        Self {
            txn_id: c.txn_id.0,
            values: c.values.into(),
            clear: into_all(c.clear),
        }
    }
}

impl From<service::enrichment::Enriched> for HouseholdEnrichmentResult {
    fn from(e: service::enrichment::Enriched) -> Self {
        Self {
            transaction: e.txn.into(),
            applied: into_all(e.applied),
            skipped: into_all(e.skipped),
        }
    }
}

pub(super) fn caller_user_id<'a>(ctx: &'a Context<'_>) -> Option<&'a str> {
    match ctx.data_opt::<AuthInfo>() {
        Some(AuthInfo::User { id, .. }) => Some(id.as_str()),
        _ => None,
    }
}

/// Why a transaction needs review.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdReviewReason {
    /// It has no kind yet, so no report can count it correctly.
    NoKind,
    /// A field was proposed with low confidence and nobody has confirmed it.
    LowConfidence,
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdReviewItem {
    pub transaction: HouseholdTransaction,
    pub reason: HouseholdReviewReason,
}

/// `householdNeedsReview`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdReviewQueue {
    /// How many transactions need review in all; `items` holds the oldest
    /// `limit` of them.
    pub total: i32,
    pub items: Vec<HouseholdReviewItem>,
    /// Open import conflicts (`householdConflicts`), which also need a person.
    pub open_conflicts: i32,
    /// Transactions a person flagged for follow-up (`householdFollowUps`):
    /// they are waiting to be asked about those.
    pub follow_ups: i32,
    /// Provisional transactions still waiting for their bank transaction
    /// (`householdProvisionalTransactions`).
    pub provisional: i32,
    /// Those of them whose account's imports have gone a week past them:
    /// each wants matching to its bank transaction, or voiding.
    pub stale_provisional: i32,
}

impl From<service::review::ReviewQueue> for HouseholdReviewQueue {
    fn from(q: service::review::ReviewQueue) -> Self {
        use household::enrich::ReviewReason;
        Self {
            total: q.total,
            items: q
                .items
                .into_iter()
                .map(|(t, reason)| HouseholdReviewItem {
                    transaction: t.into(),
                    reason: match reason {
                        ReviewReason::NoKind => HouseholdReviewReason::NoKind,
                        ReviewReason::LowConfidence => HouseholdReviewReason::LowConfidence,
                    },
                })
                .collect(),
            open_conflicts: q.open_conflicts,
            follow_ups: q.follow_ups,
            provisional: q.provisional,
            stale_provisional: q.stale_provisional,
        }
    }
}

/// How an enrichment change was made.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdEnrichmentAction {
    Propose,
    Confirm,
    /// A follow-up flag was set or cleared; `fields` is empty and the
    /// values didn't change.
    FollowUp,
    /// A provisional transaction was matched to this one and its values
    /// merged in (`matchHouseholdProvisionalTransaction`).
    Match,
    /// That match was undone and the values put back as they were.
    Unmatch,
    /// A provisional transaction's own facts (date, amount, currency,
    /// description, account) were corrected; `fields` is empty and the
    /// values didn't change (`updateHouseholdProvisionalTransaction`).
    Edit,
}

/// One change to a transaction's enrichment (`household_enrichment_event`).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdEnrichmentEvent {
    pub id: ID,
    pub created_at: i64,
    pub action: HouseholdEnrichmentAction,
    pub source: HouseholdEnrichmentSource,
    /// The proposal's confidence (none for a confirmation).
    pub confidence: Option<i32>,
    /// The fields that changed.
    pub fields: Vec<HouseholdEnrichmentField>,
    /// The enrichment after the change.
    pub after: HouseholdEnrichmentValues,
    /// The links and split after the change.
    pub links_after: HouseholdTxnLinks,
}

impl From<db::HouseholdEnrichmentEvent> for HouseholdEnrichmentEvent {
    fn from(e: db::HouseholdEnrichmentEvent) -> Self {
        Self {
            id: ID(e.id),
            created_at: e.created_at as i64,
            action: match e.action {
                db::EnrichmentAction::Propose => HouseholdEnrichmentAction::Propose,
                db::EnrichmentAction::Confirm => HouseholdEnrichmentAction::Confirm,
                db::EnrichmentAction::FollowUp => HouseholdEnrichmentAction::FollowUp,
                db::EnrichmentAction::Match => HouseholdEnrichmentAction::Match,
                db::EnrichmentAction::Unmatch => HouseholdEnrichmentAction::Unmatch,
                db::EnrichmentAction::Edit => HouseholdEnrichmentAction::Edit,
            },
            source: e.source.into(),
            confidence: e.confidence.map(Into::into),
            fields: e
                .fields
                .iter()
                .filter_map(|f| household::enrich::Field::parse(f))
                .map(Into::into)
                .collect(),
            after: (&e.after).into(),
            links_after: (&e.after).into(),
        }
    }
}

// ── Links: transfers, refunds, splits ───────────────────────────────────────

/// Which link `unlinkHouseholdTransaction` removes.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdLinkKind {
    /// The link to the other side of a transfer; removed from both sides.
    Transfer,
    /// A refund's link to its purchase; name the refund.
    Refund,
}

/// What a link or unlink did.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdLinkResult {
    /// The transactions involved, as they are now — the one named first,
    /// then the other.
    pub transactions: Vec<HouseholdTransaction>,
    /// `false` when they were already linked (or unlinked) like that and
    /// nothing was written.
    pub changed: bool,
}

/// One part of a split.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdSplitInput {
    /// Signed like the transaction's amount (a purchase's parts are
    /// negative); the parts must add up to it exactly.
    pub amount_cents: i64,
    /// What the part is, in a few words (at most 100 characters).
    pub note: Option<String>,
    /// What differs from the transaction's own values.
    #[graphql(flatten)]
    pub values: HouseholdEnrichmentInput,
}

/// A pair that looks like one transfer between two accounts.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTransferSuggestion {
    /// The money-out side.
    pub from_transaction: HouseholdTransaction,
    /// The money-in side.
    pub to_transaction: HouseholdTransaction,
    pub days_apart: i32,
    /// A reference both descriptions carry — strong evidence when present.
    pub shared_reference: Option<String>,
    /// How many other transactions either side could equally pair with;
    /// `0` means each is the other's only candidate.
    pub alternatives: i32,
}

/// `householdTransferSuggestions`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdTransferSuggestions {
    /// How many pairs there are in all; `suggestions` holds the first `limit`.
    pub total: i32,
    pub suggestions: Vec<HouseholdTransferSuggestion>,
}

impl From<HouseholdSplitInput> for service::links::SplitInput {
    fn from(p: HouseholdSplitInput) -> Self {
        Self {
            amount_cents: p.amount_cents,
            note: p.note,
            values: p.values.into(),
        }
    }
}

impl From<HouseholdLinkKind> for service::links::LinkKind {
    fn from(k: HouseholdLinkKind) -> Self {
        match k {
            HouseholdLinkKind::Transfer => Self::Transfer,
            HouseholdLinkKind::Refund => Self::Refund,
        }
    }
}

impl From<service::links::Linked> for HouseholdLinkResult {
    fn from(l: service::links::Linked) -> Self {
        Self {
            transactions: into_all(l.txns),
            changed: l.changed,
        }
    }
}

impl From<service::links::TransferSuggestions> for HouseholdTransferSuggestions {
    fn from(s: service::links::TransferSuggestions) -> Self {
        Self {
            total: s.total as i32,
            suggestions: s
                .suggestions
                .into_iter()
                .map(|s| HouseholdTransferSuggestion {
                    from_transaction: s.from.into(),
                    to_transaction: s.to.into(),
                    days_apart: s.days_apart as i32,
                    shared_reference: s.shared_reference,
                    alternatives: s.alternatives as i32,
                })
                .collect(),
        }
    }
}

// ── Spending summary ────────────────────────────────────────────────────────

/// How `householdSpendingSummary` groups spending.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdSpendingGroupBy {
    /// By category (`food.groceries`).
    Category,
    /// By the category's group (`food`).
    CategoryGroup,
    Merchant,
    /// By who it was for; the group with no key is the household.
    Beneficiary,
    Account,
    /// By calendar month (`YYYY-MM`), oldest first.
    Month,
    Event,
}

impl From<HouseholdSpendingGroupBy> for household::summary::GroupBy {
    fn from(g: HouseholdSpendingGroupBy) -> Self {
        use HouseholdSpendingGroupBy as G;
        match g {
            G::Category => Self::Category,
            G::CategoryGroup => Self::CategoryGroup,
            G::Merchant => Self::Merchant,
            G::Beneficiary => Self::Beneficiary,
            G::Account => Self::Account,
            G::Month => Self::Month,
            G::Event => Self::Event,
        }
    }
}

/// One group of a spending summary.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpendingGroup {
    /// What the group is: a category id or group, a merchant, person or
    /// account id, a month, an event. `null` for spending with no value
    /// for the grouping (no category, no merchant, the household as
    /// beneficiary, no event).
    pub key: Option<String>,
    /// The key's name, for display.
    pub label: String,
    /// Net of refunds, in AUD cents; negative when refunds outweigh
    /// purchases.
    pub spend_cents: i64,
    /// The same without spending that belongs to an event.
    pub baseline_spend_cents: i64,
    /// Lines counted (each part of a split counts).
    pub count: i32,
}

/// Money in and out for one kind, in AUD cents.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdKindTotal {
    pub kind: HouseholdTxnKind,
    pub money_in_cents: i64,
    /// Positive: what went out.
    pub money_out_cents: i64,
    pub count: i32,
}

/// Transactions with a real amount and no kind yet, in AUD cents.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdUnclassified {
    pub count: i32,
    pub money_in_cents: i64,
    /// Positive: what went out.
    pub money_out_cents: i64,
}

/// Lines left out for want of an exchange rate.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdUnconverted {
    pub currency: String,
    pub count: i32,
    /// In that currency, signed.
    pub amount_cents: i64,
}

/// `householdSpendingSummary`'s result. Every amount is AUD cents.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpendingSummary {
    pub from: String,
    pub to: String,
    pub currency: String,
    /// Household spending: kind `SPEND` net of `REFUND`, after the filters.
    pub spend_cents: i64,
    /// The same without spending that belongs to an event.
    pub baseline_spend_cents: i64,
    /// Spending flagged `business`: the sole trader's, in no group.
    pub business_spend_cents: i64,
    /// The part of `spendCents` with no category.
    pub uncategorised_spend_cents: i64,
    /// Largest first (months oldest first).
    pub groups: Vec<HouseholdSpendingGroup>,
    /// Every kind in the period, whatever the filters: transfers, income,
    /// fees, interest and tax are here, not in the spending.
    pub kinds: Vec<HouseholdKindTotal>,
    /// What has no kind yet, so is counted nowhere above.
    pub unclassified: HouseholdUnclassified,
    pub unconverted: Vec<HouseholdUnconverted>,
    /// Transactions in the period still in the review queue: the figures
    /// may move once they are settled.
    pub needs_review_count: i32,
    /// How payments with a spread were counted.
    pub basis: HouseholdSpendingBasis,
    /// The part of `spendCents` from payments made before the period,
    /// spread into it. Zero on the `PAID` basis, like the next two.
    pub spread_from_earlier_cents: i64,
    /// The part of `spendCents` from payments made after the period,
    /// spread back into it (bills in arrears) — so a recent month is short
    /// until its bill is paid.
    pub spread_from_later_cents: i64,
    /// Spending paid in the period that its spread counts outside it, so
    /// is not in `spendCents`. After the filters, like it.
    pub spread_out_cents: i64,
    /// The part of `spendCents` from provisional transactions: entered
    /// from a receipt and not yet seen in a bank's export. One whose bank
    /// transaction has since been imported without the two being matched
    /// is counted twice.
    pub provisional_spend_cents: i64,
    /// Provisional transactions dated in the period, whatever the filters.
    pub provisional_count: i32,
}

/// Filters for `householdSpendingSummary`. Each narrows the spending
/// (`spendCents`, the groups); `accountId` narrows everything.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdSpendingFilter {
    pub account_id: Option<ID>,
    /// A category id (`food.groceries`), or a group (`food`).
    pub category: Option<String>,
    pub merchant_id: Option<ID>,
    pub beneficiary_person_id: Option<ID>,
    /// An event of this household; an id it doesn't have is refused.
    pub event_id: Option<ID>,
}

impl From<HouseholdSpendingFilter> for service::spending::SpendingFilter {
    fn from(f: HouseholdSpendingFilter) -> Self {
        Self {
            account_id: f.account_id.map(|i| i.0),
            category: f.category,
            merchant_id: f.merchant_id.map(|i| i.0),
            beneficiary_person_id: f.beneficiary_person_id.map(|i| i.0),
            event_id: f.event_id.map(|i| i.0),
        }
    }
}

impl From<household::summary::Unconverted> for HouseholdUnconverted {
    fn from(u: household::summary::Unconverted) -> Self {
        Self {
            currency: u.currency,
            count: u.count as i32,
            amount_cents: u.amount_cents,
        }
    }
}

impl From<service::spending::SpendingSummary> for HouseholdSpendingSummary {
    fn from(r: service::spending::SpendingSummary) -> Self {
        let t = r.totals;
        Self {
            from: r.from,
            to: r.to,
            currency: household::summary::REPORT_CURRENCY.to_string(),
            spend_cents: t.spend_cents,
            baseline_spend_cents: t.baseline_spend_cents,
            business_spend_cents: t.business_spend_cents,
            uncategorised_spend_cents: t.uncategorised_spend_cents,
            groups: t
                .groups
                .into_iter()
                .zip(r.labels)
                .map(|(g, label)| HouseholdSpendingGroup {
                    label,
                    key: g.key,
                    spend_cents: g.spend_cents,
                    baseline_spend_cents: g.baseline_spend_cents,
                    count: g.count as i32,
                })
                .collect(),
            kinds: t
                .kinds
                .iter()
                .map(|k| HouseholdKindTotal {
                    kind: k.kind.into(),
                    money_in_cents: k.money_in_cents,
                    money_out_cents: k.money_out_cents,
                    count: k.count as i32,
                })
                .collect(),
            unclassified: HouseholdUnclassified {
                count: t.unclassified.count as i32,
                money_in_cents: t.unclassified.money_in_cents,
                money_out_cents: t.unclassified.money_out_cents,
            },
            unconverted: into_all(t.unconverted),
            needs_review_count: t.needs_review_count as i32,
            basis: r.basis.into(),
            spread_from_earlier_cents: t.spread_from_earlier_cents,
            spread_from_later_cents: t.spread_from_later_cents,
            spread_out_cents: t.spread_out_cents,
            provisional_spend_cents: t.provisional_spend_cents,
            provisional_count: t.provisional_count as i32,
        }
    }
}

/// One line the spending figures count: a transaction, or one part of a
/// split one, with the values it ends up with and its amount in AUD.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpendingLine {
    pub transaction: HouseholdTransaction,
    /// The day the line is counted on: the transaction's posted date, or,
    /// for a stretch of a spread payment, the first of its days. Its month
    /// is the month the summary groups it under.
    pub date: String,
    /// Set when the line is one calendar month's stretch of a payment
    /// with a spread; `amountCents` is then that stretch's share.
    pub spread: Option<HouseholdLineSpread>,
    /// The part's position in the transaction's split; `null` when it
    /// isn't split.
    pub part: Option<i32>,
    /// AUD cents, signed like the transaction (money out is negative),
    /// converted at the rate on or before its date.
    pub amount_cents: i64,
    /// `null`: nobody has said what it is, so it is counted nowhere.
    pub kind: Option<HouseholdTxnKind>,
    /// After a split part's own values and, for a refund, its purchase's.
    pub category: Option<String>,
    pub merchant_id: Option<ID>,
    pub beneficiary_person_id: Option<ID>,
    pub event_id: Option<ID>,
    /// The sole-trader business's, not the household's.
    pub business: bool,
    /// Counts in household spending: a `SPEND` or `REFUND` that isn't the
    /// business's. Spending is the negative of `amountCents`.
    pub spending: bool,
}

/// What a spread line is a stretch of.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdLineSpread {
    /// The whole spread, both inclusive.
    pub from: String,
    pub to: String,
    /// The last of this line's days (its first is the line's `date`).
    pub until: String,
    /// The whole payment — or part of a split one — in AUD cents.
    pub whole_amount_cents: i64,
}

/// `householdSpendingLines`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpendingLines {
    /// Oldest first, by the day each is counted on.
    pub lines: Vec<HouseholdSpendingLine>,
    /// How payments with a spread were counted.
    pub basis: HouseholdSpendingBasis,
    /// Household spending paid in the period that its spread counts
    /// outside it, so is in no line. Zero on the `PAID` basis.
    pub spread_out_cents: i64,
    /// Lines left out for want of an exchange rate.
    pub unconverted: Vec<HouseholdUnconverted>,
}

impl From<service::spending::SpendingLine> for HouseholdSpendingLine {
    fn from(l: service::spending::SpendingLine) -> Self {
        Self {
            transaction: l.txn.into(),
            date: l.date,
            spread: l.spread.map(|s| HouseholdLineSpread {
                from: s.from,
                to: s.to,
                until: s.until,
                whole_amount_cents: s.whole_cents,
            }),
            part: l.part.map(|p| p as i32),
            amount_cents: l.amount_cents,
            kind: l.kind.map(Into::into),
            category: l.category,
            merchant_id: l.merchant_id.map(ID),
            beneficiary_person_id: l.beneficiary_person_id.map(ID),
            event_id: l.event_id.map(ID),
            business: l.business,
            spending: l.spending,
        }
    }
}

impl From<service::spending::SpendingLines> for HouseholdSpendingLines {
    fn from(r: service::spending::SpendingLines) -> Self {
        Self {
            lines: into_all(r.lines),
            basis: r.basis.into(),
            spread_out_cents: r.spread_out_cents,
            unconverted: into_all(r.unconverted),
        }
    }
}

// ── Rules ───────────────────────────────────────────────────────────────────

/// Which transactions a rule applies to: every condition given must hold.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdRuleMatchInput {
    /// Text the bank's description contains, ignoring case and spacing; at
    /// least 3 characters.
    pub description_contains: Option<String>,
    /// The bank's own transaction type, exactly (ignoring case).
    pub bank_txn_type: Option<String>,
    /// The bank's own category, exactly (ignoring case).
    pub bank_category: Option<String>,
    /// Only this account.
    pub account_id: Option<ID>,
    /// Inclusive bounds on the signed amount (a purchase is negative).
    pub amount_min_cents: Option<i64>,
    pub amount_max_cents: Option<i64>,
}

/// A rule, whole: `updateHouseholdRule` replaces every part.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdRuleInput {
    pub name: String,
    /// 0–10,000, default 100. Lower runs first, and for each field the
    /// first matching rule wins.
    pub priority: Option<i32>,
    /// A disabled rule is kept but never applied.
    #[graphql(default)]
    pub disabled: bool,
    #[graphql(name = "match")]
    pub matcher: HouseholdRuleMatchInput,
    /// The enrichment values it sets; at least one.
    pub set: HouseholdEnrichmentInput,
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdRuleMatch {
    pub description_contains: Option<String>,
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub account_id: Option<ID>,
    pub amount_min_cents: Option<i64>,
    pub amount_max_cents: Option<i64>,
}

/// "Transactions like this mean that": applied by code to new imports and
/// on demand, as source `RULE`.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdRule {
    pub id: ID,
    pub name: String,
    pub priority: i32,
    pub disabled: bool,
    #[graphql(name = "match")]
    pub matcher: HouseholdRuleMatch,
    pub set: HouseholdEnrichmentValues,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<db::HouseholdRule> for HouseholdRule {
    fn from(r: db::HouseholdRule) -> Self {
        let f = r.fields;
        Self {
            id: ID(r.id),
            name: f.name,
            priority: f.priority,
            disabled: f.disabled,
            matcher: HouseholdRuleMatch {
                description_contains: f.matcher.description_contains,
                bank_txn_type: f.matcher.bank_txn_type,
                bank_category: f.matcher.bank_category,
                account_id: f.matcher.account_id.map(ID),
                amount_min_cents: f.matcher.amount_min_cents,
                amount_max_cents: f.matcher.amount_max_cents,
            },
            set: HouseholdEnrichmentValues {
                kind: f.set.kind.map(Into::into),
                category: f.set.category,
                merchant_id: f.set.merchant_id.map(ID),
                tags: f.set.tags.unwrap_or_default(),
                beneficiary_person_id: f.set.beneficiary_person_id.map(ID),
                essential: f.set.essential,
                business: f.set.business,
                event_id: f.set.event_id.map(ID),
                spread: None,
                spread_months: match f.set.spread {
                    Some(db::SpreadSpec::Months { months, backward }) => {
                        Some(HouseholdSpreadMonths {
                            months: months as i32,
                            backward,
                        })
                    }
                    _ => None,
                },
                aud_cents: None,
            },
            created_at: r.created_at as i64,
            updated_at: r.updated_at as i64,
        }
    }
}

/// What a matcher catches among the transactions already imported.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdRuleMatches {
    /// How many transactions match.
    pub total: i32,
    /// The newest of them, newest first.
    pub transactions: Vec<HouseholdTransaction>,
}

/// What `applyHouseholdRules` did.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdRulesApplied {
    /// Transactions looked at.
    pub checked: i32,
    /// Transactions whose enrichment changed.
    pub changed: i32,
    /// The call stopped at its write limit: call it again to carry on.
    pub more: bool,
}

impl From<HouseholdRuleMatchInput> for service::rules::RuleMatchInput {
    fn from(m: HouseholdRuleMatchInput) -> Self {
        Self {
            description_contains: m.description_contains,
            bank_txn_type: m.bank_txn_type,
            bank_category: m.bank_category,
            account_id: m.account_id.map(|i| i.0),
            amount_min_cents: m.amount_min_cents,
            amount_max_cents: m.amount_max_cents,
        }
    }
}

impl From<HouseholdRuleInput> for service::rules::RuleInput {
    fn from(r: HouseholdRuleInput) -> Self {
        Self {
            name: r.name,
            priority: r.priority,
            disabled: r.disabled,
            matcher: r.matcher.into(),
            set: r.set.into(),
        }
    }
}

impl From<service::rules::RuleMatches> for HouseholdRuleMatches {
    fn from(m: service::rules::RuleMatches) -> Self {
        Self {
            total: m.total as i32,
            transactions: into_all(m.txns),
        }
    }
}

impl From<service::rules::RulesApplied> for HouseholdRulesApplied {
    fn from(r: service::rules::RulesApplied) -> Self {
        Self {
            checked: r.checked,
            changed: r.changed,
            more: r.more,
        }
    }
}
