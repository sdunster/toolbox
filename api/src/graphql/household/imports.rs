//! Statement imports, the conflicts they raise, coverage and the import
//! checklist. See `household::service::imports`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db::prelude::*;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::imports;
use crate::{db, household};

use super::transactions::HouseholdTransaction;
use crate::graphql::convert::into_all;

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
    pub provisional_suggestions: Vec<super::provisional::HouseholdProvisionalSuggestion>,
}

impl From<imports::StatementImport> for HouseholdImportResult {
    fn from(r: imports::StatementImport) -> Self {
        Self {
            batch: r.batch.into(),
            already_imported: r.already_imported,
            provisional_suggestions: into_all(r.provisional_suggestions),
        }
    }
}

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

impl From<imports::AccountCoverage> for HouseholdAccountCoverage {
    fn from(c: imports::AccountCoverage) -> Self {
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

impl From<imports::ChecklistItem> for HouseholdImportChecklistItem {
    fn from(i: imports::ChecklistItem) -> Self {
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

impl From<imports::ImportChecklist> for HouseholdImportChecklist {
    fn from(c: imports::ImportChecklist) -> Self {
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

pub(super) struct HouseholdImportsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdImportsQuery<A> {
    /// A household instance's statement imports, newest first — optionally
    /// one account's. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_import_batches(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
    ) -> Result<Vec<HouseholdImportBatch>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            imports::list_batches(
                &**app,
                actor(ctx),
                instance_id.as_str(),
                account_id.as_ref().map(|a| a.as_str()),
            )
            .await?,
        ))
    }

    /// A household instance's import conflicts, newest first — open ones
    /// only unless `includeResolved`. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_conflicts(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_resolved: bool,
    ) -> Result<Vec<HouseholdConflict<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(
            imports::list_conflicts(&**app, actor(ctx), instance_id.as_str(), include_resolved)
                .await?
                .into_iter()
                .map(HouseholdConflict::new)
                .collect(),
        )
    }

    /// Which days each account's imports cover, the gaps between, and its
    /// open conflicts. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_coverage(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdAccountCoverage>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            imports::coverage(&**app, actor(ctx), instance_id.as_str()).await?,
        ))
    }

    /// The monthly import checklist: for each account, whether a statement
    /// export is due, which days to export and in what format, and whether a
    /// statement balance should be recorded. `dueAfterDays` (default 7) is how
    /// far behind today an account may be before it is due. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_import_checklist(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        due_after_days: Option<i32>,
    ) -> Result<HouseholdImportChecklist> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(
            imports::checklist(&**app, actor(ctx), instance_id.as_str(), due_after_days)
                .await?
                .into(),
        )
    }
}

pub(super) struct HouseholdImportsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdImportsMutation<A>
{
    /// Import one bank export (`content` is the file's text) into a household
    /// account: a NAB or Chase CSV, or an Apple Card or Capital One OFX, by the
    /// account's `institution`. Checks everything first — the file's account
    /// number (where it has one) against the account's, and its running balance
    /// (where it has one) — and refuses a file that fails, writing nothing. Safe to repeat: the same
    /// file again reports `alreadyImported` (or finishes an interrupted
    /// import), and transactions already there from an overlapping file are
    /// skipped. Any member; `NOT_FOUND` for an account that's missing or not
    /// yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn import_household_statement(
        &self,
        ctx: &Context<'_>,
        account_id: ID,
        filename: String,
        content: String,
    ) -> Result<HouseholdImportResult> {
        Ok(imports::import(
            &*self.app,
            actor(ctx).writer()?,
            account_id.as_str(),
            &filename,
            &content,
        )
        .await?
        .into())
    }

    /// Resolve an import conflict: `IGNORE` keeps the stored transactions
    /// (and drops any held rows), `INSERT` adds the held rows beside them,
    /// `SUPERSEDE` adds the held rows and supersedes the stored ones (kept,
    /// but hidden from every listing). Nothing is deleted. One-way: a
    /// resolved conflict can't be reopened. Any member; `NOT_FOUND` for a
    /// conflict that's missing or not yours, `CONFLICT` if already resolved.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn resolve_household_conflict(
        &self,
        ctx: &Context<'_>,
        id: ID,
        resolution: HouseholdConflictResolution,
    ) -> Result<HouseholdConflict<A>> {
        Ok(HouseholdConflict::new(
            imports::resolve_conflict(
                &*self.app,
                actor(ctx).writer()?,
                id.as_str(),
                resolution.into(),
            )
            .await?,
        ))
    }
}
