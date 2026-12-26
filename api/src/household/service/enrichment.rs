//! What a transaction means, layered on the bank's facts: proposed by an AI
//! client or confirmed by a person, with a history row for every change.
//!
//! What may overwrite what is `household::enrich`: a proposal never replaces
//! a field a person set or confirmed.

use std::collections::HashSet;

use anyhow::{Result, anyhow};

use super::{household_instance, one};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::household;
use crate::household::enrich;

/// Enrichment values as a caller gives them; one left out is left alone.
#[derive(Clone, Debug, Default)]
pub struct EnrichmentInput {
    pub kind: Option<db::TxnKind>,
    pub category: Option<String>,
    pub merchant_id: Option<String>,
    pub tags: Option<Vec<String>>,
    pub beneficiary_person_id: Option<String>,
    pub essential: Option<bool>,
    pub business: Option<bool>,
    pub event_id: Option<String>,
    pub spread: Option<SpreadInput>,
}

/// The days a payment covers: `from` and `to`, or `months` from its posted
/// date (`backward` when they end on it).
#[derive(Clone, Debug, Default)]
pub struct SpreadInput {
    pub from: Option<String>,
    pub to: Option<String>,
    pub months: Option<i32>,
    pub backward: Option<bool>,
}

/// One transaction's proposed values.
#[derive(Clone, Debug)]
pub struct Proposal {
    pub txn_id: String,
    pub values: EnrichmentInput,
    /// 0 to 100, across the fields given.
    pub confidence: i32,
}

/// One transaction's confirmation: `values` are set as the person's own,
/// `clear` removes fields, and every other field already set is confirmed.
#[derive(Clone, Debug)]
pub struct Confirmation {
    pub txn_id: String,
    pub values: EnrichmentInput,
    pub clear: Vec<enrich::Field>,
}

/// What a change did to one transaction.
#[derive(Clone, Debug)]
pub struct Enriched {
    /// As it is now.
    pub txn: db::HouseholdTxn,
    /// Fields that changed (set, cleared or confirmed).
    pub applied: Vec<enrich::Field>,
    /// Proposed fields left alone because something that outranks the
    /// proposer set them.
    pub skipped: Vec<enrich::Field>,
}

/// Propose values for up to 50 transactions, as an AI client. The whole batch
/// is checked before anything is written. A field a person set or confirmed,
/// or a rule set, is skipped, never overwritten. Any member.
pub async fn propose(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    proposals: &[Proposal],
) -> Result<Vec<Enriched>> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    if let Some(p) = proposals
        .iter()
        .find(|p| !(0..=100).contains(&p.confidence))
    {
        return Err(anyhow!("{}: confidence must be 0 to 100", p.txn_id));
    }
    let items: Vec<(&str, &EnrichmentInput)> = proposals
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
            user_id: Some(user_id),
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

/// Record a person's decision on up to 50 transactions. The whole batch is
/// checked before anything is written. Any member.
pub async fn confirm(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    confirmations: &[Confirmation],
) -> Result<Vec<Enriched>> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let items: Vec<(&str, &EnrichmentInput)> = confirmations
        .iter()
        .map(|c| (c.txn_id.as_str(), &c.values))
        .collect();
    let checked = check_enrichment_batch(app, &instance, &items).await?;
    // Refuse a set-and-clear of the same field before writing anything.
    for ((patch, txn), Confirmation { clear, .. }) in checked.iter().zip(confirmations) {
        enrich::apply_confirmation(&txn.enrichment, patch, clear)
            .map_err(|e| anyhow!("{}: {e}", txn.id))?;
    }
    let write = EnrichmentWrite {
        action: db::EnrichmentAction::Confirm,
        source: db::EnrichmentSource::Human,
        confidence: None,
        user_id: Some(user_id),
    };
    let mut out = Vec::with_capacity(checked.len());
    for ((patch, txn), Confirmation { clear, .. }) in checked.into_iter().zip(confirmations) {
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

/// Every change to one transaction's enrichment, newest first. `NOT_FOUND`
/// for a transaction that's missing or not the caller's.
pub async fn history(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    txn_id: &str,
) -> Result<Vec<db::HouseholdEnrichmentEvent>> {
    let user = who.require_user()?;
    let txn = one(app.db().get_household_txns(&[txn_id]).await?);
    let txn = user.member_record("HouseholdTransaction", txn_id, txn, |t| &t.instance_id)?;
    household_instance(app, &txn.instance_id).await?;
    Ok(app.db().list_household_enrichment_events(&txn.id).await?)
}

/// Validate a batch before anything is written: its size, every patch's own
/// values, every transaction (in this instance, not superseded, named once)
/// and every merchant, person and event it refers to. Returns the patches and the
/// transactions, in the batch's order.
async fn check_enrichment_batch(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    items: &[(&str, &EnrichmentInput)],
) -> Result<Vec<(household::enrich::Patch, db::HouseholdTxn)>> {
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
    let mut seen = HashSet::new();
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

/// The input as `household::enrich` takes it, its spread read one way or the
/// other.
pub(super) fn raw_patch(v: &EnrichmentInput) -> std::result::Result<enrich::RawPatch<'_>, String> {
    Ok(enrich::RawPatch {
        spread: v.spread.as_ref().map(spread_spec).transpose()?,
        kind: v.kind,
        category: v.category.as_deref(),
        merchant_id: v.merchant_id.as_deref(),
        tags: v.tags.as_deref(),
        beneficiary_person_id: v.beneficiary_person_id.as_deref(),
        essential: v.essential,
        business: v.business,
        event_id: v.event_id.as_deref(),
    })
}

fn spread_spec(v: &SpreadInput) -> std::result::Result<db::SpreadSpec, String> {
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
            "a spread is either from and to, or months (with backward if it runs back from the \
             payment)"
                .into(),
        ),
    }
}

/// Every merchant, person and event the patches refer to must be this
/// household's.
pub(super) async fn check_patch_refs(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    patches: &[&enrich::Patch],
) -> Result<()> {
    let wanted = |pick: fn(&enrich::Patch) -> Option<&String>| -> Vec<String> {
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

/// What one enrichment write is, for its history row.
pub(super) struct EnrichmentWrite<'a> {
    pub action: db::EnrichmentAction,
    pub source: db::EnrichmentSource,
    pub confidence: Option<u8>,
    pub user_id: Option<&'a str>,
}

/// The fields a computed change touched, and those it left alone.
pub(super) type FieldChange = (db::TxnEnrichment, Vec<enrich::Field>, Vec<enrich::Field>);

/// Write one transaction's enrichment with its history row, recomputing
/// from a fresh read if another write got in first. Nothing is written
/// (and no history added) when `compute` changes nothing.
pub(super) async fn write_enrichment(
    app: &(impl HasDb + Sync),
    mut txn: db::HouseholdTxn,
    write: &EnrichmentWrite<'_>,
    compute: impl Fn(&db::TxnEnrichment) -> Result<FieldChange>,
) -> Result<Enriched> {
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
                txn = one(app.db().get_household_txns(&[txn.id.as_str()]).await?)
                    .ok_or_else(|| ApiError::not_found("HouseholdTransaction", &txn.id))?;
                continue;
            }
            txn.enrichment = after;
            txn.enrichment_version += 1;
        }
        return Ok(Enriched {
            txn,
            applied,
            skipped,
        });
    }
    Err(ApiError::conflict(
        "The transaction's enrichment kept changing while writing it — try again",
    )
    .into())
}
