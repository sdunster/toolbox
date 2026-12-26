//! Bank exports: importing one into an account, the conflicts it can raise,
//! which days each account's imports cover, and what to export next.
//!
//! How a file is parsed, checked and written is `household::import`, which
//! the CLI's backfill calls too.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Result, anyhow};

use super::provisional::{self, Suggestion};
use super::rules::sorted_rules;
use super::{accounts, by_id, household_instance, instance_account, one};
use crate::access::{Actor, Writer};
use crate::app::{HasDb, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::household;

/// What importing a statement did.
#[derive(Clone, Debug)]
pub struct StatementImport {
    pub batch: db::HouseholdImportBatch,
    /// The same file had already been imported into this account: nothing was
    /// written, and `batch` is that earlier import.
    pub already_imported: bool,
    /// Provisional transactions one of the account's imported ones could be
    /// the bank side of. Nothing is matched by an import.
    pub provisional_suggestions: Vec<Suggestion>,
}

/// One account's merged import ranges, gaps and open conflicts.
#[derive(Clone, Debug)]
pub struct AccountCoverage {
    pub account: db::HouseholdAccount,
    /// Merged import ranges (first and last day), oldest first.
    pub ranges: Vec<(String, String)>,
    /// The days between them no import covers.
    pub gaps: Vec<(String, String)>,
    pub open_conflicts: i32,
}

impl AccountCoverage {
    /// The last day covered.
    pub fn last_date(&self) -> Option<&str> {
        self.ranges.last().map(|r| r.1.as_str())
    }
}

/// One account on the import checklist.
#[derive(Clone, Debug)]
pub struct ChecklistItem {
    pub coverage: AccountCoverage,
    /// The latest day a balance is recorded for.
    pub last_balance_check_date: Option<String>,
    pub next: household::checklist::Item,
}

/// What to export from each bank next.
#[derive(Clone, Debug)]
pub struct ImportChecklist {
    /// The day it was worked out for (UTC).
    pub as_of: String,
    pub due_after_days: i64,
    /// Every open account by name, and every closed one whose imports don't
    /// yet reach the day it closed.
    pub items: Vec<ChecklistItem>,
    /// How many items need an export.
    pub due_count: usize,
    /// How many need a statement balance recorded.
    pub balance_checks_due: usize,
    /// Open conflicts across the items.
    pub open_conflicts: i32,
}

/// Import one bank export into an account. Everything is checked first, and a
/// file that fails writes nothing. Safe to repeat: the same file again reports
/// the earlier import, or finishes it if it was interrupted. Any member;
/// `NOT_FOUND` for an account that's missing or not theirs.
pub async fn import(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    account_id: &str,
    filename: &str,
    content: &str,
) -> Result<StatementImport> {
    let user = who.require_user()?;
    let account = accounts::get(app, *who, account_id)
        .await?
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", account_id))?;
    household_instance(app, &account.instance_id).await?;
    let outcome = household::import::import_file(
        app.db(),
        app.storage(),
        &account,
        filename,
        content.as_bytes(),
        Some(user.id),
    )
    .await?;
    let provisional_suggestions = provisional::suggestions_for_account(app, &account).await?;
    Ok(StatementImport {
        batch: outcome.batch,
        already_imported: outcome.already_imported,
        provisional_suggestions,
    })
}

/// A household's imports, or one account's, newest first.
pub async fn list_batches(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    account_id: Option<&str>,
) -> Result<Vec<db::HouseholdImportBatch>> {
    who.require_member(instance_id)?;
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
        .collect())
}

/// The conflicts imports raised, newest first: open ones only, unless asked.
pub async fn list_conflicts(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    include_resolved: bool,
) -> Result<Vec<db::HouseholdConflict>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    Ok(app
        .db()
        .list_household_conflicts_by_instance(&instance.id)
        .await?
        .into_iter()
        .filter(|c| include_resolved || c.resolution.is_none())
        .collect())
}

/// The stored transactions each of `conflicts` is about, those that still
/// exist, read in one batch. `NOT_FOUND` for a conflict in an instance the
/// caller isn't in.
pub async fn conflicting_txns(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    conflicts: &[db::HouseholdConflict],
) -> Result<Vec<Vec<db::HouseholdTxn>>> {
    let user = who.require_user()?;
    for c in conflicts {
        user.member_record("HouseholdConflict", &c.id, Some(c), |c| &c.instance_id)?;
    }
    let ids = conflicts.iter().flat_map(|c| &c.existing_txn_ids);
    let ids: Vec<_> = ids.collect::<BTreeSet<_>>().into_iter().collect();
    let txns = by_id(app.db().get_household_txns(&ids).await?);
    let existing = |c: &db::HouseholdConflict| {
        let found = c.existing_txn_ids.iter().filter_map(|id| txns.get(id));
        let here = found.filter(|t| t.instance_id == c.instance_id);
        here.cloned().collect()
    };
    Ok(conflicts.iter().map(existing).collect())
}

/// Resolve a conflict: keep the stored transactions (`Ignore`), add the held
/// rows beside them (`Insert`), or add them and supersede the stored ones
/// (`Supersede`). One-way: `CONFLICT` for one already resolved.
pub async fn resolve_conflict(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    resolution: db::ConflictResolution,
) -> Result<db::HouseholdConflict> {
    let user = who.require_user()?;
    let conflict = one(app.db().get_household_conflicts(&[id]).await?);
    let conflict = user.member_record("HouseholdConflict", id, conflict, |c| &c.instance_id)?;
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
    let account = one(app
        .db()
        .get_household_accounts(&[conflict.account_id.as_str()])
        .await?)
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
    let user_id = Some(user.id);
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

/// Which days each account's completed imports cover: every account, closed
/// ones included, by name.
pub async fn coverage(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<AccountCoverage>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    account_coverage(app, &instance.id).await
}

/// What to export from each bank next, worked out from what its imports cover
/// and the balances recorded. `due_after_days` (default 7) is how far behind
/// today an account may be before it is due.
pub async fn checklist(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    due_after_days: Option<i32>,
) -> Result<ImportChecklist> {
    who.require_member(instance_id)?;
    let due_after = due_after_days
        .map(i64::from)
        .unwrap_or(household::checklist::DEFAULT_DUE_AFTER_DAYS);
    if !(0..=365).contains(&due_after) {
        return Err(anyhow!("dueAfterDays must be between 0 and 365"));
    }
    let instance = household_instance(app, instance_id).await?;
    let coverage = account_coverage(app, &instance.id).await?;
    let mut last_check: HashMap<String, String> = Default::default();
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
    let today = finance::today_utc();
    let items: Vec<ChecklistItem> = coverage
        .into_iter()
        .filter_map(|c| {
            let last_balance = last_check.get(&c.account.id).cloned();
            let next = household::checklist::item(
                &c.account.fields,
                c.last_date(),
                last_balance.as_deref(),
                &today,
                due_after,
            )?;
            Some(ChecklistItem {
                coverage: c,
                last_balance_check_date: last_balance,
                next,
            })
        })
        .collect();
    Ok(ImportChecklist {
        as_of: today,
        due_after_days: due_after,
        due_count: items
            .iter()
            .filter(|i| i.next.status != household::checklist::Status::UpToDate)
            .count(),
        balance_checks_due: items.iter().filter(|i| i.next.balance_check_due).count(),
        open_conflicts: items.iter().map(|i| i.coverage.open_conflicts).sum(),
        items,
    })
}

/// Every account of the (already checked) instance, by name, with what its
/// completed imports cover.
async fn account_coverage(
    app: &(impl HasDb + Sync),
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
