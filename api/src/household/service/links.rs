//! What ties a transaction to others and divides it up: transfers, refunds,
//! splits, finance records, and what a foreign amount came to in AUD.
//!
//! Each is a proposal, like an enrichment value, that a person confirms with
//! the rest of the transaction; only [`unlink`] is a person's own decision.
//! Both sides of a link are written in one transaction.

use std::collections::HashMap;

use anyhow::{Result, anyhow};

use super::enrichment::{
    Enriched, EnrichmentInput, EnrichmentWrite, check_patch_refs, raw_patch, write_enrichment,
};
use super::transactions::live_txns_in_range;
use super::{checked_confidence, household_instance, instance_txn, one};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance::service::{expenses, invoices};
use crate::household::{enrich, links};

/// Which link [`unlink`] removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// Between the two sides of a transfer.
    Transfer,
    /// From a refund to its purchase.
    Refund,
}

/// What a link or unlink did.
#[derive(Clone, Debug)]
pub struct Linked {
    /// The transactions involved, as they are now: the one named first, then
    /// the other.
    pub txns: Vec<db::HouseholdTxn>,
    /// `false` when they were already like that and nothing was written.
    pub changed: bool,
}

/// One part of a split.
#[derive(Clone, Debug)]
pub struct SplitInput {
    /// Signed like the transaction's amount.
    pub amount_cents: i64,
    pub note: Option<String>,
    /// What differs from the transaction's own values.
    pub values: EnrichmentInput,
}

/// A pair that looks like one transfer between two accounts.
#[derive(Clone, Debug)]
pub struct TransferSuggestion {
    /// The money-out side.
    pub from: db::HouseholdTxn,
    /// The money-in side.
    pub to: db::HouseholdTxn,
    pub days_apart: i64,
    /// A reference both descriptions carry.
    pub shared_reference: Option<String>,
    /// How many other transactions either side could equally pair with.
    pub alternatives: u32,
}

/// The first of the pairs found, and how many there are in all.
#[derive(Clone, Debug)]
pub struct TransferSuggestions {
    pub total: usize,
    pub suggestions: Vec<TransferSuggestion>,
}

/// The most [`transfer_suggestions`] returns in one call.
const MAX_SUGGESTION_LIMIT: i32 = 200;

/// Link the two sides of one transfer between two of the household's accounts:
/// each names the other and both become transfers. Any member.
pub async fn transfer(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    other_txn_id: &str,
    confidence: i32,
) -> Result<Linked> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Llm,
        confidence: Some(confidence),
        user_id: Some(user_id),
    };
    for _ in 0..3 {
        let a = instance_txn(app, &instance, txn_id).await?;
        let b = instance_txn(app, &instance, other_txn_id).await?;
        let sides = match links::link_transfer(&a, &b, confidence).map_err(|e| anyhow!(e))? {
            Some((ca, cb)) => vec![(a, Some(ca)), (b, Some(cb))],
            None => vec![(a, None), (b, None)],
        };
        if let Some(done) = commit_link(app, &write, sides).await? {
            return Ok(done);
        }
    }
    Err(link_kept_changing())
}

/// Link a refund to the purchase it gives money back for. Any member.
pub async fn refund(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    refund_txn_id: &str,
    purchase_txn_id: &str,
    confidence: i32,
) -> Result<Linked> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Propose,
        source: db::EnrichmentSource::Llm,
        confidence: Some(confidence),
        user_id: Some(user_id),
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
        let sides = match links::link_refund(&refund, &purchase, already, confidence)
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

/// Remove a link: a person's decision that it is wrong. Both sides are cleared
/// together; kinds and categories stay as they are. Any member.
pub async fn unlink(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    link: LinkKind,
) -> Result<Linked> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Confirm,
        source: db::EnrichmentSource::Human,
        confidence: None,
        user_id: Some(user_id),
    };
    for _ in 0..3 {
        let txn = instance_txn(app, &instance, txn_id).await?;
        let other_id = match link {
            LinkKind::Transfer => txn.enrichment.transfer_txn_id.clone(),
            LinkKind::Refund => {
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
            Some(id) => one(app.db().get_household_txns(&[id.as_str()]).await?)
                .filter(|t| t.instance_id == instance.id),
            None => None,
        };
        let unlinked = match link {
            LinkKind::Transfer => links::unlink_transfer(&txn, other.as_ref()),
            LinkKind::Refund => links::unlink_refund(&txn, other.as_ref()),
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

/// Divide one transaction into parts that add up to it exactly. A confirmed
/// split is left alone. Any member.
pub async fn split(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    parts: &[SplitInput],
    confidence: i32,
) -> Result<Enriched> {
    let user_id = who.require_member(instance_id)?;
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
        user_id: Some(user_id),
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

/// Point one transaction at the invoice it paid or the expense it was, in a
/// finance instance the caller must also belong to. Any other record is the
/// same `NOT_FOUND` as one that doesn't exist. Only the ids are stored, and
/// nothing changes in the finance instance. A proposal; any member.
pub async fn link_finance_record(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    kind: db::FinanceLinkKind,
    record_id: &str,
    confidence: i32,
) -> Result<Enriched> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    let txn = instance_txn(app, &instance, txn_id).await?;
    if txn.superseded_at.is_some() {
        return Err(anyhow!(
            "transaction {txn_id} was superseded and can't be enriched"
        ));
    }
    let type_name = match kind {
        db::FinanceLinkKind::InvoicePayment => "Invoice",
        db::FinanceLinkKind::Expense => "Expense",
    };
    links::check_finance_link(&txn, kind).map_err(|e| anyhow!(e))?;
    let not_found = || ApiError::not_found(type_name, record_id);
    let finance_instance_id = match kind {
        db::FinanceLinkKind::InvoicePayment => {
            let invoice = invoices::get(app, *who, record_id)
                .await?
                .ok_or_else(not_found)?;
            if invoice.status != db::InvoiceStatus::Finalized {
                return Err(anyhow!("Only a finalized invoice takes payments"));
            }
            invoice.instance_id
        }
        db::FinanceLinkKind::Expense => {
            let expense = expenses::get(app, *who, record_id)
                .await?
                .ok_or_else(not_found)?;
            expense.instance_id
        }
    };
    let is_finance = one(app
        .db()
        .get_instances(&[finance_instance_id.as_str()])
        .await?)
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
        user_id: Some(user_id),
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

/// Record what one transaction in another currency came to in AUD, exactly. A
/// confirmed amount is left alone. Any member.
pub async fn set_aud_amount(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    aud_cents: i64,
    confidence: i32,
) -> Result<Enriched> {
    let user_id = who.require_member(instance_id)?;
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
        user_id: Some(user_id),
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

/// Pairs dated `from..=to` that look like one transfer, for someone to accept
/// with [`transfer`]. Links nothing.
pub async fn transfer_suggestions(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    from: &str,
    to: &str,
    max_days_apart: i32,
    limit: i32,
) -> Result<TransferSuggestions> {
    who.require_member(instance_id)?;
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
    let total = found.len();
    let by_id: HashMap<&str, &db::HouseholdTxn> = txns.iter().map(|t| (t.id.as_str(), t)).collect();
    let suggestions = found
        .into_iter()
        .take(limit as usize)
        .map(|s| TransferSuggestion {
            from: by_id[s.from_txn_id.as_str()].clone(),
            to: by_id[s.to_txn_id.as_str()].clone(),
            days_apart: s.days_apart,
            shared_reference: s.shared_reference,
            alternatives: s.alternatives,
        })
        .collect();
    Ok(TransferSuggestions { total, suggestions })
}

/// Write every changed side of a link in one transaction, each with its
/// history row. `None` when one of them moved on since it was read (the
/// caller re-reads and tries again); otherwise the transactions as they
/// are now, and whether anything was written.
async fn commit_link(
    app: &(impl HasDb + Sync),
    write: &EnrichmentWrite<'_>,
    sides: Vec<(db::HouseholdTxn, Option<links::Change>)>,
) -> Result<Option<Linked>> {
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
    Ok(Some(Linked {
        txns: sides
            .into_iter()
            .map(|(mut txn, change)| {
                if let Some(c) = change.filter(|c| !c.applied.is_empty()) {
                    txn.enrichment = c.enrichment;
                    txn.enrichment_version += 1;
                }
                txn
            })
            .collect(),
        changed,
    }))
}

fn link_kept_changing() -> anyhow::Error {
    ApiError::conflict("The transactions kept changing while linking them — try again").into()
}
