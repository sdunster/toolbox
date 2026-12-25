//! Provisional transactions: what other operations need to know about the
//! open ones. Creating, matching and voiding them is still in
//! `household_provisional` beside the resolvers.

use std::collections::HashMap;

use anyhow::Result;

use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::finance;
use crate::household::provisional;

/// A provisional transaction and the imported one it could be matched to.
#[derive(Clone, Debug)]
pub struct Suggestion {
    pub provisional: db::HouseholdTxn,
    pub transaction: db::HouseholdTxn,
    pub days_apart: u64,
}

/// The instance's open provisional transactions, every account's or one's.
/// The index is eventually consistent, so each is checked again.
pub(crate) async fn open_provisionals(
    app: &(impl HasDb + Sync),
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

/// The instance's open provisional transactions (every account's or
/// one's), each with whether it is stale.
pub(crate) async fn waiting(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    account_id: Option<&str>,
) -> Result<Vec<(db::HouseholdTxn, bool)>> {
    let open = open_provisionals(app, &instance.id, account_id).await?;
    if open.is_empty() {
        return Ok(Vec::new());
    }
    let covered = covered_through(app, &instance.id).await?;
    let accounts = if open.iter().any(|t| t.account_id.is_none()) {
        app.db()
            .list_household_accounts_by_instance(&instance.id)
            .await?
    } else {
        Vec::new()
    };
    Ok(open
        .into_iter()
        .map(|t| {
            let through = match &t.account_id {
                Some(a) => covered.get(a).map(String::as_str),
                None => provisional::covered_through_any(
                    &t,
                    accounts
                        .iter()
                        .map(|a| (a, covered.get(&a.id).map(String::as_str))),
                ),
            };
            let stale = provisional::is_stale(&t, through);
            (t, stale)
        })
        .collect())
}

/// The pairs whose imported side is in `account`: what an import reports.
pub(super) async fn suggestions_for_account(
    app: &(impl HasDb + Sync),
    account: &db::HouseholdAccount,
) -> Result<Vec<Suggestion>> {
    let open = open_provisionals(app, &account.instance_id, None).await?;
    if open.is_empty() {
        return Ok(Vec::new());
    }
    let bank: Vec<db::HouseholdTxn> = bank_txns_near(app, &account.instance_id, &open)
        .await?
        .into_iter()
        .filter(|t| t.account_id.as_deref() == Some(account.id.as_str()))
        .collect();
    Ok(provisional::suggest(&open, &bank)
        .into_iter()
        .map(|(p, b)| Suggestion {
            days_apart: finance::report::days_between(&open[p].posted_date, &bank[b].posted_date)
                .unsigned_abs(),
            provisional: open[p].clone(),
            transaction: bank[b].clone(),
        })
        .collect())
}

/// Imported transactions dated within the match window of any of `open`.
pub(crate) async fn bank_txns_near(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    open: &[db::HouseholdTxn],
) -> Result<Vec<db::HouseholdTxn>> {
    let (Some(first), Some(last)) = (
        open.iter().map(|t| t.posted_date.as_str()).min(),
        open.iter().map(|t| t.posted_date.as_str()).max(),
    ) else {
        return Ok(Vec::new());
    };
    let shift = |date: &str, days: i64| -> String {
        chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.checked_add_signed(chrono::Duration::days(days)))
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| date.to_string())
    };
    let from = shift(first, -provisional::MATCH_WINDOW_DAYS);
    let to = shift(last, provisional::MATCH_WINDOW_DAYS);
    Ok(app
        .db()
        .list_household_txns_by_instance(instance_id, Some(&from), Some(&to))
        .await?
        .into_iter()
        .filter(provisional::is_matchable)
        .collect())
}

/// The day each account's completed imports reach.
async fn covered_through(
    app: &(impl HasDb + Sync),
    instance_id: &str,
) -> Result<HashMap<String, String>> {
    let mut out: HashMap<String, String> = HashMap::new();
    for b in app
        .db()
        .list_household_import_batches_by_instance(instance_id)
        .await?
    {
        if b.status != db::ImportBatchStatus::Complete {
            continue;
        }
        let end = out.entry(b.account_id.clone()).or_default();
        if b.range_end > *end {
            *end = b.range_end.clone();
        }
    }
    Ok(out)
}
