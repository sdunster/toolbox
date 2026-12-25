//! Reading transactions: listed, narrowed, searched, by id, and which still
//! need attention.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow};

use super::provisional::open_provisionals;
use super::{household_instance, instance_account};
use crate::access::Actor;
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::finance;
use crate::household::filter::TxnFilter;
use crate::household::fx;
use crate::household::issues::{self, Issue};
use crate::household::search::{self, Hit, Search};

/// What [`list`] narrows by; every condition given must hold. The fields
/// from `kind` on are [`TxnFilter`]'s.
#[derive(Clone, Debug, Default)]
pub struct TransactionFilter {
    /// Words looked for in everything the transaction is known by, the lines
    /// on its receipts included (`household::search`).
    pub search: Option<String>,
    /// Words that must each be in the description or the bank's merchant name.
    pub description_contains: Option<String>,
    /// Bounds on the amount's magnitude, inclusive.
    pub min_amount_cents: Option<i64>,
    pub max_amount_cents: Option<i64>,
    pub merchant_id: Option<String>,
    pub has_receipt: Option<bool>,
    pub kind: Option<db::TxnKind>,
    pub category: Option<String>,
    pub event_id: Option<String>,
    pub beneficiary_person_id: Option<String>,
    pub batch_id: Option<String>,
    pub money_in: Option<bool>,
    pub unconfirmed: Option<bool>,
    pub flagged: Option<bool>,
    pub provisional: Option<bool>,
    pub issue: Option<Issue>,
}

/// A receipt line that made a transaction match a search.
#[derive(Clone, Debug)]
pub struct SearchLine {
    pub txn_id: String,
    pub item: db::HouseholdReceiptItem,
}

/// The longest span a listing or a report covers, in days.
const MAX_TXN_RANGE_DAYS: i64 = 731;

/// The most transactions [`by_id`] reads in one call.
const MAX_TXNS_BY_ID: usize = 100;

/// Transactions dated `from..=to` (at most two years), oldest first: every
/// account's or one's, narrowed by `narrow_by`. Superseded ones are left out.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    account_id: Option<&str>,
    from: &str,
    to: &str,
    narrow_by: &TransactionFilter,
) -> Result<Vec<db::HouseholdTxn>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let mut filter = checked_filter(narrow_by)?;
    let search = Search::parse(narrow_by.search.as_deref()).map_err(|e| anyhow!(e))?;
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
    if filter.issue == Some(Issue::Unconverted) {
        filter.usd_rates_from = usd_rates_from(app, &instance.id, &txns).await?;
    }
    Ok(txns
        .into_iter()
        .filter(|t| filter.matches(t, with_receipt.contains(&t.id)))
        .collect())
}

/// The household's transactions with these ids, in the order asked. An id that
/// is missing, or another instance's, is left out; the two are not told apart.
pub async fn by_id(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    ids: &[String],
) -> Result<Vec<db::HouseholdTxn>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    if ids.len() > MAX_TXNS_BY_ID {
        return Err(anyhow!("at most {MAX_TXNS_BY_ID} transactions in one call"));
    }
    Ok(app
        .db()
        .get_household_txns(ids)
        .await?
        .into_iter()
        .flatten()
        .filter(|t| t.instance_id == instance.id)
        .collect())
}

/// The receipt lines that make the transactions dated `from..=to` match
/// `search`, in the transactions' order. None for a transaction whose own text
/// already has every word.
pub async fn search_lines(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    account_id: Option<&str>,
    from: &str,
    to: &str,
    search: Option<&str>,
) -> Result<Vec<SearchLine>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let Some(search) = Search::parse(search).map_err(|e| anyhow!(e))? else {
        return Ok(vec![]);
    };
    let txns = live_txns_in_range(app, &instance, account_id, from, to).await?;
    let index = search_index(app, &instance.id).await?;
    let mut lines = vec![];
    for t in &txns {
        if let Some(Hit::Lines(found)) = index.hit(&search, t) {
            lines.extend(found.into_iter().map(|i| SearchLine {
                txn_id: t.id.clone(),
                item: i.clone(),
            }));
        }
    }
    Ok(lines)
}

/// How many of the transactions dated `from..=to` (every account's or one's)
/// have each issue: every issue listed, in a fixed order.
pub async fn issue_counts(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    account_id: Option<&str>,
    from: &str,
    to: &str,
) -> Result<Vec<(Issue, i32)>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let txns = live_txns_in_range(app, &instance, account_id, from, to).await?;
    let receipts = receipt_txn_ids(app, &instance.id).await?;
    let rates_from = usd_rates_from(app, &instance.id, &txns).await?;
    let mut counts = HashMap::<Issue, i32>::new();
    for t in &txns {
        let context = issues::Context {
            has_receipt: receipts.contains(&t.id),
            usd_rates_from: rates_from.as_deref(),
        };
        for i in issues::issues(t, context) {
            *counts.entry(i).or_default() += 1;
        }
    }
    Ok(Issue::ALL
        .into_iter()
        .map(|i| (i, counts.get(&i).copied().unwrap_or(0)))
        .collect())
}

/// The filter's own checks, before anything is read.
fn checked_filter(f: &TransactionFilter) -> Result<TxnFilter> {
    let mut filter = TxnFilter::new(
        f.description_contains.as_deref(),
        f.min_amount_cents,
        f.max_amount_cents,
        f.merchant_id.as_deref(),
        f.has_receipt,
    )
    .map_err(|e| anyhow!(e))?;
    filter.kind = f.kind;
    filter.category = f.category.clone().filter(|c| !c.is_empty());
    filter.event_id = f.event_id.clone();
    filter.beneficiary_person_id = f.beneficiary_person_id.clone();
    filter.batch_id = f.batch_id.clone();
    filter.money_in = f.money_in;
    filter.unconfirmed = f.unconfirmed;
    filter.flagged = f.flagged;
    filter.provisional = f.provisional;
    filter.issue = f.issue;
    Ok(filter)
}

/// An instance's transactions dated `from..=to` (at most two years), oldest
/// first, without the superseded ones — every account's or one's.
pub(super) async fn live_txns_in_range(
    app: &(impl HasDb + Sync),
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

/// The ids of the instance's transactions with a live receipt.
async fn receipt_txn_ids(app: &(impl HasDb + Sync), instance_id: &str) -> Result<HashSet<String>> {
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
async fn usd_rates_from(
    app: &(impl HasDb + Sync),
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

/// What a search looks in. The instance's receipts and their lines are read
/// whole rather than by date: a line is dated by its receipt, which can be
/// well away from the day the bank posted the payment.
async fn search_index(app: &(impl HasDb + Sync), instance_id: &str) -> Result<search::Index> {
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
