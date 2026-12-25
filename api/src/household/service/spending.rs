//! What a household spent: the summary, and the lines behind it. Derived on
//! every read by `household::summary`; nothing is stored.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow};

use super::household_instance;
use super::transactions::live_txns_in_range;
use crate::access::Actor;
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::household::summary::{self, Basis, GroupBy, LineSpread, Unconverted};
use crate::household::{category, fx, spread};

/// Which spending a summary counts. Each narrows the spending only;
/// `account_id` narrows everything.
#[derive(Clone, Debug, Default)]
pub struct SpendingFilter {
    pub account_id: Option<String>,
    /// A category id, or a group.
    pub category: Option<String>,
    pub merchant_id: Option<String>,
    pub beneficiary_person_id: Option<String>,
    /// An event of this household; an id it doesn't have is refused.
    pub event_id: Option<String>,
}

/// What to summarise: the days `from..=to` (at most two years), and how.
#[derive(Clone, Debug)]
pub struct SummaryInput {
    pub from: String,
    pub to: String,
    pub group_by: GroupBy,
    pub filter: SpendingFilter,
    pub basis: Basis,
}

/// A period's spending, grouped one way.
#[derive(Clone, Debug)]
pub struct SpendingSummary {
    pub from: String,
    pub to: String,
    pub basis: Basis,
    pub totals: summary::Summary,
    /// The name of each of `totals.groups`, in their order.
    pub labels: Vec<String>,
}

/// One line the spending figures count: a [`summary::Line`] that owns its
/// transaction.
#[derive(Clone, Debug)]
pub struct SpendingLine {
    pub txn: db::HouseholdTxn,
    pub date: String,
    pub spread: Option<LineSpread>,
    pub part: Option<usize>,
    pub amount_cents: i64,
    pub kind: Option<db::TxnKind>,
    pub category: Option<String>,
    pub merchant_id: Option<String>,
    pub beneficiary_person_id: Option<String>,
    pub event_id: Option<String>,
    pub business: bool,
    /// Counts in household spending.
    pub spending: bool,
}

/// The lines behind a period's spending.
#[derive(Clone, Debug)]
pub struct SpendingLines {
    pub basis: Basis,
    /// Oldest first, by the day each is counted on.
    pub lines: Vec<SpendingLine>,
    /// Household spending paid in the period that its spread counts outside
    /// it, so is in no line.
    pub spread_out_cents: i64,
    /// Lines left out for want of an exchange rate.
    pub unconverted: Vec<Unconverted>,
}

/// A period's spending, grouped one way, with what the totals don't rest on.
pub async fn summary(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    input: &SummaryInput,
) -> Result<SpendingSummary> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let SummaryInput {
        from,
        to,
        group_by,
        filter,
        basis,
    } = input;
    let (from, to, basis) = (from.as_str(), to.as_str(), *basis);
    let pure_filter = summary::Filter {
        category: checked_category(filter.category.as_deref())?,
        merchant_id: filter.merchant_id.clone(),
        beneficiary_person_id: filter.beneficiary_person_id.clone(),
        event_id: filter.event_id.clone(),
    };
    if let Some(id) = &pure_filter.event_id
        && !instance.household_events.iter().any(|e| &e.id == id)
    {
        return Err(anyhow!("eventId {id:?} is not an event of this household"));
    }
    let txns = report_txns(
        app,
        &instance,
        filter.account_id.as_deref(),
        from,
        to,
        basis,
    )
    .await?;

    let (purchases, rates) = summary_inputs(app, &instance, &txns, from, to).await?;

    let period = summary::Period { from, to, basis };
    let totals = summary::summarize(&txns, &purchases, &rates, *group_by, &pure_filter, &period);

    let labels = group_labels(app, &instance, *group_by, &totals.groups).await?;
    Ok(SpendingSummary {
        from: from.to_string(),
        to: to.to_string(),
        basis,
        totals,
        labels,
    })
}

/// The lines [`summary`] adds up, one by one, from the same pure function.
pub async fn lines(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    from: &str,
    to: &str,
    account_id: Option<&str>,
    basis: Basis,
) -> Result<SpendingLines> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let txns = report_txns(app, &instance, account_id, from, to, basis).await?;
    let (purchases, rates) = summary_inputs(app, &instance, &txns, from, to).await?;
    let period = summary::Period { from, to, basis };
    let result = summary::spending_lines(&txns, &purchases, &rates, &period);
    Ok(SpendingLines {
        basis,
        spread_out_cents: result
            .outside
            .iter()
            .filter(|l| l.is_household_spending())
            .map(|l| -l.cents)
            .sum(),
        lines: result
            .lines
            .into_iter()
            .map(|l| SpendingLine {
                spending: l.is_household_spending(),
                txn: l.txn.clone(),
                date: l.date,
                spread: l.spread,
                part: l.part,
                amount_cents: l.cents,
                kind: l.kind,
                category: l.category,
                merchant_id: l.merchant_id,
                beneficiary_person_id: l.beneficiary_person_id,
                event_id: l.event_id,
                business: l.business,
            })
            .collect(),
        unconverted: result.unconverted,
    })
}

/// What a spending report reads: the transactions dated `from..=to` and,
/// on the spread basis, those dated outside it whose spread reaches into
/// it (`instance_id-spread_end-index`) — oldest first, none superseded.
async fn report_txns(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    account_id: Option<&str>,
    from: &str,
    to: &str,
    basis: Basis,
) -> Result<Vec<db::HouseholdTxn>> {
    let mut txns = live_txns_in_range(app, instance, account_id, from, to).await?;
    if basis == Basis::Paid {
        return Ok(txns);
    }
    let have: HashSet<String> = txns.iter().map(|t| t.id.clone()).collect();
    let reaching_in = app
        .db()
        .list_household_txns_spread_until(&instance.id, from)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none() && !have.contains(&t.id))
        .filter(|t| account_id.is_none_or(|a| t.account_id.as_deref() == Some(a)))
        // The index says where each ends; this is where it starts.
        .filter(|t| spread::bounds(&t.enrichment).is_some_and(|(start, _)| start.as_str() <= to));
    txns.extend(reaching_in);
    txns.sort_by(|a, b| a.posted_key.cmp(&b.posted_key));
    Ok(txns)
}

/// What the summary needs beside the period's transactions: the purchase of
/// every linked refund among them (wherever it is dated) and the AUD/USD
/// rates, oldest first.
async fn summary_inputs(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    txns: &[db::HouseholdTxn],
    from: &str,
    to: &str,
) -> Result<(HashMap<String, db::HouseholdTxn>, Vec<(String, u64)>)> {
    // The purchase of every linked refund, wherever it is dated.
    let mut purchases: HashMap<String, db::HouseholdTxn> = txns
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

/// The category a summary is narrowed to: a category's id, or a group of
/// them, as it is stored. Blank is none.
fn checked_category(raw: Option<&str>) -> Result<Option<String>> {
    let Some(c) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let c = c.to_lowercase();
    let known = match category::canonical(&c) {
        Some(found) => Some(found.id.to_string()),
        None => category::CATEGORIES
            .iter()
            .any(|k| k.id.split('.').next() == Some(c.as_str()))
            .then(|| c.clone()),
    };
    Ok(Some(known.ok_or_else(|| {
        anyhow!("{c:?} is not a category or a category group")
    })?))
}

/// What each group is called, in their order: the name of the merchant,
/// person, account or event its key is the id of, or the category's label.
async fn group_labels(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    group_by: GroupBy,
    groups: &[summary::Group],
) -> Result<Vec<String>> {
    let names: HashMap<String, String> = match group_by {
        GroupBy::Merchant => app
            .db()
            .list_household_merchants_by_instance(&instance.id)
            .await?
            .into_iter()
            .map(|m| (m.id, m.name))
            .collect(),
        GroupBy::Beneficiary => app
            .db()
            .list_household_people_by_instance(&instance.id)
            .await?
            .into_iter()
            .map(|p| (p.id, p.fields.name))
            .collect(),
        GroupBy::Account => app
            .db()
            .list_household_accounts_by_instance(&instance.id)
            .await?
            .into_iter()
            .map(|a| (a.id, a.fields.name))
            .collect(),
        GroupBy::Event => instance
            .household_events
            .iter()
            .map(|e| (e.id.clone(), e.name.clone()))
            .collect(),
        _ => Default::default(),
    };
    let label = |key: &Option<String>| -> String {
        let Some(k) = key else {
            return match group_by {
                GroupBy::Category | GroupBy::CategoryGroup => "Uncategorised",
                GroupBy::Merchant => "No merchant",
                GroupBy::Beneficiary => "The household",
                GroupBy::Event => "No event",
                GroupBy::Account | GroupBy::Month => "",
            }
            .to_string();
        };
        match group_by {
            GroupBy::Category => category::canonical(k)
                .map(|c| format!("{}: {}", c.group_label, c.label))
                .unwrap_or_else(|| k.clone()),
            GroupBy::CategoryGroup => category::CATEGORIES
                .iter()
                .find(|c| c.id.split('.').next() == Some(k.as_str()))
                .map(|c| c.group_label.to_string())
                .unwrap_or_else(|| k.clone()),
            GroupBy::Merchant | GroupBy::Beneficiary | GroupBy::Account | GroupBy::Event => {
                names.get(k).cloned().unwrap_or_else(|| k.clone())
            }
            GroupBy::Month => k.clone(),
        }
    };
    Ok(groups.iter().map(|g| label(&g.key)).collect())
}
