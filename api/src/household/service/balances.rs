//! Balances read off statements, each compared with the imported transactions
//! on every read. The verdict is never stored.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};

use super::{accounts, household_instance, instance_account, one};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::household;
use crate::household::balance::Evaluation;

/// A recorded balance and what the transactions say about it.
#[derive(Clone, Debug)]
pub struct EvaluatedCheck {
    pub check: db::HouseholdBalanceCheck,
    pub evaluation: Evaluation,
}

/// Record an account's closing balance on a day, replacing any already there,
/// and say how it compares. Any member; `NOT_FOUND` for an account that's
/// missing or not theirs.
pub async fn record(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    account_id: &str,
    date: &str,
    balance_cents: i64,
    note: Option<&str>,
) -> Result<EvaluatedCheck> {
    let user = who.require_user()?;
    let account = accounts::get(app, *who, account_id)
        .await?
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", account_id))?;
    household_instance(app, &account.instance_id).await?;
    // Tomorrow in UTC, so "today" is accepted in every timezone.
    let latest = finance::add_days(&finance::today_utc(), 1).map_err(|e| anyhow!(e))?;
    let (date, note) = household::balance::validate_check(date, balance_cents, note, &latest)
        .map_err(|e| anyhow!(e))?;
    let check = db::HouseholdBalanceCheck {
        id: db::HouseholdBalanceCheck::make_id(&account.id, &date),
        instance_id: account.instance_id.clone(),
        account_id: account.id.clone(),
        date,
        balance_cents,
        note,
        recorded_by_user_id: Some(user.id.to_string()),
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
        .find(|c| c.check.id == id)
        .ok_or_else(|| anyhow!("balance check {id} vanished while evaluating it"))
}

/// Delete a recorded balance (a mistyped amount or day) and return its id.
pub async fn remove(app: &(impl HasDb + Sync), who: Writer<'_>, id: &str) -> Result<String> {
    let user = who.require_user()?;
    let check = one(app.db().get_household_balance_checks(&[id]).await?);
    let check = user.member_record("HouseholdBalanceCheck", id, check, |c| &c.instance_id)?;
    household_instance(app, &check.instance_id).await?;
    app.db().delete_household_balance_check(&check.id).await?;
    Ok(check.id)
}

/// Every account's recorded balances (grouped by account, each oldest first)
/// or one's.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    account_id: Option<&str>,
) -> Result<Vec<EvaluatedCheck>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    if let Some(a) = account_id {
        instance_account(app, &instance.id, a).await?;
    }
    let mut by_account: BTreeMap<String, Vec<db::HouseholdBalanceCheck>> = Default::default();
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

/// Evaluate one account's checks (any order) against its transactions and
/// import coverage; returned oldest first.
async fn evaluate_checks(
    app: &(impl HasDb + Sync),
    account_id: &str,
    mut checks: Vec<db::HouseholdBalanceCheck>,
    batches: &[db::HouseholdImportBatch],
) -> Result<Vec<EvaluatedCheck>> {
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
        .map(|(check, evaluation)| EvaluatedCheck { check, evaluation })
        .collect())
}
