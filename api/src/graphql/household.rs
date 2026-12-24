//! GraphQL types and resolver bodies for household instances (see CLAUDE.md's
//! "Household" entry). The resolvers themselves sit on `QueryRoot`/
//! `MutationRoot` like everything else and call into here, which keeps the
//! already-large `query.rs`/`mutations.rs` from growing by much.
//!
//! Every operation is `Member` (owner or agent) of a **household** instance;
//! another kind is refused with a plain validation error through
//! `db::require_instance_kind`, like the finance operations. Id-only reads
//! and writes answer `null`/`NOT_FOUND` alike for a missing row and one in an
//! instance the caller isn't a member of. Superusers get nothing — no
//! `Member` — the same boundary as tickets and finance.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasStorage};
use crate::auth::AuthInfo;
use crate::db;
use crate::db::Handler as _;
use crate::finance;
use crate::household::search::{self, Hit, Search};
use crate::household::{self, fx, summary};

use super::auth::is_member;
use super::error::ApiError;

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

// ── Resolver bodies ─────────────────────────────────────────────────────────

/// The instance, refused unless it's a household one: `NOT_FOUND` when
/// missing, a validation error for another kind (`require_instance_kind`).
/// The caller's `Member` guard has already run.
pub(super) async fn household_instance<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<db::Instance> {
    let instance = app
        .db()
        .get_instances(&[instance_id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|i| !i.deleted)
        .ok_or_else(|| ApiError::not_found("Instance", instance_id))?;
    db::require_instance_kind(&instance, db::InstanceKind::Household).map_err(|e| anyhow!(e))?;
    Ok(instance)
}

pub(super) fn caller_memberships<'a>(
    ctx: &'a Context<'_>,
) -> Result<&'a [crate::auth::Membership]> {
    match ctx.data_opt::<AuthInfo>() {
        Some(AuthInfo::User { memberships, .. }) => Ok(memberships.as_slice()),
        _ => Err(ApiError::forbidden("Must be authenticated as a user").into()),
    }
}

/// A person by id, `None` unless the caller is a member of its instance.
pub async fn load_person<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
) -> Result<Option<db::HouseholdPerson>> {
    let memberships = caller_memberships(ctx)?;
    Ok(app
        .db()
        .get_household_people(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|p| is_member(memberships, &p.instance_id)))
}

/// An account by id, `None` unless the caller is a member of its instance.
pub async fn load_account<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
) -> Result<Option<db::HouseholdAccount>> {
    let memberships = caller_memberships(ctx)?;
    Ok(app
        .db()
        .get_household_accounts(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|a| is_member(memberships, &a.instance_id)))
}

/// `householdPeople`: sorted by name, archived ones only on request.
pub async fn list_people<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    include_archived: bool,
) -> Result<Vec<db::HouseholdPerson>> {
    household_instance(app, instance_id).await?;
    let mut people = app
        .db()
        .list_household_people_by_instance(instance_id)
        .await?;
    if !include_archived {
        people.retain(|p| !p.archived);
    }
    people.sort_by_key(|p| p.fields.name.to_lowercase());
    Ok(people)
}

/// `householdAccounts`: open ones first, each group by name; closed ones
/// only on request.
pub async fn list_accounts<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    include_closed: bool,
    card_ending: Option<&str>,
) -> Result<Vec<db::HouseholdAccount>> {
    household_instance(app, instance_id).await?;
    let mut accounts = app
        .db()
        .list_household_accounts_by_instance(instance_id)
        .await?;
    if !include_closed {
        accounts.retain(|a| a.fields.closed_on.is_none());
    }
    if let Some(raw) = card_ending {
        let ending = household::normalize_card_ending(raw).map_err(|e| anyhow!(e))?;
        accounts.retain(|a| a.fields.card_endings.contains(&ending));
    }
    accounts.sort_by_key(|a| (a.fields.closed_on.is_some(), a.fields.name.to_lowercase()));
    Ok(accounts)
}

pub async fn create_person<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    input: &HouseholdPersonInput,
) -> Result<db::HouseholdPerson> {
    let instance = household_instance(app, instance_id).await?;
    let fields = household::validate_person_fields(&input.name, input.kind.into())
        .map_err(|e| anyhow!(e))?;
    Ok(app
        .db()
        .create_household_person(&instance.id, &fields)
        .await?)
}

pub async fn update_person<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
    input: &HouseholdPersonInput,
    archived: bool,
) -> Result<db::HouseholdPerson> {
    let current = load_person(ctx, app, id)
        .await?
        .ok_or_else(|| ApiError::not_found("HouseholdPerson", id))?;
    let fields = household::validate_person_fields(&input.name, input.kind.into())
        .map_err(|e| anyhow!(e))?;
    app.db()
        .update_household_person(&current.id, &fields, archived)
        .await?;
    Ok(db::HouseholdPerson {
        fields,
        archived,
        updated_at: crate::clock::now_sec(),
        ..current
    })
}

/// Validate `input` against the instance's current accounts and people.
async fn account_fields<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    self_id: Option<&str>,
    input: &HouseholdAccountInput,
) -> Result<db::HouseholdAccountFields> {
    let accounts = app
        .db()
        .list_household_accounts_by_instance(instance_id)
        .await?;
    let people = app
        .db()
        .list_household_people_by_instance(instance_id)
        .await?;
    let holders: Vec<String> = input
        .holder_person_ids
        .iter()
        .map(|i| i.to_string())
        .collect();
    household::validate_account_fields(
        &household::AccountInput {
            name: &input.name,
            institution: &input.institution,
            account_type: Some(input.account_type.into()),
            currency: input.currency.as_deref(),
            account_number: input.account_number.as_deref(),
            card_endings: &input.card_endings,
            holder_person_ids: &holders,
            offsets_account_id: input.offsets_account_id.as_ref().map(|i| i.as_str()),
            opened_on: input.opened_on.as_deref(),
            closed_on: input.closed_on.as_deref(),
            notes: input.notes.as_deref(),
        },
        self_id,
        &accounts,
        &people,
    )
    .map_err(|e| anyhow!(e))
}

pub async fn create_account<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    input: &HouseholdAccountInput,
) -> Result<db::HouseholdAccount> {
    let instance = household_instance(app, instance_id).await?;
    let fields = account_fields(app, &instance.id, None, input).await?;
    Ok(app
        .db()
        .create_household_account(&instance.id, &fields)
        .await?)
}

pub async fn update_account<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
    input: &HouseholdAccountInput,
) -> Result<db::HouseholdAccount> {
    let current = load_account(ctx, app, id)
        .await?
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", id))?;
    let fields = account_fields(app, &current.instance_id, Some(&current.id), input).await?;
    app.db()
        .update_household_account(&current.id, &fields)
        .await?;
    Ok(db::HouseholdAccount {
        fields,
        updated_at: crate::clock::now_sec(),
        ..current
    })
}

// ── FX rates ────────────────────────────────────────────────────────────────

/// The longest span `householdFxRates` returns, in days (two years, like the
/// finance reports): ~500 business-day rows.
const MAX_FX_RANGE_DAYS: i64 = 731;

/// `importHouseholdFxRates`: the caller's `InstanceOwner` guard has run.
/// Parses RBA table F11.1 (`household::fx::parse_rba_f11`) and upserts every
/// AUD/USD rate; a file that doesn't parse writes nothing.
pub async fn import_fx_rates<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    csv: &str,
) -> Result<FxImportResult> {
    let instance = household_instance(app, instance_id).await?;
    if csv.len() > fx::MAX_CSV_BYTES {
        return Err(anyhow!(
            "csv is too large ({} bytes; at most {})",
            csv.len(),
            fx::MAX_CSV_BYTES
        ));
    }
    let parsed = fx::parse_rba_f11(csv).map_err(|e| anyhow!(e))?;
    if parsed.rates.len() > fx::MAX_RATES {
        return Err(anyhow!(
            "csv has {} rates; at most {} per import",
            parsed.rates.len(),
            fx::MAX_RATES
        ));
    }
    if parsed.rates.is_empty() {
        return Err(anyhow!("csv contains no AUD/USD rates"));
    }
    let imported = app
        .db()
        .put_household_fx_rates(
            &instance.id,
            fx::PAIR_AUDUSD,
            fx::SOURCE_RBA_F11,
            &parsed.rates,
        )
        .await?;
    let first_date = parsed.rates.iter().map(|r| r.date.as_str()).min();
    let last_date = parsed.rates.iter().map(|r| r.date.as_str()).max();
    Ok(FxImportResult {
        pair: fx::PAIR_AUDUSD.to_string(),
        imported: imported as i32,
        skipped: parsed.skipped as i32,
        first_date: first_date.map(str::to_string),
        last_date: last_date.map(str::to_string),
    })
}

/// `householdFxRate`: the nearest rate on or before `date`.
pub async fn fx_rate_on_or_before<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    date: &str,
    pair: &str,
) -> Result<Option<HouseholdFxRate>> {
    let instance = household_instance(app, instance_id).await?;
    let pair = fx::validate_pair(pair).map_err(|e| anyhow!(e))?;
    let date = finance::validate_item_date(date).map_err(|e| anyhow!(e))?;
    Ok(app
        .db()
        .get_household_fx_rate_on_or_before(&instance.id, pair, &date)
        .await?
        .map(HouseholdFxRate::from))
}

/// `householdFxRates`: rates dated `from..=to`, ascending.
pub async fn fx_rates_in_range<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    from: &str,
    to: &str,
    pair: &str,
) -> Result<Vec<HouseholdFxRate>> {
    let instance = household_instance(app, instance_id).await?;
    let pair = fx::validate_pair(pair).map_err(|e| anyhow!(e))?;
    let from = finance::validate_item_date(from).map_err(|e| anyhow!(e))?;
    let to = finance::validate_item_date(to).map_err(|e| anyhow!(e))?;
    let days = finance::report::days_between(&from, &to);
    if days < 0 {
        return Err(anyhow!("from must be on or before to"));
    }
    if days > MAX_FX_RANGE_DAYS {
        return Err(anyhow!("A range can cover at most two years"));
    }
    Ok(app
        .db()
        .list_household_fx_rates(&instance.id, pair, &from, &to)
        .await?
        .into_iter()
        .map(HouseholdFxRate::from)
        .collect())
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

/// The longest span `householdTransactions` returns, in days.
const MAX_TXN_RANGE_DAYS: i64 = 731;

/// `importHouseholdStatement`: an account the caller can see, in a live
/// household instance, then `household::import::import_file`.
pub async fn import_statement<A: App + HasDb + HasStorage>(
    ctx: &Context<'_>,
    app: &A,
    account_id: &str,
    filename: &str,
    content: &str,
) -> Result<HouseholdImportResult> {
    let account = load_account(ctx, app, account_id)
        .await?
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", account_id))?;
    household_instance(app, &account.instance_id).await?;
    let user_id = match ctx.data_opt::<AuthInfo>() {
        Some(AuthInfo::User { id, .. }) => Some(id.as_str()),
        _ => None,
    };
    let outcome = household::import::import_file(
        app.db(),
        app.storage(),
        &account,
        filename,
        content.as_bytes(),
        user_id,
    )
    .await?;
    let provisional_suggestions =
        super::household_provisional::suggestions_for_account(app, &account).await?;
    Ok(HouseholdImportResult {
        batch: outcome.batch.into(),
        already_imported: outcome.already_imported,
        provisional_suggestions,
    })
}

/// An account of `instance_id`, refused (`NOT_FOUND`) if it's another's.
pub(super) async fn instance_account<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    account_id: &str,
) -> Result<db::HouseholdAccount> {
    app.db()
        .get_household_accounts(&[account_id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|a| a.instance_id == instance_id)
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", account_id).into())
}

/// `householdImportBatches`: newest first, optionally one account's.
pub async fn list_import_batches<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    account_id: Option<&str>,
) -> Result<Vec<HouseholdImportBatch>> {
    let instance = household_instance(app, instance_id).await?;
    if let Some(a) = account_id {
        instance_account(app, &instance.id, a).await?;
    }
    Ok(app
        .db()
        .list_household_import_batches_by_instance(&instance.id)
        .await?
        .into_iter()
        .filter(|b| account_id.is_none_or(|a| b.account_id == a))
        .map(HouseholdImportBatch::from)
        .collect())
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

/// The ids of the instance's transactions with a live receipt.
async fn receipt_txn_ids<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<std::collections::HashSet<String>> {
    Ok(app
        .db()
        .list_household_receipt_txn_ids(instance_id)
        .await?
        .into_iter()
        .collect())
}

/// The earliest date with an AUD/USD rate on or before it, as far as
/// `txns` need to know: their earliest unconverted USD date when a rate
/// covers it, else the first rate after it; `None` when there is none.
async fn usd_rates_from<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    txns: &[db::HouseholdTxn],
) -> Result<Option<String>> {
    let Some(first) = txns
        .iter()
        .filter(|t| t.currency == "USD" && t.enrichment.aud_cents.is_none())
        .map(|t| t.posted_date.as_str())
        .min()
    else {
        return Ok(None);
    };
    let last = txns
        .iter()
        .map(|t| t.posted_date.as_str())
        .max()
        .unwrap_or(first);
    let db = app.db();
    if db
        .get_household_fx_rate_on_or_before(instance_id, fx::PAIR_AUDUSD, first)
        .await?
        .is_some()
    {
        return Ok(Some(first.to_string()));
    }
    Ok(db
        .list_household_fx_rates(instance_id, fx::PAIR_AUDUSD, first, last)
        .await?
        .into_iter()
        .next()
        .map(|r| r.date))
}

/// `householdTransactionIssueCounts`: how many of the transactions dated
/// `from..=to` (every account's or one's) have each issue, every issue
/// listed, in a fixed order.
pub async fn issue_counts<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    account_id: Option<&str>,
    from: &str,
    to: &str,
) -> Result<Vec<HouseholdTxnIssueCount>> {
    use household::issues::{self as iss, Issue};
    let instance = household_instance(app, instance_id).await?;
    let txns = live_txns_in_range(app, &instance, account_id, from, to).await?;
    let receipts = receipt_txn_ids(app, &instance.id).await?;
    let rates_from = usd_rates_from(app, &instance.id, &txns).await?;
    let mut counts = std::collections::HashMap::<Issue, i32>::new();
    for t in &txns {
        let ctx = iss::Context {
            has_receipt: receipts.contains(&t.id),
            usd_rates_from: rates_from.as_deref(),
        };
        for i in iss::issues(t, ctx) {
            *counts.entry(i).or_default() += 1;
        }
    }
    Ok(Issue::ALL
        .into_iter()
        .map(|i| HouseholdTxnIssueCount {
            issue: i.into(),
            count: counts.get(&i).copied().unwrap_or(0),
        })
        .collect())
}

/// `householdTransactions`: dated `from..=to` (at most two years), oldest
/// first, every account's or one's, narrowed by `filter`.
pub async fn list_transactions<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    account_id: Option<&str>,
    from: &str,
    to: &str,
    narrow_by: Option<&HouseholdTransactionFilter>,
) -> Result<Vec<HouseholdTransaction>> {
    let instance = household_instance(app, instance_id).await?;
    let filter = match narrow_by {
        None => household::filter::TxnFilter::default(),
        Some(f) => household::filter::TxnFilter::new(
            f.description_contains.as_deref(),
            f.min_amount_cents,
            f.max_amount_cents,
            f.merchant_id.as_ref().map(|m| m.as_str()),
            f.has_receipt,
        )
        .map(|mut base| {
            base.kind = f.kind.map(Into::into);
            base.category = f.category.clone().filter(|c| !c.is_empty());
            base.event_id = f.event_id.as_ref().map(|i| i.to_string());
            base.beneficiary_person_id = f.beneficiary_person_id.as_ref().map(|i| i.to_string());
            base.batch_id = f.batch_id.as_ref().map(|i| i.to_string());
            base.money_in = f.money_in;
            base.unconfirmed = f.unconfirmed;
            base.flagged = f.flagged;
            base.provisional = f.provisional;
            base.issue = f.issue.map(Into::into);
            base
        })
        .map_err(|e| anyhow!(e))?,
    };
    let mut filter = filter;
    let search =
        Search::parse(narrow_by.and_then(|f| f.search.as_deref())).map_err(|e| anyhow!(e))?;
    let mut txns = live_txns_in_range(app, &instance, account_id, from, to).await?;
    if let Some(search) = &search {
        let index = search_index(app, &instance.id).await?;
        txns.retain(|t| index.hit(search, t).is_some());
    }
    // The receipts and rates are read once, and only when the filter asks
    // about them.
    let with_receipt = if filter.needs_receipts() {
        receipt_txn_ids(app, &instance.id).await?
    } else {
        Default::default()
    };
    if filter.issue == Some(household::issues::Issue::Unconverted) {
        filter.usd_rates_from = usd_rates_from(app, &instance.id, &txns).await?;
    }
    Ok(txns
        .into_iter()
        .filter(|t| filter.matches(t, with_receipt.contains(&t.id)))
        .map(HouseholdTransaction::from)
        .collect())
}

/// What a search looks in. The instance's receipts and their lines are read
/// whole rather than by date: a line is dated by its receipt, which can be
/// well away from the day the bank posted the payment.
async fn search_index<A: App + HasDb>(app: &A, instance_id: &str) -> Result<search::Index> {
    let db = app.db();
    let merchants = db.list_household_merchants_by_instance(instance_id).await?;
    let receipts = db.list_household_receipts_by_instance(instance_id).await?;
    let items = db
        .search_household_receipt_items(instance_id, "0000-01-01", "9999-12-31", &[])
        .await?;
    Ok(search::Index::new(
        merchants.into_iter().map(|m| (m.id, m.name)),
        &receipts,
        items,
    ))
}

/// `householdTransactionSearchLines`: the receipt lines that make the
/// transactions dated `from..=to` match `search`, in the transactions'
/// order. None for a transaction whose own text already has every word.
pub async fn search_lines<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    account_id: Option<&str>,
    from: &str,
    to: &str,
    search: Option<&str>,
) -> Result<Vec<HouseholdSearchLine>> {
    let instance = household_instance(app, instance_id).await?;
    let Some(search) = Search::parse(search).map_err(|e| anyhow!(e))? else {
        return Ok(vec![]);
    };
    let txns = live_txns_in_range(app, &instance, account_id, from, to).await?;
    let index = search_index(app, &instance.id).await?;
    let mut lines = vec![];
    for t in &txns {
        if let Some(Hit::Lines(found)) = index.hit(&search, t) {
            lines.extend(found.into_iter().map(|i| HouseholdSearchLine {
                txn_id: ID(t.id.clone()),
                receipt_id: ID(i.receipt_id.clone()),
                line: i.line as i32,
                name: i.name.clone(),
                amount_cents: i.amount_cents,
            }));
        }
    }
    Ok(lines)
}

/// An instance's transactions dated `from..=to` (at most two years), oldest
/// first, without the superseded ones — every account's or one's.
pub(super) async fn live_txns_in_range<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    account_id: Option<&str>,
    from: &str,
    to: &str,
) -> Result<Vec<db::HouseholdTxn>> {
    let from = finance::validate_item_date(from).map_err(|e| anyhow!(e))?;
    let to = finance::validate_item_date(to).map_err(|e| anyhow!(e))?;
    let days = finance::report::days_between(&from, &to);
    if days < 0 {
        return Err(anyhow!("from must be on or before to"));
    }
    if days > MAX_TXN_RANGE_DAYS {
        return Err(anyhow!("A range can cover at most two years"));
    }
    let txns = match account_id {
        Some(a) => {
            let account = instance_account(app, &instance.id, a).await?;
            let mut txns = app
                .db()
                .list_household_txns_by_account(&account.id, Some(&from), Some(&to))
                .await?;
            // A provisional transaction is in no account's index.
            let provisional = open_provisionals(app, &instance.id, Some(&account.id)).await?;
            if !provisional.is_empty() {
                txns.extend(provisional.into_iter().filter(|t| {
                    t.posted_date.as_str() >= from.as_str() && t.posted_date.as_str() <= to.as_str()
                }));
                txns.sort_by(|a, b| a.posted_key.cmp(&b.posted_key));
            }
            txns
        }
        None => {
            app.db()
                .list_household_txns_by_instance(&instance.id, Some(&from), Some(&to))
                .await?
        }
    };
    Ok(txns
        .into_iter()
        .filter(|t| t.superseded_at.is_none())
        .collect())
}

/// The instance's open provisional transactions, every account's or one's.
/// The index is eventually consistent, so each is checked again.
pub(super) async fn open_provisionals<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    account_id: Option<&str>,
) -> Result<Vec<db::HouseholdTxn>> {
    Ok(app
        .db()
        .list_household_provisional_txns(instance_id)
        .await?
        .into_iter()
        .filter(|t| {
            t.is_provisional() && account_id.is_none_or(|a| t.account_id.as_deref() == Some(a))
        })
        .collect())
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

impl From<HouseholdSpendingBasis> for household::summary::Basis {
    fn from(b: HouseholdSpendingBasis) -> Self {
        match b {
            HouseholdSpendingBasis::Spread => Self::Spread,
            HouseholdSpendingBasis::Paid => Self::Paid,
        }
    }
}

/// What a spending report reads: the transactions dated `from..=to` and,
/// on the spread basis, those dated outside it whose spread reaches into
/// it (`instance_id-spread_end-index`) — oldest first, none superseded.
async fn report_txns<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    account_id: Option<&str>,
    from: &str,
    to: &str,
    basis: HouseholdSpendingBasis,
) -> Result<Vec<db::HouseholdTxn>> {
    let mut txns = live_txns_in_range(app, instance, account_id, from, to).await?;
    if basis == HouseholdSpendingBasis::Paid {
        return Ok(txns);
    }
    let have: std::collections::HashSet<String> = txns.iter().map(|t| t.id.clone()).collect();
    let reaching_in = app
        .db()
        .list_household_txns_spread_until(&instance.id, from)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none() && !have.contains(&t.id))
        .filter(|t| account_id.is_none_or(|a| t.account_id.as_deref() == Some(a)))
        // The index says where each ends; this is where it starts.
        .filter(|t| {
            household::spread::bounds(&t.enrichment).is_some_and(|(start, _)| start.as_str() <= to)
        });
    txns.extend(reaching_in);
    txns.sort_by(|a, b| a.posted_key.cmp(&b.posted_key));
    Ok(txns)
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

/// `householdConflicts`: newest first, open ones only unless asked.
pub async fn list_conflicts<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    include_resolved: bool,
) -> Result<Vec<db::HouseholdConflict>> {
    let instance = household_instance(app, instance_id).await?;
    Ok(app
        .db()
        .list_household_conflicts_by_instance(&instance.id)
        .await?
        .into_iter()
        .filter(|c| include_resolved || c.resolution.is_none())
        .collect())
}

/// `resolveHouseholdConflict`.
pub async fn resolve_conflict<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
    resolution: db::ConflictResolution,
) -> Result<db::HouseholdConflict> {
    let memberships = caller_memberships(ctx)?;
    let conflict = app
        .db()
        .get_household_conflicts(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|c| is_member(memberships, &c.instance_id))
        .ok_or_else(|| ApiError::not_found("HouseholdConflict", id))?;
    household_instance(app, &conflict.instance_id).await?;
    if conflict.resolution.is_some() {
        return Err(ApiError::conflict("This conflict is already resolved").into());
    }
    if !household::import::resolution_allowed(conflict.kind, resolution) {
        return Err(anyhow!(
            "{} can't resolve a {} conflict",
            resolution.as_str(),
            conflict.kind.as_str()
        ));
    }
    let account = app
        .db()
        .get_household_accounts(&[conflict.account_id.as_str()])
        .await?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", &conflict.account_id))?;
    let mut insert =
        household::import::held_to_txns(&conflict, resolution, &account.fields.currency);
    if !insert.is_empty() {
        let rules = sorted_rules(app, &conflict.instance_id).await?;
        household::rules::enrich_new(&rules, &mut insert);
    }
    let supersede: Vec<String> = if resolution == db::ConflictResolution::Supersede {
        conflict.existing_txn_ids.clone()
    } else {
        Vec::new()
    };
    let user_id = match ctx.data_opt::<AuthInfo>() {
        Some(AuthInfo::User { id, .. }) => Some(id.as_str()),
        _ => None,
    };
    let done = app
        .db()
        .resolve_household_conflict(&conflict.id, resolution, user_id, &insert, &supersede)
        .await?;
    if !done {
        return Err(ApiError::conflict(
            "The conflict changed while resolving it (already resolved, or its transactions \
             were changed by another resolution) — read it again",
        )
        .into());
    }
    Ok(db::HouseholdConflict {
        resolution: Some(resolution),
        resolved_at: Some(crate::clock::now_sec()),
        resolved_by_user_id: user_id.map(str::to_string),
        ..conflict
    })
}

/// One account's merged import ranges, gaps and open conflicts.
struct AccountCoverage {
    account: db::HouseholdAccount,
    ranges: Vec<(String, String)>,
    gaps: Vec<(String, String)>,
    open_conflicts: i32,
}

/// Every account of the (already checked) instance, by name, with what its
/// completed imports cover.
async fn account_coverage<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<Vec<AccountCoverage>> {
    let mut accounts = app
        .db()
        .list_household_accounts_by_instance(instance_id)
        .await?;
    accounts.sort_by(|a, b| {
        a.fields
            .name
            .to_lowercase()
            .cmp(&b.fields.name.to_lowercase())
    });
    let batches = app
        .db()
        .list_household_import_batches_by_instance(instance_id)
        .await?;
    let conflicts = app
        .db()
        .list_household_conflicts_by_instance(instance_id)
        .await?;
    Ok(accounts
        .into_iter()
        .map(|a| {
            let spans: Vec<(String, String)> = batches
                .iter()
                .filter(|b| b.account_id == a.id && b.status == db::ImportBatchStatus::Complete)
                .map(|b| (b.range_start.clone(), b.range_end.clone()))
                .collect();
            let ranges = household::coverage::merge_ranges(&spans);
            let gaps = household::coverage::gaps(&ranges);
            let open_conflicts = conflicts
                .iter()
                .filter(|c| c.account_id == a.id && c.resolution.is_none())
                .count() as i32;
            AccountCoverage {
                account: a,
                ranges,
                gaps,
                open_conflicts,
            }
        })
        .collect())
}

fn date_range((start, end): (String, String)) -> HouseholdDateRange {
    HouseholdDateRange { start, end }
}

/// `householdCoverage`: every account (closed ones included), by name.
pub async fn coverage<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<Vec<HouseholdAccountCoverage>> {
    let instance = household_instance(app, instance_id).await?;
    Ok(account_coverage(app, &instance.id)
        .await?
        .into_iter()
        .map(|c| HouseholdAccountCoverage {
            account_id: ID(c.account.id.clone()),
            account_name: c.account.fields.name.clone(),
            last_date: c.ranges.last().map(|r| r.1.clone()),
            ranges: c.ranges.into_iter().map(date_range).collect(),
            gaps: c.gaps.into_iter().map(date_range).collect(),
            open_conflicts: c.open_conflicts,
        })
        .collect())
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

/// `householdImportChecklist`: what to export from each bank next.
pub async fn import_checklist<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    due_after_days: Option<i32>,
) -> Result<HouseholdImportChecklist> {
    let due_after = due_after_days
        .map(i64::from)
        .unwrap_or(household::checklist::DEFAULT_DUE_AFTER_DAYS);
    if !(0..=365).contains(&due_after) {
        return Err(anyhow!("dueAfterDays must be between 0 and 365"));
    }
    let instance = household_instance(app, instance_id).await?;
    let coverage = account_coverage(app, &instance.id).await?;
    let mut last_check: std::collections::HashMap<String, String> = Default::default();
    for c in app
        .db()
        .list_household_balance_checks_by_instance(&instance.id)
        .await?
    {
        let e = last_check.entry(c.account_id).or_default();
        if c.date > *e {
            *e = c.date;
        }
    }
    let today = crate::finance::today_utc();
    let items: Vec<HouseholdImportChecklistItem> = coverage
        .into_iter()
        .filter_map(|c| {
            let last_date = c.ranges.last().map(|r| r.1.clone());
            let last_balance = last_check.get(&c.account.id).cloned();
            let i = household::checklist::item(
                &c.account.fields,
                last_date.as_deref(),
                last_balance.as_deref(),
                &today,
                due_after,
            )?;
            Some(HouseholdImportChecklistItem {
                account_id: ID(c.account.id.clone()),
                account_name: c.account.fields.name.clone(),
                institution: c.account.fields.institution.clone(),
                currency: c.account.fields.currency.clone(),
                status: i.status.into(),
                last_date,
                days_behind: i.days_behind.map(|d| d as i32),
                export_from: i.export_from,
                export_to: i.export_to,
                file_format: i.format.map(|f| f.format.to_string()),
                running_balance: i.format.is_some_and(|f| f.running_balance),
                last_balance_check_date: last_balance,
                balance_check_due: i.balance_check_due,
                gaps: c.gaps.into_iter().map(date_range).collect(),
                open_conflicts: c.open_conflicts,
            })
        })
        .collect();
    Ok(HouseholdImportChecklist {
        as_of: today,
        due_after_days: due_after as i32,
        due_count: items
            .iter()
            .filter(|i| i.status != HouseholdImportStatus::UpToDate)
            .count() as i32,
        balance_checks_due: items.iter().filter(|i| i.balance_check_due).count() as i32,
        open_conflicts: items.iter().map(|i| i.open_conflicts).sum(),
        items,
    })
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

/// Evaluate one account's checks (any order) against its transactions and
/// import coverage; returned oldest first.
async fn evaluate_checks<A: App + HasDb>(
    app: &A,
    account_id: &str,
    mut checks: Vec<db::HouseholdBalanceCheck>,
    batches: &[db::HouseholdImportBatch],
) -> Result<Vec<HouseholdBalanceCheck>> {
    checks.sort_by(|a, b| a.date.cmp(&b.date));
    let txns: Vec<db::HouseholdTxn> = app
        .db()
        .list_household_txns_by_account(account_id, None, None)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none())
        .collect();
    let spans: Vec<(String, String)> = batches
        .iter()
        .filter(|b| b.account_id == account_id && b.status == db::ImportBatchStatus::Complete)
        .map(|b| (b.range_start.clone(), b.range_end.clone()))
        .collect();
    let covered = household::coverage::merge_ranges(&spans);
    let inputs: Vec<(String, i64)> = checks
        .iter()
        .map(|c| (c.date.clone(), c.balance_cents))
        .collect();
    let evaluations = household::balance::evaluate(&inputs, &txns, &covered);
    Ok(checks
        .into_iter()
        .zip(evaluations)
        .map(|(c, e)| HouseholdBalanceCheck {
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
        })
        .collect())
}

/// `householdBalanceChecks`: every account's (grouped by account, each
/// oldest first) or one's.
pub async fn list_balance_checks<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    account_id: Option<&str>,
) -> Result<Vec<HouseholdBalanceCheck>> {
    let instance = household_instance(app, instance_id).await?;
    if let Some(a) = account_id {
        instance_account(app, &instance.id, a).await?;
    }
    let mut by_account: std::collections::BTreeMap<String, Vec<db::HouseholdBalanceCheck>> =
        Default::default();
    for c in app
        .db()
        .list_household_balance_checks_by_instance(&instance.id)
        .await?
    {
        if account_id.is_none_or(|a| c.account_id == a) {
            by_account.entry(c.account_id.clone()).or_default().push(c);
        }
    }
    if by_account.is_empty() {
        return Ok(Vec::new());
    }
    let batches = app
        .db()
        .list_household_import_batches_by_instance(&instance.id)
        .await?;
    let mut out = Vec::new();
    for (account, checks) in by_account {
        out.extend(evaluate_checks(app, &account, checks, &batches).await?);
    }
    Ok(out)
}

/// `recordHouseholdBalance`: write (or replace) the account's balance for a
/// day and report how it compares.
pub async fn record_balance<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    account_id: &str,
    date: &str,
    balance_cents: i64,
    note: Option<&str>,
) -> Result<HouseholdBalanceCheck> {
    let account = load_account(ctx, app, account_id)
        .await?
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", account_id))?;
    household_instance(app, &account.instance_id).await?;
    // Tomorrow in UTC, so "today" is accepted in every timezone.
    let latest = finance::add_days(&finance::today_utc(), 1).map_err(|e| anyhow!(e))?;
    let (date, note) = household::balance::validate_check(date, balance_cents, note, &latest)
        .map_err(|e| anyhow!(e))?;
    let user_id = match ctx.data_opt::<AuthInfo>() {
        Some(AuthInfo::User { id, .. }) => Some(id.clone()),
        _ => None,
    };
    let check = db::HouseholdBalanceCheck {
        id: db::HouseholdBalanceCheck::make_id(&account.id, &date),
        instance_id: account.instance_id.clone(),
        account_id: account.id.clone(),
        date,
        balance_cents,
        note,
        recorded_by_user_id: user_id,
        created_at: crate::clock::now_sec(),
    };
    app.db().put_household_balance_check(&check).await?;
    // Evaluate against the account's other checks: one without a running
    // balance is compared with the check before it.
    let mut checks: Vec<db::HouseholdBalanceCheck> = app
        .db()
        .list_household_balance_checks_by_instance(&account.instance_id)
        .await?
        .into_iter()
        .filter(|c| c.account_id == account.id && c.id != check.id)
        .collect();
    let id = check.id.clone();
    checks.push(check);
    let batches = app
        .db()
        .list_household_import_batches_by_instance(&account.instance_id)
        .await?;
    evaluate_checks(app, &account.id, checks, &batches)
        .await?
        .into_iter()
        .find(|c| c.id.as_str() == id)
        .ok_or_else(|| anyhow!("balance check {id} vanished while evaluating it"))
}

/// `removeHouseholdBalanceCheck`: delete one (a mistyped balance or day).
/// Returns its id.
pub async fn remove_balance_check<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
) -> Result<String> {
    let memberships = caller_memberships(ctx)?;
    let check = app
        .db()
        .get_household_balance_checks(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|c| is_member(memberships, &c.instance_id))
        .ok_or_else(|| ApiError::not_found("HouseholdBalanceCheck", id))?;
    household_instance(app, &check.instance_id).await?;
    app.db().delete_household_balance_check(&check.id).await?;
    Ok(check.id)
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

fn spread_spec(v: &HouseholdSpreadInput) -> std::result::Result<db::SpreadSpec, String> {
    match (&v.from, &v.to, v.months) {
        (Some(from), Some(to), None) if v.backward.is_none() => {
            Ok(db::SpreadSpec::Dates(db::TxnSpread {
                from: from.clone(),
                to: to.clone(),
            }))
        }
        (None, None, Some(months)) => Ok(db::SpreadSpec::Months {
            months: u32::try_from(months)
                .map_err(|_| "a spread's months can't be negative".to_string())?,
            backward: v.backward.unwrap_or(false),
        }),
        _ => Err(
            "a spread is either from and to, or months (with backward if it runs back from              the payment)"
                .into(),
        ),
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

/// `householdMerchants`: by name.
pub async fn list_merchants<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<Vec<HouseholdMerchant>> {
    let instance = household_instance(app, instance_id).await?;
    let mut merchants = app
        .db()
        .list_household_merchants_by_instance(&instance.id)
        .await?;
    merchants.sort_by_key(|m| m.name.to_lowercase());
    Ok(merchants.into_iter().map(Into::into).collect())
}

/// `createHouseholdMerchant`: names are unique in a household, ignoring case.
pub async fn create_merchant<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    name: &str,
) -> Result<HouseholdMerchant> {
    let instance = household_instance(app, instance_id).await?;
    let existing = app
        .db()
        .list_household_merchants_by_instance(&instance.id)
        .await?;
    let name = household::validate_merchant_name(name, None, &existing).map_err(|e| anyhow!(e))?;
    Ok(app
        .db()
        .create_household_merchant(&instance.id, &name)
        .await?
        .into())
}

/// `updateHouseholdMerchant`: rename.
pub async fn update_merchant<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
    name: &str,
) -> Result<HouseholdMerchant> {
    let memberships = caller_memberships(ctx)?;
    let current = app
        .db()
        .get_household_merchants(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|m| is_member(memberships, &m.instance_id))
        .ok_or_else(|| ApiError::not_found("HouseholdMerchant", id))?;
    household_instance(app, &current.instance_id).await?;
    let existing = app
        .db()
        .list_household_merchants_by_instance(&current.instance_id)
        .await?;
    let name = household::validate_merchant_name(name, Some(&current.id), &existing)
        .map_err(|e| anyhow!(e))?;
    app.db()
        .update_household_merchant(&current.id, &name)
        .await?;
    Ok(db::HouseholdMerchant {
        name,
        updated_at: crate::clock::now_sec(),
        ..current
    }
    .into())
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

/// `householdEvents`: by name, archived ones only when asked for.
pub async fn list_events<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    include_archived: bool,
) -> Result<Vec<HouseholdEvent>> {
    let instance = household_instance(app, instance_id).await?;
    let mut events: Vec<db::HouseholdEvent> = instance
        .household_events
        .into_iter()
        .filter(|e| include_archived || !e.archived)
        .collect();
    events.sort_by_key(|e| e.name.to_lowercase());
    Ok(events.into_iter().map(Into::into).collect())
}

/// Write `events` over the list `instance` was read with — `CONFLICT` if it
/// changed in between.
async fn save_events<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    events: &[db::HouseholdEvent],
) -> Result<()> {
    if !app
        .db()
        .set_household_events(&instance.id, &instance.household_events, events)
        .await?
    {
        return Err(ApiError::conflict(
            "The household's events changed while you were editing them — try again",
        )
        .into());
    }
    Ok(())
}

/// `createHouseholdEvent`: names are unique in a household, ignoring case.
pub async fn create_event<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    name: &str,
    description: Option<&str>,
) -> Result<HouseholdEvent> {
    use household::event;
    let instance = household_instance(app, instance_id).await?;
    event::check_room(&instance.household_events).map_err(|e| anyhow!(e))?;
    let name =
        event::validate_name(name, None, &instance.household_events).map_err(|e| anyhow!(e))?;
    let description = event::validate_description(description).map_err(|e| anyhow!(e))?;
    let now = crate::clock::now_sec();
    let created = db::HouseholdEvent {
        id: crate::dynamodb::new_id(),
        name,
        description,
        archived: false,
        created_at: now,
        updated_at: now,
    };
    let mut events = instance.household_events.clone();
    events.push(created.clone());
    save_events(app, &instance, &events).await?;
    Ok(created.into())
}

/// `updateHouseholdEvent`: only what is given changes — the name, the
/// description (a blank one removes it) and `archived`. Transactions carry
/// the event's id, so a rename shows on all of them. `NOT_FOUND` for an id
/// the household doesn't have.
pub async fn update_event<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    id: &str,
    name: Option<&str>,
    description: Option<&str>,
    archived: Option<bool>,
) -> Result<HouseholdEvent> {
    let instance = household_instance(app, instance_id).await?;
    let new_name = name
        .map(|n| household::event::validate_name(n, Some(id), &instance.household_events))
        .transpose()
        .map_err(|e| anyhow!(e))?;
    let mut events = instance.household_events.clone();
    let event = events
        .iter_mut()
        .find(|e| e.id == id)
        .ok_or_else(|| ApiError::not_found("HouseholdEvent", id))?;
    let new_name = new_name.unwrap_or_else(|| event.name.clone());
    let description = match description {
        Some(d) => household::event::validate_description(Some(d)).map_err(|e| anyhow!(e))?,
        None => event.description.clone(),
    };
    let archived = archived.unwrap_or(event.archived);
    if event.name == new_name && event.description == description && event.archived == archived {
        return Ok(event.clone().into());
    }
    event.name = new_name;
    event.description = description;
    event.archived = archived;
    event.updated_at = crate::clock::now_sec();
    let updated = event.clone();
    save_events(app, &instance, &events).await?;
    Ok(updated.into())
}

pub(super) fn raw_patch(
    v: &HouseholdEnrichmentInput,
) -> std::result::Result<household::enrich::RawPatch<'_>, String> {
    Ok(household::enrich::RawPatch {
        spread: v.spread.as_ref().map(spread_spec).transpose()?,
        kind: v.kind.map(Into::into),
        category: v.category.as_deref(),
        merchant_id: v.merchant_id.as_ref().map(|i| i.as_str()),
        tags: v.tags.as_deref(),
        beneficiary_person_id: v.beneficiary_person_id.as_ref().map(|i| i.as_str()),
        essential: v.essential,
        business: v.business,
        event_id: v.event_id.as_ref().map(|i| i.as_str()),
    })
}

/// Every merchant, person and event the patches refer to must be this
/// household's.
pub(super) async fn check_patch_refs<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    patches: &[&household::enrich::Patch],
) -> Result<()> {
    let wanted = |pick: fn(&household::enrich::Patch) -> Option<&String>| -> Vec<String> {
        let mut v: Vec<String> = patches.iter().filter_map(|p| pick(p).cloned()).collect();
        v.sort();
        v.dedup();
        v
    };
    for id in wanted(|p| p.event_id.as_ref()) {
        household::event::check_assignable(&id, &instance.household_events)
            .map_err(|e| anyhow!(e))?;
    }
    let merchant_ids = wanted(|p| p.merchant_id.as_ref());
    if !merchant_ids.is_empty() {
        let found = app.db().get_household_merchants(&merchant_ids).await?;
        for (id, m) in merchant_ids.iter().zip(found) {
            if m.is_none_or(|m| m.instance_id != instance.id) {
                return Err(anyhow!(
                    "merchantId {id:?} is not a merchant of this household"
                ));
            }
        }
    }
    let person_ids = wanted(|p| p.beneficiary_person_id.as_ref());
    if !person_ids.is_empty() {
        let found = app.db().get_household_people(&person_ids).await?;
        for (id, p) in person_ids.iter().zip(found) {
            if p.is_none_or(|p| p.instance_id != instance.id) {
                return Err(anyhow!(
                    "beneficiaryPersonId {id:?} is not a person of this household"
                ));
            }
        }
    }
    Ok(())
}

/// Validate a batch before anything is written: its size, every patch's own
/// values, every transaction (in this instance, not superseded, named once)
/// and every merchant, person and event it refers to. Returns the patches and the
/// transactions, in the batch's order.
async fn check_enrichment_batch<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    items: &[(&str, &HouseholdEnrichmentInput)],
) -> Result<Vec<(household::enrich::Patch, db::HouseholdTxn)>> {
    use household::enrich;
    if items.is_empty() {
        return Err(anyhow!("nothing to do: the list is empty"));
    }
    if items.len() > enrich::MAX_BATCH {
        return Err(anyhow!(
            "at most {} transactions in one call",
            enrich::MAX_BATCH
        ));
    }
    let ids: Vec<&str> = items.iter().map(|(id, _)| *id).collect();
    let mut seen = std::collections::HashSet::new();
    if let Some(dup) = ids.iter().find(|id| !seen.insert(**id)) {
        return Err(anyhow!("transaction {dup} is listed twice"));
    }
    let patches = items
        .iter()
        .map(|(id, v)| {
            raw_patch(v)
                .and_then(|raw| enrich::validate_patch(&raw))
                .map_err(|e| anyhow!("{id}: {e}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let txns = app.db().get_household_txns(&ids).await?;
    let mut out = Vec::with_capacity(items.len());
    for ((id, mut patch), txn) in ids.iter().zip(patches).zip(txns) {
        let txn = txn
            .filter(|t| t.instance_id == instance.id)
            .ok_or_else(|| ApiError::not_found("HouseholdTransaction", id))?;
        // Months become the days they cover from this transaction's date.
        patch
            .resolve_spread(&txn.posted_date)
            .map_err(|e| anyhow!("{id}: {e}"))?;
        if txn.superseded_at.is_some() {
            return Err(anyhow!(
                "transaction {id} was superseded and can't be enriched"
            ));
        }
        out.push((patch, txn));
    }
    let patches: Vec<&enrich::Patch> = out.iter().map(|(p, _)| p).collect();
    check_patch_refs(app, instance, &patches).await?;
    Ok(out)
}

/// What one enrichment write is, for its history row.
struct EnrichmentWrite<'a> {
    action: db::EnrichmentAction,
    source: db::EnrichmentSource,
    confidence: Option<u8>,
    user_id: Option<&'a str>,
}

/// The fields a computed change touched, and those it left alone.
type FieldChange = (
    db::TxnEnrichment,
    Vec<household::enrich::Field>,
    Vec<household::enrich::Field>,
);

/// Write one transaction's enrichment with its history row, recomputing
/// from a fresh read if another write got in first. Nothing is written
/// (and no history added) when `compute` changes nothing.
async fn write_enrichment<A: App + HasDb>(
    app: &A,
    mut txn: db::HouseholdTxn,
    write: &EnrichmentWrite<'_>,
    compute: impl Fn(&db::TxnEnrichment) -> Result<FieldChange>,
) -> Result<HouseholdEnrichmentResult> {
    for _ in 0..3 {
        let (after, applied, skipped) = compute(&txn.enrichment)?;
        if !applied.is_empty() {
            let event = db::HouseholdEnrichmentEvent {
                id: crate::dynamodb::new_id(),
                instance_id: txn.instance_id.clone(),
                txn_id: txn.id.clone(),
                created_at: crate::clock::now_sec(),
                actor_user_id: write.user_id.map(str::to_string),
                action: write.action,
                source: write.source,
                confidence: write.confidence,
                fields: applied.iter().map(|f| f.as_str().to_string()).collect(),
                after: after.clone(),
            };
            let done = app
                .db()
                .update_household_txn_enrichment(&txn.id, txn.enrichment_version, &after, &event)
                .await?;
            if !done {
                txn = app
                    .db()
                    .get_household_txns(&[txn.id.as_str()])
                    .await?
                    .into_iter()
                    .next()
                    .flatten()
                    .ok_or_else(|| ApiError::not_found("HouseholdTransaction", &txn.id))?;
                continue;
            }
            txn.enrichment = after;
            txn.enrichment_version += 1;
        }
        return Ok(HouseholdEnrichmentResult {
            transaction: txn.into(),
            applied: applied.into_iter().map(Into::into).collect(),
            skipped: skipped.into_iter().map(Into::into).collect(),
        });
    }
    Err(ApiError::conflict(
        "The transaction's enrichment kept changing while writing it — try again",
    )
    .into())
}

pub(super) fn caller_user_id<'a>(ctx: &'a Context<'_>) -> Option<&'a str> {
    match ctx.data_opt::<AuthInfo>() {
        Some(AuthInfo::User { id, .. }) => Some(id.as_str()),
        _ => None,
    }
}

/// `proposeHouseholdEnrichment`: suggestions from an AI client. A field a
/// person set or confirmed is skipped, never overwritten.
pub async fn propose_enrichment<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    proposals: &[HouseholdEnrichmentProposal],
) -> Result<Vec<HouseholdEnrichmentResult>> {
    use household::enrich;
    let instance = household_instance(app, instance_id).await?;
    if let Some(p) = proposals
        .iter()
        .find(|p| !(0..=100).contains(&p.confidence))
    {
        return Err(anyhow!(
            "{}: confidence must be 0 to 100",
            p.txn_id.as_str()
        ));
    }
    let items: Vec<(&str, &HouseholdEnrichmentInput)> = proposals
        .iter()
        .map(|p| (p.txn_id.as_str(), &p.values))
        .collect();
    let checked = check_enrichment_batch(app, &instance, &items).await?;
    if let Some((_, t)) = checked.iter().find(|(p, _)| p.fields().is_empty()) {
        return Err(anyhow!("{}: no fields to propose", t.id));
    }
    let mut out = Vec::with_capacity(checked.len());
    for ((patch, txn), proposal) in checked.into_iter().zip(proposals) {
        let confidence = proposal.confidence as u8;
        let write = EnrichmentWrite {
            action: db::EnrichmentAction::Propose,
            source: db::EnrichmentSource::Llm,
            confidence: Some(confidence),
            user_id: caller_user_id(ctx),
        };
        out.push(
            write_enrichment(app, txn, &write, |current| {
                let p = enrich::apply_proposal(current, &patch, confidence);
                Ok((p.enrichment, p.applied, p.skipped))
            })
            .await?,
        );
    }
    Ok(out)
}

/// `confirmHouseholdEnrichment`: a person's decision.
pub async fn confirm_enrichment<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    confirmations: &[HouseholdEnrichmentConfirmation],
) -> Result<Vec<HouseholdEnrichmentResult>> {
    use household::enrich;
    let instance = household_instance(app, instance_id).await?;
    let items: Vec<(&str, &HouseholdEnrichmentInput)> = confirmations
        .iter()
        .map(|c| (c.txn_id.as_str(), &c.values))
        .collect();
    let checked = check_enrichment_batch(app, &instance, &items).await?;
    // Refuse a set-and-clear of the same field before writing anything.
    let clears: Vec<Vec<enrich::Field>> = confirmations
        .iter()
        .map(|c| c.clear.iter().map(|f| (*f).into()).collect())
        .collect();
    for ((patch, txn), clear) in checked.iter().zip(&clears) {
        enrich::apply_confirmation(&txn.enrichment, patch, clear)
            .map_err(|e| anyhow!("{}: {e}", txn.id))?;
    }
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Confirm,
        source: db::EnrichmentSource::Human,
        confidence: None,
        user_id: caller_user_id(ctx),
    };
    let mut out = Vec::with_capacity(checked.len());
    for ((patch, txn), clear) in checked.into_iter().zip(&clears) {
        out.push(
            write_enrichment(app, txn, &write, |current| {
                let (after, changed) =
                    enrich::apply_confirmation(current, &patch, clear).map_err(|e| anyhow!(e))?;
                Ok((after, changed, Vec::new()))
            })
            .await?,
        );
    }
    Ok(out)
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

/// The most `householdNeedsReview` returns in one call.
const MAX_REVIEW_LIMIT: i32 = 200;

/// `householdNeedsReview`: transactions with no kind, or with an unconfirmed
/// field proposed below `below_confidence`, oldest first.
pub async fn needs_review<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    account_id: Option<&str>,
    below_confidence: i32,
    limit: i32,
) -> Result<HouseholdReviewQueue> {
    use household::enrich::{self, ReviewReason};
    let instance = household_instance(app, instance_id).await?;
    if !(0..=100).contains(&below_confidence) {
        return Err(anyhow!("belowConfidence must be 0 to 100"));
    }
    if !(1..=MAX_REVIEW_LIMIT).contains(&limit) {
        return Err(anyhow!("limit must be 1 to {MAX_REVIEW_LIMIT}"));
    }
    let mut txns = match account_id {
        Some(a) => {
            let account = instance_account(app, &instance.id, a).await?;
            app.db()
                .list_household_txns_by_account(&account.id, None, None)
                .await?
        }
        None => {
            app.db()
                .list_household_txns_by_instance(&instance.id, None, None)
                .await?
        }
    };
    let waiting = super::household_provisional::waiting(app, &instance, account_id).await?;
    if account_id.is_some() {
        // A provisional transaction is in no account's index.
        txns.extend(waiting.iter().map(|(t, _)| t.clone()));
        txns.sort_by(|a, b| a.posted_key.cmp(&b.posted_key));
    }
    let provisional = waiting.len() as i32;
    let stale_provisional = waiting.iter().filter(|(_, stale)| *stale).count() as i32;
    let mut total = 0;
    let mut follow_ups = 0;
    let mut items = Vec::new();
    for t in txns.into_iter().filter(|t| t.superseded_at.is_none()) {
        if t.enrichment.follow_up.is_some() {
            follow_ups += 1;
        }
        let Some(reason) = enrich::needs_review(&t.enrichment, below_confidence as u8) else {
            continue;
        };
        total += 1;
        if items.len() < limit as usize {
            items.push(HouseholdReviewItem {
                transaction: t.into(),
                reason: match reason {
                    ReviewReason::NoKind => HouseholdReviewReason::NoKind,
                    ReviewReason::LowConfidence => HouseholdReviewReason::LowConfidence,
                },
            });
        }
    }
    let open_conflicts = app
        .db()
        .list_household_conflicts_by_instance(&instance.id)
        .await?
        .iter()
        .filter(|c| c.resolution.is_none() && account_id.is_none_or(|a| c.account_id == a))
        .count() as i32;
    Ok(HouseholdReviewQueue {
        total,
        items,
        open_conflicts,
        follow_ups,
        provisional,
        stale_provisional,
    })
}

/// `householdUnconfirmedTransactions`: every transaction with a value
/// nobody has confirmed yet, oldest first — what the web's review page
/// works through. Read whole, like the reports.
pub async fn unconfirmed_transactions<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<Vec<HouseholdTransaction>> {
    let instance = household_instance(app, instance_id).await?;
    Ok(app
        .db()
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none())
        .filter(|t| household::enrich::has_unconfirmed(&t.enrichment))
        .map(Into::into)
        .collect())
}

/// `householdFollowUps`: the transactions flagged for follow-up, oldest
/// first.
pub async fn follow_ups<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<Vec<HouseholdTransaction>> {
    let instance = household_instance(app, instance_id).await?;
    Ok(app
        .db()
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none() && t.enrichment.follow_up.is_some())
        .map(Into::into)
        .collect())
}

/// The most transactions `householdTransactionsById` reads in one call.
pub const MAX_TXNS_BY_ID: usize = 100;

/// `householdTransactionsById`: the instance's transactions with these ids,
/// in the order asked. An id that is missing, or another instance's, is left
/// out — the two are not told apart.
pub async fn transactions_by_id<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    ids: &[ID],
) -> Result<Vec<HouseholdTransaction>> {
    let instance = household_instance(app, instance_id).await?;
    if ids.len() > MAX_TXNS_BY_ID {
        return Err(anyhow!("at most {MAX_TXNS_BY_ID} transactions in one call"));
    }
    let keys: Vec<&str> = ids.iter().map(|i| i.as_str()).collect();
    Ok(app
        .db()
        .get_household_txns(&keys)
        .await?
        .into_iter()
        .flatten()
        .filter(|t| t.instance_id == instance.id)
        .map(Into::into)
        .collect())
}

/// `flagHouseholdFollowUp` (`note` given or not) and
/// `clearHouseholdFollowUp` (`flag` false): the whole list is checked
/// before anything is written, then each transaction is its own versioned
/// write with a history row. One already as asked is left alone.
pub async fn set_follow_up<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    txn_ids: &[ID],
    flag: bool,
    note: Option<&str>,
) -> Result<Vec<HouseholdTransaction>> {
    use household::enrich;
    let instance = household_instance(app, instance_id).await?;
    let note = enrich::validate_follow_up_note(note).map_err(|e| anyhow!(e))?;
    if txn_ids.is_empty() {
        return Err(anyhow!("nothing to do: the list is empty"));
    }
    if txn_ids.len() > enrich::MAX_BATCH {
        return Err(anyhow!(
            "at most {} transactions in one call",
            enrich::MAX_BATCH
        ));
    }
    let ids: Vec<&str> = txn_ids.iter().map(|id| id.as_str()).collect();
    let mut seen = std::collections::HashSet::new();
    if let Some(dup) = ids.iter().find(|id| !seen.insert(**id)) {
        return Err(anyhow!("transaction {dup} is listed twice"));
    }
    let mut txns = Vec::with_capacity(ids.len());
    for (id, txn) in ids.iter().zip(app.db().get_household_txns(&ids).await?) {
        let txn = txn
            .filter(|t| t.instance_id == instance.id)
            .ok_or_else(|| ApiError::not_found("HouseholdTransaction", id))?;
        if flag && txn.superseded_at.is_some() {
            return Err(anyhow!(
                "transaction {id} was superseded and can't be flagged"
            ));
        }
        txns.push(txn);
    }
    let user_id = caller_user_id(ctx);
    let mut out = Vec::with_capacity(txns.len());
    for txn in txns {
        out.push(write_follow_up(app, txn, flag, note.clone(), user_id).await?);
    }
    Ok(out)
}

/// One transaction's follow-up write, recomputed from a fresh read if
/// another write got in first.
async fn write_follow_up<A: App + HasDb>(
    app: &A,
    mut txn: db::HouseholdTxn,
    flag: bool,
    note: Option<String>,
    user_id: Option<&str>,
) -> Result<HouseholdTransaction> {
    use household::enrich;
    for _ in 0..3 {
        let now = crate::clock::now_sec();
        let after = if flag {
            enrich::flag_follow_up(&txn.enrichment, note.clone(), now, user_id)
        } else {
            enrich::clear_follow_up(&txn.enrichment)
        };
        let Some(after) = after else {
            return Ok(txn.into());
        };
        let event = db::HouseholdEnrichmentEvent {
            id: crate::dynamodb::new_id(),
            instance_id: txn.instance_id.clone(),
            txn_id: txn.id.clone(),
            created_at: now,
            actor_user_id: user_id.map(str::to_string),
            action: db::EnrichmentAction::FollowUp,
            source: db::EnrichmentSource::Human,
            confidence: None,
            fields: vec![enrich::FOLLOW_UP_HISTORY_FIELD.to_string()],
            after: after.clone(),
        };
        if app
            .db()
            .update_household_txn_enrichment(&txn.id, txn.enrichment_version, &after, &event)
            .await?
        {
            txn.enrichment = after;
            txn.enrichment_version += 1;
            return Ok(txn.into());
        }
        txn = app
            .db()
            .get_household_txns(&[txn.id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("HouseholdTransaction", &txn.id))?;
    }
    Err(ApiError::conflict("The transaction kept changing while writing it — try again").into())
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

/// `householdEnrichmentHistory`: a transaction's changes, newest first.
pub async fn enrichment_history<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    txn_id: &str,
) -> Result<Vec<HouseholdEnrichmentEvent>> {
    let memberships = caller_memberships(ctx)?;
    let txn = app
        .db()
        .get_household_txns(&[txn_id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|t| is_member(memberships, &t.instance_id))
        .ok_or_else(|| ApiError::not_found("HouseholdTransaction", txn_id))?;
    household_instance(app, &txn.instance_id).await?;
    Ok(app
        .db()
        .list_household_enrichment_events(&txn.id)
        .await?
        .into_iter()
        .map(|e| HouseholdEnrichmentEvent {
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
        })
        .collect())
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

/// The most `householdTransferSuggestions` returns in one call.
const MAX_SUGGESTION_LIMIT: i32 = 200;

/// A live (not superseded-checked) transaction of `instance`, `NOT_FOUND`
/// when it's missing or another instance's.
pub(super) async fn instance_txn<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    id: &str,
) -> Result<db::HouseholdTxn> {
    app.db()
        .get_household_txns(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|t| t.instance_id == instance.id)
        .ok_or_else(|| ApiError::not_found("HouseholdTransaction", id).into())
}

pub(super) fn checked_confidence(confidence: i32) -> Result<u8> {
    if !(0..=100).contains(&confidence) {
        return Err(anyhow!("confidence must be 0 to 100"));
    }
    Ok(confidence as u8)
}

/// Write every changed side of a link in one transaction, each with its
/// history row. `None` when one of them moved on since it was read (the
/// caller re-reads and tries again); otherwise the transactions as they
/// are now, and whether anything was written.
async fn commit_link<A: App + HasDb>(
    app: &A,
    write: &EnrichmentWrite<'_>,
    sides: Vec<(db::HouseholdTxn, Option<household::links::Change>)>,
) -> Result<Option<HouseholdLinkResult>> {
    let now = crate::clock::now_sec();
    let writes: Vec<db::TxnEnrichmentWrite> = sides
        .iter()
        .filter_map(|(txn, change)| {
            let change = change.as_ref().filter(|c| !c.applied.is_empty())?;
            Some(db::TxnEnrichmentWrite {
                txn_id: txn.id.clone(),
                expected_version: txn.enrichment_version,
                enrichment: change.enrichment.clone(),
                event: db::HouseholdEnrichmentEvent {
                    id: crate::dynamodb::new_id(),
                    instance_id: txn.instance_id.clone(),
                    txn_id: txn.id.clone(),
                    created_at: now,
                    actor_user_id: write.user_id.map(str::to_string),
                    action: write.action,
                    source: write.source,
                    confidence: write.confidence,
                    fields: change
                        .applied
                        .iter()
                        .map(|f| f.as_str().to_string())
                        .collect(),
                    after: change.enrichment.clone(),
                },
            })
        })
        .collect();
    let changed = !writes.is_empty();
    if changed && !app.db().update_household_txn_enrichments(&writes).await? {
        return Ok(None);
    }
    Ok(Some(HouseholdLinkResult {
        transactions: sides
            .into_iter()
            .map(|(mut txn, change)| {
                if let Some(c) = change.filter(|c| !c.applied.is_empty()) {
                    txn.enrichment = c.enrichment;
                    txn.enrichment_version += 1;
                }
                txn.into()
            })
            .collect(),
        changed,
    }))
}

fn link_kept_changing() -> anyhow::Error {
    ApiError::conflict("The transactions kept changing while linking them — try again").into()
}

/// `linkHouseholdTransfer`: the two sides of one transfer.
pub async fn link_transfer<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    txn_id: &str,
    other_txn_id: &str,
    confidence: i32,
) -> Result<HouseholdLinkResult> {
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Llm,
        confidence: Some(confidence),
        user_id: caller_user_id(ctx),
    };
    for _ in 0..3 {
        let a = instance_txn(app, &instance, txn_id).await?;
        let b = instance_txn(app, &instance, other_txn_id).await?;
        let sides =
            match household::links::link_transfer(&a, &b, confidence).map_err(|e| anyhow!(e))? {
                Some((ca, cb)) => vec![(a, Some(ca)), (b, Some(cb))],
                None => vec![(a, None), (b, None)],
            };
        if let Some(done) = commit_link(app, &write, sides).await? {
            return Ok(done);
        }
    }
    Err(link_kept_changing())
}

/// `linkHouseholdRefund`: a refund and the purchase it is for.
pub async fn link_refund<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    refund_txn_id: &str,
    purchase_txn_id: &str,
    confidence: i32,
) -> Result<HouseholdLinkResult> {
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Llm,
        confidence: Some(confidence),
        user_id: caller_user_id(ctx),
    };
    for _ in 0..3 {
        let refund = instance_txn(app, &instance, refund_txn_id).await?;
        let purchase = instance_txn(app, &instance, purchase_txn_id).await?;
        // What the purchase's other refunds in its own currency already add
        // up to (one in another currency can't be counted against it).
        let others: Vec<&str> = purchase
            .enrichment
            .refunded_by_txn_ids
            .iter()
            .map(String::as_str)
            .filter(|id| *id != refund.id)
            .collect();
        let already: i64 = if others.is_empty() {
            0
        } else {
            app.db()
                .get_household_txns(&others)
                .await?
                .into_iter()
                .flatten()
                .filter(|t| t.currency == purchase.currency)
                .map(|t| t.amount_cents)
                .sum()
        };
        let sides = match household::links::link_refund(&refund, &purchase, already, confidence)
            .map_err(|e| anyhow!(e))?
        {
            Some((cr, cp)) => vec![(refund, Some(cr)), (purchase, Some(cp))],
            None => vec![(refund, None), (purchase, None)],
        };
        if let Some(done) = commit_link(app, &write, sides).await? {
            return Ok(done);
        }
    }
    Err(link_kept_changing())
}

/// `unlinkHouseholdTransaction`: a person's decision that a link is wrong.
/// Both sides are cleared together; kinds and categories stay as they are.
pub async fn unlink<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    txn_id: &str,
    link: HouseholdLinkKind,
) -> Result<HouseholdLinkResult> {
    use household::links;
    let instance = household_instance(app, instance_id).await?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Confirm,
        source: db::EnrichmentSource::Human,
        confidence: None,
        user_id: caller_user_id(ctx),
    };
    for _ in 0..3 {
        let txn = instance_txn(app, &instance, txn_id).await?;
        let other_id = match link {
            HouseholdLinkKind::Transfer => txn.enrichment.transfer_txn_id.clone(),
            HouseholdLinkKind::Refund => {
                if txn.enrichment.refund_of_txn_id.is_none()
                    && !txn.enrichment.refunded_by_txn_ids.is_empty()
                {
                    return Err(anyhow!(
                        "{txn_id} is a purchase with refunds linked to it; name the refund to unlink"
                    ));
                }
                txn.enrichment.refund_of_txn_id.clone()
            }
        };
        let other = match &other_id {
            Some(id) => app
                .db()
                .get_household_txns(&[id.as_str()])
                .await?
                .into_iter()
                .next()
                .flatten()
                .filter(|t| t.instance_id == instance.id),
            None => None,
        };
        let unlinked = match link {
            HouseholdLinkKind::Transfer => links::unlink_transfer(&txn, other.as_ref()),
            HouseholdLinkKind::Refund => links::unlink_refund(&txn, other.as_ref()),
        };
        let sides = match unlinked {
            Some((change, other_change)) => {
                let mut sides = vec![(txn, Some(change))];
                if let Some(other) = other {
                    sides.push((other, other_change));
                }
                sides
            }
            None => vec![(txn, None)],
        };
        if let Some(done) = commit_link(app, &write, sides).await? {
            return Ok(done);
        }
    }
    Err(link_kept_changing())
}

/// `splitHouseholdTransaction`: divide one transaction into parts.
pub async fn split_transaction<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    txn_id: &str,
    parts: &[HouseholdSplitInput],
    confidence: i32,
) -> Result<HouseholdEnrichmentResult> {
    use household::{enrich, links};
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    let txn = instance_txn(app, &instance, txn_id).await?;
    if txn.superseded_at.is_some() {
        return Err(anyhow!(
            "transaction {txn_id} was superseded and can't be enriched"
        ));
    }
    let raw: Vec<links::RawSplit<'_>> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            Ok(links::RawSplit {
                amount_cents: p.amount_cents,
                note: p.note.as_deref(),
                values: raw_patch(&p.values).map_err(|e| anyhow!("part {}: {e}", i + 1))?,
            })
        })
        .collect::<Result<_>>()?;
    let parts = links::validate_splits(&txn, &raw).map_err(|e| anyhow!(e))?;
    let patches: Vec<&enrich::Patch> = parts.iter().map(|p| &p.values).collect();
    check_patch_refs(app, &instance, &patches).await?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Llm,
        confidence: Some(confidence),
        user_id: caller_user_id(ctx),
    };
    write_enrichment(app, txn, &write, |current| {
        Ok(
            match links::split(current, parts.clone(), confidence).map_err(|e| anyhow!(e))? {
                links::SplitOutcome::Applied(e) => (*e, vec![enrich::Field::Splits], Vec::new()),
                links::SplitOutcome::Unchanged => (current.clone(), Vec::new(), Vec::new()),
                links::SplitOutcome::Skipped => {
                    (current.clone(), Vec::new(), vec![enrich::Field::Splits])
                }
            },
        )
    })
    .await
}

/// `linkHouseholdFinanceRecord`: point one transaction at the invoice it
/// paid or the expense it was. The record must be in a finance instance
/// the caller is also a member of — anything else is the same `NOT_FOUND`
/// as a record that doesn't exist.
pub async fn link_finance_record<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    txn_id: &str,
    kind: HouseholdFinanceLinkKind,
    record_id: &str,
    confidence: i32,
) -> Result<HouseholdEnrichmentResult> {
    use household::{enrich, links};
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    let txn = instance_txn(app, &instance, txn_id).await?;
    if txn.superseded_at.is_some() {
        return Err(anyhow!(
            "transaction {txn_id} was superseded and can't be enriched"
        ));
    }
    let (kind, type_name) = match kind {
        HouseholdFinanceLinkKind::InvoicePayment => {
            (db::FinanceLinkKind::InvoicePayment, "Invoice")
        }
        HouseholdFinanceLinkKind::Expense => (db::FinanceLinkKind::Expense, "Expense"),
    };
    links::check_finance_link(&txn, kind).map_err(|e| anyhow!(e))?;
    let not_found = || ApiError::not_found(type_name, record_id);
    let Some(AuthInfo::User { memberships, .. }) = ctx.data_opt::<AuthInfo>() else {
        return Err(not_found().into());
    };
    let finance_instance_id = match kind {
        db::FinanceLinkKind::InvoicePayment => {
            let invoice = app
                .db()
                .get_invoice_consistent(record_id)
                .await?
                .ok_or_else(not_found)?;
            if !super::auth::is_member(memberships, &invoice.instance_id) {
                return Err(not_found().into());
            }
            if invoice.status != db::InvoiceStatus::Finalized {
                return Err(anyhow!("Only a finalized invoice takes payments"));
            }
            invoice.instance_id
        }
        db::FinanceLinkKind::Expense => {
            let expense = app
                .db()
                .get_expenses(&[record_id])
                .await?
                .into_iter()
                .next()
                .flatten()
                .ok_or_else(not_found)?;
            if !super::auth::is_member(memberships, &expense.instance_id) {
                return Err(not_found().into());
            }
            expense.instance_id
        }
    };
    let is_finance = app
        .db()
        .get_instances(&[finance_instance_id.as_str()])
        .await?
        .into_iter()
        .next()
        .flatten()
        .is_some_and(|i| i.kind == db::InstanceKind::Finance && !i.deleted);
    if !is_finance {
        return Err(not_found().into());
    }
    let link = db::TxnFinanceLink {
        instance_id: finance_instance_id,
        kind,
        id: record_id.to_string(),
    };
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Llm,
        confidence: Some(confidence),
        user_id: caller_user_id(ctx),
    };
    write_enrichment(app, txn, &write, |current| {
        Ok(
            match links::link_finance(current, link.clone(), confidence) {
                links::FinanceOutcome::Applied(e) => (*e, vec![enrich::Field::Finance], Vec::new()),
                links::FinanceOutcome::Unchanged => (current.clone(), Vec::new(), Vec::new()),
                links::FinanceOutcome::Skipped => {
                    (current.clone(), Vec::new(), vec![enrich::Field::Finance])
                }
            },
        )
    })
    .await
}

/// `setHouseholdAudAmount`: what one transaction in another currency came
/// to in AUD, exactly.
pub async fn set_aud_amount<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    txn_id: &str,
    aud_cents: i64,
    confidence: i32,
) -> Result<HouseholdEnrichmentResult> {
    use household::enrich;
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    let txn = instance_txn(app, &instance, txn_id).await?;
    if txn.superseded_at.is_some() {
        return Err(anyhow!(
            "transaction {txn_id} was superseded and can't be enriched"
        ));
    }
    enrich::check_aud_amount(&txn, aud_cents).map_err(|e| anyhow!(e))?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Llm,
        confidence: Some(confidence),
        user_id: caller_user_id(ctx),
    };
    write_enrichment(app, txn, &write, |current| {
        Ok(
            match enrich::set_aud_amount(current, aud_cents, confidence) {
                enrich::AudOutcome::Applied(e) => (*e, vec![enrich::Field::AudAmount], Vec::new()),
                enrich::AudOutcome::Unchanged => (current.clone(), Vec::new(), Vec::new()),
                enrich::AudOutcome::Skipped => {
                    (current.clone(), Vec::new(), vec![enrich::Field::AudAmount])
                }
            },
        )
    })
    .await
}

/// `householdTransferSuggestions`: candidate pairs in a date range, for
/// someone to accept with `linkHouseholdTransfer`. Links nothing.
pub async fn transfer_suggestions<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    from: &str,
    to: &str,
    max_days_apart: i32,
    limit: i32,
) -> Result<HouseholdTransferSuggestions> {
    use household::links;
    let instance = household_instance(app, instance_id).await?;
    if !(0..=links::MAX_TRANSFER_DAYS).contains(&i64::from(max_days_apart)) {
        return Err(anyhow!(
            "maxDaysApart must be 0 to {}",
            links::MAX_TRANSFER_DAYS
        ));
    }
    if !(1..=MAX_SUGGESTION_LIMIT).contains(&limit) {
        return Err(anyhow!("limit must be 1 to {MAX_SUGGESTION_LIMIT}"));
    }
    let txns = live_txns_in_range(app, &instance, None, from, to).await?;
    let found = links::suggest_transfers(&txns, i64::from(max_days_apart));
    let total = found.len() as i32;
    let by_id: std::collections::HashMap<&str, &db::HouseholdTxn> =
        txns.iter().map(|t| (t.id.as_str(), t)).collect();
    let suggestions = found
        .into_iter()
        .take(limit as usize)
        .map(|s| HouseholdTransferSuggestion {
            from_transaction: by_id[s.from_txn_id.as_str()].clone().into(),
            to_transaction: by_id[s.to_txn_id.as_str()].clone().into(),
            days_apart: s.days_apart as i32,
            shared_reference: s.shared_reference,
            alternatives: s.alternatives as i32,
        })
        .collect();
    Ok(HouseholdTransferSuggestions { total, suggestions })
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

/// `householdSpendingSummary`: a period's spending, grouped one way.
pub async fn spending_summary<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    from: &str,
    to: &str,
    group_by: HouseholdSpendingGroupBy,
    filter: &HouseholdSpendingFilter,
    basis: HouseholdSpendingBasis,
) -> Result<HouseholdSpendingSummary> {
    use household::{category, summary};
    let instance = household_instance(app, instance_id).await?;
    fn text(v: &Option<String>) -> Option<&str> {
        v.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    let category_filter = match text(&filter.category) {
        None => None,
        Some(c) => {
            let c = c.to_lowercase();
            let known = match category::canonical(&c) {
                Some(found) => Some(found.id.to_string()),
                None => category::CATEGORIES
                    .iter()
                    .any(|k| k.id.split('.').next() == Some(c.as_str()))
                    .then(|| c.clone()),
            };
            Some(known.ok_or_else(|| anyhow!("{c:?} is not a category or a category group"))?)
        }
    };
    let pure_filter = summary::Filter {
        category: category_filter,
        merchant_id: filter.merchant_id.as_ref().map(|i| i.to_string()),
        beneficiary_person_id: filter.beneficiary_person_id.as_ref().map(|i| i.to_string()),
        event_id: filter.event_id.as_ref().map(|i| i.to_string()),
    };
    if let Some(id) = &pure_filter.event_id
        && !instance.household_events.iter().any(|e| &e.id == id)
    {
        return Err(anyhow!("eventId {id:?} is not an event of this household"));
    }
    let txns = report_txns(
        app,
        &instance,
        filter.account_id.as_ref().map(|a| a.as_str()),
        from,
        to,
        basis,
    )
    .await?;

    let (purchases, rates) = summary_inputs(app, &instance, &txns, from, to).await?;

    let period = summary::Period {
        from,
        to,
        basis: basis.into(),
    };
    let result = summary::summarize(
        &txns,
        &purchases,
        &rates,
        group_by.into(),
        &pure_filter,
        &period,
    );

    // Names for the keys.
    let names: std::collections::HashMap<String, String> = match group_by {
        HouseholdSpendingGroupBy::Merchant => app
            .db()
            .list_household_merchants_by_instance(&instance.id)
            .await?
            .into_iter()
            .map(|m| (m.id, m.name))
            .collect(),
        HouseholdSpendingGroupBy::Beneficiary => app
            .db()
            .list_household_people_by_instance(&instance.id)
            .await?
            .into_iter()
            .map(|p| (p.id, p.fields.name))
            .collect(),
        HouseholdSpendingGroupBy::Account => app
            .db()
            .list_household_accounts_by_instance(&instance.id)
            .await?
            .into_iter()
            .map(|a| (a.id, a.fields.name))
            .collect(),
        HouseholdSpendingGroupBy::Event => instance
            .household_events
            .iter()
            .map(|e| (e.id.clone(), e.name.clone()))
            .collect(),
        _ => Default::default(),
    };
    let label = |key: &Option<String>| -> String {
        let Some(k) = key else {
            return match group_by {
                HouseholdSpendingGroupBy::Category | HouseholdSpendingGroupBy::CategoryGroup => {
                    "Uncategorised"
                }
                HouseholdSpendingGroupBy::Merchant => "No merchant",
                HouseholdSpendingGroupBy::Beneficiary => "The household",
                HouseholdSpendingGroupBy::Event => "No event",
                HouseholdSpendingGroupBy::Account | HouseholdSpendingGroupBy::Month => "",
            }
            .to_string();
        };
        match group_by {
            HouseholdSpendingGroupBy::Category => category::canonical(k)
                .map(|c| format!("{}: {}", c.group_label, c.label))
                .unwrap_or_else(|| k.clone()),
            HouseholdSpendingGroupBy::CategoryGroup => category::CATEGORIES
                .iter()
                .find(|c| c.id.split('.').next() == Some(k.as_str()))
                .map(|c| c.group_label.to_string())
                .unwrap_or_else(|| k.clone()),
            HouseholdSpendingGroupBy::Merchant
            | HouseholdSpendingGroupBy::Beneficiary
            | HouseholdSpendingGroupBy::Account
            | HouseholdSpendingGroupBy::Event => names.get(k).cloned().unwrap_or_else(|| k.clone()),
            HouseholdSpendingGroupBy::Month => k.clone(),
        }
    };
    Ok(HouseholdSpendingSummary {
        from: from.to_string(),
        to: to.to_string(),
        currency: summary::REPORT_CURRENCY.to_string(),
        spend_cents: result.spend_cents,
        baseline_spend_cents: result.baseline_spend_cents,
        business_spend_cents: result.business_spend_cents,
        uncategorised_spend_cents: result.uncategorised_spend_cents,
        groups: result
            .groups
            .iter()
            .map(|g| HouseholdSpendingGroup {
                label: label(&g.key),
                key: g.key.clone(),
                spend_cents: g.spend_cents,
                baseline_spend_cents: g.baseline_spend_cents,
                count: g.count as i32,
            })
            .collect(),
        kinds: result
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
            count: result.unclassified.count as i32,
            money_in_cents: result.unclassified.money_in_cents,
            money_out_cents: result.unclassified.money_out_cents,
        },
        unconverted: result
            .unconverted
            .into_iter()
            .map(|u| HouseholdUnconverted {
                currency: u.currency,
                count: u.count as i32,
                amount_cents: u.amount_cents,
            })
            .collect(),
        needs_review_count: result.needs_review_count as i32,
        basis,
        spread_from_earlier_cents: result.spread_from_earlier_cents,
        spread_from_later_cents: result.spread_from_later_cents,
        spread_out_cents: result.spread_out_cents,
        provisional_spend_cents: result.provisional_spend_cents,
        provisional_count: result.provisional_count as i32,
    })
}

/// What the summary needs beside the period's transactions: the purchase of
/// every linked refund among them (wherever it is dated) and the AUD/USD
/// rates, oldest first.
async fn summary_inputs<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    txns: &[db::HouseholdTxn],
    from: &str,
    to: &str,
) -> Result<(
    std::collections::HashMap<String, db::HouseholdTxn>,
    Vec<(String, u64)>,
)> {
    // The purchase of every linked refund, wherever it is dated.
    let mut purchases: std::collections::HashMap<String, db::HouseholdTxn> = txns
        .iter()
        .filter(|t| !t.enrichment.refunded_by_txn_ids.is_empty())
        .map(|t| (t.id.clone(), t.clone()))
        .collect();
    let mut missing: Vec<&str> = txns
        .iter()
        .filter_map(|t| t.enrichment.refund_of_txn_id.as_deref())
        .filter(|id| !purchases.contains_key(*id))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    for chunk in missing.chunks(100) {
        for p in app
            .db()
            .get_household_txns(chunk)
            .await?
            .into_iter()
            .flatten()
        {
            if p.instance_id == instance.id {
                purchases.insert(p.id.clone(), p);
            }
        }
    }

    // Rates only when something needs converting, from a little before the
    // period so its first days have a rate on or before them.
    // A spread payment posted outside the period converts at its own date.
    let last = txns.last().map_or(to, |t| t.posted_date.as_str()).max(to);
    let rates: Vec<(String, u64)> = if txns.iter().any(|t| t.currency != summary::REPORT_CURRENCY) {
        let first = txns.first().map_or(from, |t| t.posted_date.as_str());
        let start = chrono::NaiveDate::parse_from_str(first, "%Y-%m-%d")
            .map(|d| {
                (d - chrono::Duration::days(14))
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_else(|_| first.to_string());
        app.db()
            .list_household_fx_rates(&instance.id, fx::PAIR_AUDUSD, &start, last)
            .await?
            .into_iter()
            .map(|r| (r.date, r.rate_micros))
            .collect()
    } else {
        Vec::new()
    };

    Ok((purchases, rates))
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

/// `householdSpendingLines`: the lines `householdSpendingSummary` adds up,
/// one by one, from the same pure function — for a client that wants to
/// group them several ways at once and show what is behind a figure.
pub async fn spending_lines<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    from: &str,
    to: &str,
    account_id: Option<&str>,
    basis: HouseholdSpendingBasis,
) -> Result<HouseholdSpendingLines> {
    let instance = household_instance(app, instance_id).await?;
    let txns = report_txns(app, &instance, account_id, from, to, basis).await?;
    let (purchases, rates) = summary_inputs(app, &instance, &txns, from, to).await?;
    let period = summary::Period {
        from,
        to,
        basis: basis.into(),
    };
    let result = summary::spending_lines(&txns, &purchases, &rates, &period);
    Ok(HouseholdSpendingLines {
        basis,
        spread_out_cents: result
            .outside
            .iter()
            .filter(|l| l.is_household_spending())
            .map(|l| -l.cents)
            .sum(),
        lines: result
            .lines
            .iter()
            .map(|l| HouseholdSpendingLine {
                transaction: l.txn.clone().into(),
                date: l.date.clone(),
                spread: l.spread.as_ref().map(|s| HouseholdLineSpread {
                    from: s.from.clone(),
                    to: s.to.clone(),
                    until: s.until.clone(),
                    whole_amount_cents: s.whole_cents,
                }),
                part: l.part.map(|p| p as i32),
                amount_cents: l.cents,
                kind: l.kind.map(Into::into),
                category: l.category.clone(),
                merchant_id: l.merchant_id.clone().map(ID),
                beneficiary_person_id: l.beneficiary_person_id.clone().map(ID),
                event_id: l.event_id.clone().map(ID),
                business: l.business,
                spending: l.is_household_spending(),
            })
            .collect(),
        unconverted: result
            .unconverted
            .into_iter()
            .map(|u| HouseholdUnconverted {
                currency: u.currency,
                count: u.count as i32,
                amount_cents: u.amount_cents,
            })
            .collect(),
    })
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

/// The most transactions one `applyHouseholdRules` call changes.
const MAX_RULE_WRITES: usize = 300;
const MAX_RULE_MATCH_SAMPLES: i32 = 50;

async fn checked_match<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    m: &HouseholdRuleMatchInput,
) -> Result<db::RuleMatch> {
    let matcher = household::rules::validate_match(&household::rules::RawMatch {
        description_contains: m.description_contains.as_deref(),
        bank_txn_type: m.bank_txn_type.as_deref(),
        bank_category: m.bank_category.as_deref(),
        account_id: m.account_id.as_ref().map(|i| i.as_str()),
        amount_min_cents: m.amount_min_cents,
        amount_max_cents: m.amount_max_cents,
    })
    .map_err(|e| anyhow!(e))?;
    if let Some(account_id) = &matcher.account_id {
        instance_account(app, &instance.id, account_id).await?;
    }
    Ok(matcher)
}

async fn checked_rule<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    input: &HouseholdRuleInput,
) -> Result<db::HouseholdRuleFields> {
    let matcher = checked_match(app, instance, &input.matcher).await?;
    let set = raw_patch(&input.set)
        .and_then(|raw| household::enrich::validate_patch(&raw))
        .map_err(|e| anyhow!(e))?;
    check_patch_refs(app, instance, &[&set]).await?;
    household::rules::validate_rule(&input.name, input.priority, input.disabled, matcher, set)
        .map_err(|e| anyhow!(e))
}

async fn sorted_rules<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<Vec<db::HouseholdRule>> {
    let mut rules = app
        .db()
        .list_household_rules_by_instance(instance_id)
        .await?;
    household::rules::sort(&mut rules);
    Ok(rules)
}

/// `householdRules`: in the order they run.
pub async fn list_rules<A: App + HasDb>(app: &A, instance_id: &str) -> Result<Vec<HouseholdRule>> {
    let instance = household_instance(app, instance_id).await?;
    Ok(sorted_rules(app, &instance.id)
        .await?
        .into_iter()
        .map(Into::into)
        .collect())
}

/// `householdRuleMatches`: try a matcher before making it a rule.
pub async fn rule_matches<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    matcher: &HouseholdRuleMatchInput,
    limit: i32,
) -> Result<HouseholdRuleMatches> {
    let instance = household_instance(app, instance_id).await?;
    let matcher = checked_match(app, &instance, matcher).await?;
    let limit = limit.clamp(1, MAX_RULE_MATCH_SAMPLES) as usize;
    let hits: Vec<db::HouseholdTxn> = app
        .db()
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none() && household::rules::matches(&matcher, t))
        .collect();
    Ok(HouseholdRuleMatches {
        total: hits.len() as i32,
        transactions: hits.into_iter().rev().take(limit).map(Into::into).collect(),
    })
}

/// `createHouseholdRule`. Creating a rule changes no transaction:
/// `applyHouseholdRules` does.
pub async fn create_rule<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    input: &HouseholdRuleInput,
) -> Result<HouseholdRule> {
    let instance = household_instance(app, instance_id).await?;
    let fields = checked_rule(app, &instance, input).await?;
    let existing = app
        .db()
        .list_household_rules_by_instance(&instance.id)
        .await?;
    if existing.len() >= household::rules::MAX_RULES {
        return Err(anyhow!(
            "A household has at most {} rules",
            household::rules::MAX_RULES
        ));
    }
    Ok(app
        .db()
        .create_household_rule(&instance.id, &fields)
        .await?
        .into())
}

/// `updateHouseholdRule`: a full replace. Values the rule already set stay.
pub async fn update_rule<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
    input: &HouseholdRuleInput,
) -> Result<HouseholdRule> {
    let memberships = caller_memberships(ctx)?;
    let current = app
        .db()
        .get_household_rules(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|r| is_member(memberships, &r.instance_id))
        .ok_or_else(|| ApiError::not_found("HouseholdRule", id))?;
    let instance = household_instance(app, &current.instance_id).await?;
    let fields = checked_rule(app, &instance, input).await?;
    app.db().update_household_rule(&current.id, &fields).await?;
    Ok(db::HouseholdRule {
        fields,
        updated_at: crate::clock::now_sec(),
        ..current
    }
    .into())
}

/// `applyHouseholdRules`: run the enabled rules over every transaction of
/// the instance. Safe to repeat — a transaction the rules already agree
/// with is not written.
pub async fn apply_rules<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
) -> Result<HouseholdRulesApplied> {
    let instance = household_instance(app, instance_id).await?;
    let rules = sorted_rules(app, &instance.id).await?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Rule,
        confidence: Some(100),
        user_id: caller_user_id(ctx),
    };
    let mut out = HouseholdRulesApplied {
        checked: 0,
        changed: 0,
        more: false,
    };
    if rules.iter().all(|r| r.fields.disabled) {
        return Ok(out);
    }
    let txns = app
        .db()
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?;
    for txn in txns.into_iter().filter(|t| t.superseded_at.is_none()) {
        if household::rules::apply(&rules, &txn, &txn.enrichment)
            .applied
            .is_empty()
        {
            out.checked += 1;
            continue;
        }
        if out.changed as usize >= MAX_RULE_WRITES {
            out.more = true;
            break;
        }
        out.checked += 1;
        let facts = txn.clone();
        let result = write_enrichment(app, txn, &write, |current| {
            let p = household::rules::apply(&rules, &facts, current);
            Ok((p.enrichment, p.applied, p.skipped))
        })
        .await?;
        if !result.applied.is_empty() {
            out.changed += 1;
        }
    }
    Ok(out)
}
