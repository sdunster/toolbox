//! What still waits for a person: transactions with no kind or a doubtful
//! value, and those someone flagged to be asked about.

use std::collections::HashSet;

use anyhow::{Result, anyhow};

use super::{household_instance, instance_account, one, provisional};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::household::enrich::{self, ReviewReason};

/// The review queue.
#[derive(Clone, Debug)]
pub struct ReviewQueue {
    /// How many transactions need review in all; `items` holds the oldest
    /// of them.
    pub total: i32,
    pub items: Vec<(db::HouseholdTxn, ReviewReason)>,
    /// Open import conflicts, which also need a person.
    pub open_conflicts: i32,
    /// Transactions flagged for follow-up.
    pub follow_ups: i32,
    /// Provisional transactions still waiting for their bank transaction.
    pub provisional: i32,
    /// Those of them whose account's imports have gone well past them.
    pub stale_provisional: i32,
}

/// The most [`queue`] returns in one call.
const MAX_REVIEW_LIMIT: i32 = 200;

/// Transactions with no kind, or with an unconfirmed field proposed below
/// `below_confidence`, oldest first and at most `limit`: every account's or
/// one's. Open provisional ones are among them.
pub async fn queue(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    account_id: Option<&str>,
    below_confidence: i32,
    limit: i32,
) -> Result<ReviewQueue> {
    who.require_member(instance_id)?;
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
    let waiting = provisional::waiting(app, &instance, account_id).await?;
    if account_id.is_some() {
        // A provisional transaction is in no account's index.
        txns.extend(waiting.iter().map(|(t, _)| t.clone()));
        txns.sort_by(|a, b| a.posted_key.cmp(&b.posted_key));
    }
    let provisional_count = waiting.len() as i32;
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
            items.push((t, reason));
        }
    }
    let open_conflicts = app
        .db()
        .list_household_conflicts_by_instance(&instance.id)
        .await?
        .iter()
        .filter(|c| c.resolution.is_none() && account_id.is_none_or(|a| c.account_id == a))
        .count() as i32;
    Ok(ReviewQueue {
        total,
        items,
        open_conflicts,
        follow_ups,
        provisional: provisional_count,
        stale_provisional,
    })
}

/// Every transaction with a value nobody has confirmed yet, oldest first. Read
/// whole, like the reports.
pub async fn unconfirmed(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<db::HouseholdTxn>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    Ok(app
        .db()
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none())
        .filter(|t| enrich::has_unconfirmed(&t.enrichment))
        .collect())
}

/// The transactions flagged for follow-up, oldest first.
pub async fn follow_ups(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<db::HouseholdTxn>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    Ok(app
        .db()
        .list_household_txns_by_instance(&instance.id, None, None)
        .await?
        .into_iter()
        .filter(|t| t.superseded_at.is_none() && t.enrichment.follow_up.is_some())
        .collect())
}

/// Flag up to 50 transactions for follow-up (`flag`, with an optional `note`),
/// or take the flag off. The whole list is checked before anything is written,
/// then each is its own versioned write with a history row. One already as
/// asked is left alone. Any member.
pub async fn set_follow_up(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_ids: &[String],
    flag: bool,
    note: Option<&str>,
) -> Result<Vec<db::HouseholdTxn>> {
    let user_id = who.require_member(instance_id)?;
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
    let mut seen = HashSet::new();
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
    let mut out = Vec::with_capacity(txns.len());
    for txn in txns {
        out.push(write_follow_up(app, txn, flag, note.clone(), Some(user_id)).await?);
    }
    Ok(out)
}

/// One transaction's follow-up write, recomputed from a fresh read if
/// another write got in first.
async fn write_follow_up(
    app: &(impl HasDb + Sync),
    mut txn: db::HouseholdTxn,
    flag: bool,
    note: Option<String>,
    user_id: Option<&str>,
) -> Result<db::HouseholdTxn> {
    for _ in 0..3 {
        let now = crate::clock::now_sec();
        let after = if flag {
            enrich::flag_follow_up(&txn.enrichment, note.clone(), now, user_id)
        } else {
            enrich::clear_follow_up(&txn.enrichment)
        };
        let Some(after) = after else {
            return Ok(txn);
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
            return Ok(txn);
        }
        txn = one(app.db().get_household_txns(&[txn.id.as_str()]).await?)
            .ok_or_else(|| ApiError::not_found("HouseholdTransaction", &txn.id))?;
    }
    Err(ApiError::conflict("The transaction kept changing while writing it — try again").into())
}
