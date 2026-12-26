//! Provisional transactions: purchases entered from their receipts before the
//! bank's export has them, and what other operations need to know about the
//! open ones.
//!
//! Nothing here matches one by itself: candidates are only listed, and a
//! person or their AI client picks. The rules are `household::provisional`.

use std::collections::HashMap;

use anyhow::{Result, anyhow};

use super::enrichment::{EnrichmentInput, check_patch_refs, raw_patch};
use super::{checked_confidence, household_instance, instance_account, instance_txn, one};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::household::{enrich, provisional};

/// A provisional transaction and the imported one it could be matched to.
#[derive(Clone, Debug)]
pub struct Suggestion {
    pub provisional: db::HouseholdTxn,
    pub transaction: db::HouseholdTxn,
    pub days_apart: u64,
}

/// A purchase as a caller enters it.
#[derive(Clone, Debug)]
pub struct ProvisionalInput {
    /// Where its bank transaction is expected to turn up, when that's known.
    pub account_id: Option<String>,
    pub date: String,
    /// Signed from the account's side: a purchase is negative.
    pub amount_cents: i64,
    /// Defaults to the account's; required without one.
    pub currency: Option<String>,
    pub description: String,
    /// What it was entered from. Entering the same one again returns the
    /// transaction already there.
    pub source_ref: Option<String>,
}

/// What [`update`] corrects: only what is given changes.
#[derive(Clone, Debug, Default)]
pub struct ProvisionalUpdate {
    /// Moves it to another account. An account can't be taken off.
    pub account_id: Option<String>,
    pub date: Option<String>,
    pub amount_cents: Option<i64>,
    /// Never defaulted: left out, the row keeps its own.
    pub currency: Option<String>,
    pub description: Option<String>,
}

/// What [`create`] did.
#[derive(Clone, Debug)]
pub struct Created {
    /// The new one, or the one already entered from the same source. `None`
    /// when `candidates` stopped it.
    pub transaction: Option<db::HouseholdTxn>,
    pub created: bool,
    /// The same source was entered before.
    pub already_exists: bool,
    /// Imported transactions that could already be this purchase.
    pub candidates: Vec<db::HouseholdTxn>,
}

/// An open provisional transaction and where it stands.
#[derive(Clone, Debug)]
pub struct Waiting {
    pub transaction: db::HouseholdTxn,
    /// Its account's imports have gone well past it.
    pub stale: bool,
    /// Imported transactions that could be its bank side, closest first.
    pub candidates: Vec<db::HouseholdTxn>,
}

/// What [`match_to`] or [`unmatch`] did.
#[derive(Clone, Debug)]
pub struct Matched {
    /// The imported transaction, as it is now.
    pub transaction: db::HouseholdTxn,
    /// The provisional one, as it is now.
    pub provisional: db::HouseholdTxn,
    /// `false` when they were already matched: nothing was written.
    pub changed: bool,
    /// Fields the imported one took (on an unmatch: put back).
    pub taken: Vec<enrich::Field>,
    /// Fields it kept its own value for, because a person set or confirmed it.
    pub kept: Vec<enrich::Field>,
    /// The split was scaled to the imported amount.
    pub splits_scaled: bool,
    /// The split couldn't be scaled, and was left behind.
    pub splits_dropped: bool,
    /// Receipts that changed hands.
    pub receipts_moved: usize,
}

/// Every open provisional transaction, oldest first, each with whether it is
/// stale and what it could be matched to.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<Waiting>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let waiting = waiting(app, &instance, None).await?;
    let open: Vec<db::HouseholdTxn> = waiting.iter().map(|(t, _)| t.clone()).collect();
    let bank = bank_txns_near(app, &instance.id, &open).await?;
    Ok(waiting
        .into_iter()
        .map(|(t, stale)| Waiting {
            candidates: provisional::candidates(&t, &bank)
                .into_iter()
                .map(|i| bank[i].clone())
                .collect(),
            transaction: t,
            stale,
        })
        .collect())
}

/// Enter a purchase before the bank's export has it. `enrichment` is applied as
/// a proposal, and needs a `confidence`. When imported transactions could
/// already be this purchase nothing is created, unless `create_anyway`; the
/// same `source_ref` again answers with the one already there. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: &ProvisionalInput,
    enrichment: Option<&EnrichmentInput>,
    confidence: Option<i32>,
    create_anyway: bool,
) -> Result<Created> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let account = match &input.account_id {
        Some(a) => Some(instance_account(app, &instance.id, a).await?),
        None => None,
    };
    let mut txn = provisional::build(
        &crate::dynamodb::new_id(),
        &instance.id,
        account.as_ref(),
        &provisional::RawProvisional {
            date: &input.date,
            amount_cents: input.amount_cents,
            currency: input.currency.as_deref(),
            description: &input.description,
            source_ref: input.source_ref.as_deref(),
        },
        Some(user_id),
        crate::clock::now_sec(),
        &finance::today_utc(),
    )
    .map_err(|e| anyhow!(e))?;

    // What it means, as its creator proposes — checked before anything is
    // written, and part of the row from the start (no history row: it was
    // born that way, like a rule's values at import).
    if let Some(values) = enrichment {
        let confidence = match confidence {
            Some(c) => checked_confidence(c)?,
            None => return Err(anyhow!("confidence is required with enrichment")),
        };
        let mut patch = raw_patch(values)
            .and_then(|raw| enrich::validate_patch(&raw))
            .map_err(|e| anyhow!(e))?;
        patch
            .resolve_spread(&txn.posted_date)
            .map_err(|e| anyhow!(e))?;
        check_patch_refs(app, &instance, &[&patch]).await?;
        txn.enrichment = enrich::apply_proposal(&txn.enrichment, &patch, confidence).enrichment;
    }

    let existing = |t: db::HouseholdTxn| Created {
        transaction: Some(t),
        created: false,
        already_exists: true,
        candidates: Vec::new(),
    };
    let key = txn.key_id();
    if let Some(t) = reserved(app, &instance, &key).await? {
        return Ok(existing(t));
    }
    let bank = bank_txns_near(app, &instance.id, std::slice::from_ref(&txn)).await?;
    let candidates: Vec<db::HouseholdTxn> = provisional::candidates(&txn, &bank)
        .into_iter()
        .map(|i| bank[i].clone())
        .collect();
    if !candidates.is_empty() && !create_anyway {
        return Ok(Created {
            transaction: None,
            created: false,
            already_exists: false,
            candidates,
        });
    }
    if !app
        .db()
        .insert_household_txns(std::slice::from_ref(&txn))
        .await?
    {
        // Somebody entered the same source a moment ago.
        return match reserved(app, &instance, &key).await? {
            Some(t) => Ok(existing(t)),
            None => Err(conflict()),
        };
    }
    Ok(Created {
        transaction: Some(txn),
        created: true,
        already_exists: false,
        candidates,
    })
}

/// Give up on one. Its receipts stay with it; nothing is deleted, and there is
/// no un-void. Any member.
pub async fn void(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    reason: Option<&str>,
) -> Result<db::HouseholdTxn> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let reason = provisional::validate_void_reason(reason).map_err(|e| anyhow!(e))?;
    let txn = manual_txn(app, &instance, txn_id).await?;
    let m = txn.manual.as_ref().expect("checked manual");
    if m.voided_at.is_some() {
        return Ok(txn);
    }
    if let Some(bank) = &m.matched_txn_id {
        return Err(anyhow!(
            "provisional transaction {txn_id} was matched to {bank}: unmatch it first"
        ));
    }
    if !app
        .db()
        .void_household_provisional(&txn.id, crate::clock::now_sec(), reason.as_deref())
        .await?
    {
        return Err(conflict());
    }
    manual_txn(app, &instance, txn_id).await
}

/// Correct an open provisional transaction in place — a wrong currency, amount,
/// date, description or account — instead of voiding it and entering it again
/// (a void is permanent and keeps the source reference, so the purchase
/// couldn't be re-entered under it). Refused for an imported, matched or voided one.
/// The row's enrichment values, receipts and identity are untouched; one
/// versioned write also appends an `Edit` history row. Any member.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    input: &ProvisionalUpdate,
) -> Result<db::HouseholdTxn> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let changes = provisional::ProvisionalEdit {
        date: input.date.as_deref(),
        amount_cents: input.amount_cents,
        currency: input.currency.as_deref(),
        description: input.description.as_deref(),
    };
    if changes.is_empty() && input.account_id.is_none() {
        return Err(anyhow!(
            "nothing to change: give a date, amountCents, currency, description or accountId"
        ));
    }
    for _ in 0..3 {
        let current = manual_txn(app, &instance, txn_id).await?;
        let account_id = match &input.account_id {
            Some(a) => Some(a.clone()),
            None => current.account_id.clone(),
        };
        let account = match &account_id {
            Some(a) => Some(instance_account(app, &instance.id, a).await?),
            None => None,
        };
        let (next, changed) =
            provisional::edit(&current, account.as_ref(), &changes, &finance::today_utc())
                .map_err(|e| anyhow!(e))?;
        let same = next.posted_date == current.posted_date
            && next.amount_cents == current.amount_cents
            && next.currency == current.currency
            && next.raw_description == current.raw_description
            && next.account_id == current.account_id;
        if same {
            return Ok(current);
        }
        let write = db::ProvisionalEditWrite {
            expected_version: current.enrichment_version,
            event: db::HouseholdEnrichmentEvent {
                id: crate::dynamodb::new_id(),
                instance_id: instance.id.clone(),
                txn_id: current.id.clone(),
                created_at: crate::clock::now_sec(),
                actor_user_id: Some(user_id.to_string()),
                action: db::EnrichmentAction::Edit,
                source: db::EnrichmentSource::Llm,
                confidence: None,
                fields: changed.iter().map(|f| f.as_str().to_string()).collect(),
                after: next.enrichment.clone(),
            },
            txn: next,
        };
        if app.db().update_household_provisional(&write).await? {
            return manual_txn(app, &instance, txn_id).await;
        }
    }
    Err(conflict())
}

/// Match a provisional transaction to the imported one that is its bank side.
/// The imported one stays and takes the other's values, except over anything a
/// person set or confirmed ([`provisional::merge`]), and its receipts; the
/// provisional one is superseded. One write, so a pair never half-matches. A
/// different amount only with `allow_amount_difference`. Any member.
pub async fn match_to(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    provisional_txn_id: &str,
    txn_id: &str,
    confidence: i32,
    allow_amount_difference: bool,
) -> Result<Matched> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let confidence = checked_confidence(confidence)?;
    for _ in 0..3 {
        let prov = manual_txn(app, &instance, provisional_txn_id).await?;
        let bank = instance_txn(app, &instance, txn_id).await?;
        let already = prov
            .manual
            .as_ref()
            .and_then(|m| m.matched_txn_id.as_deref())
            == Some(bank.id.as_str());
        if already {
            return Ok(Matched {
                transaction: bank,
                provisional: prov,
                changed: false,
                taken: Vec::new(),
                kept: Vec::new(),
                splits_scaled: false,
                splits_dropped: false,
                receipts_moved: 0,
            });
        }
        provisional::check_pair(&prov, &bank, allow_amount_difference).map_err(|e| anyhow!(e))?;
        let receipts = app.db().list_household_receipts_by_txn(&prov.id).await?;
        let there = app.db().list_household_receipts_by_txn(&bank.id).await?;
        if attached(&receipts) + attached(&there) > db::MAX_HOUSEHOLD_RECEIPTS {
            return Err(anyhow!(
                "together they have more than {} receipts: remove one first",
                db::MAX_HOUSEHOLD_RECEIPTS
            ));
        }
        let merged = provisional::merge(&prov, &bank, confidence);
        let now = crate::clock::now_sec();
        let write = db::ProvisionalMatchWrite {
            bank: db::TxnEnrichmentWrite {
                txn_id: bank.id.clone(),
                expected_version: bank.enrichment_version,
                enrichment: merged.enrichment.clone(),
                event: db::HouseholdEnrichmentEvent {
                    id: crate::dynamodb::new_id(),
                    instance_id: instance.id.clone(),
                    txn_id: bank.id.clone(),
                    created_at: now,
                    actor_user_id: Some(user_id.to_string()),
                    action: db::EnrichmentAction::Match,
                    source: db::EnrichmentSource::Llm,
                    confidence: Some(confidence),
                    fields: merged
                        .taken
                        .iter()
                        .map(|f| f.as_str().to_string())
                        .collect(),
                    after: merged.enrichment.clone(),
                },
            },
            matched: Some(db::ProvisionalMatch {
                provisional_txn_id: prov.id.clone(),
                confidence,
                matched_at: now,
                matched_by_user_id: Some(user_id.to_string()),
                before: bank.enrichment.clone(),
            }),
            provisional_txn_id: prov.id.clone(),
            provisional_posted_key: prov.posted_key.clone(),
            at: now,
            receipt_ids: receipts.iter().map(|r| r.id.clone()).collect(),
        };
        if !app.db().match_household_provisional(&write).await? {
            continue;
        }
        return Ok(Matched {
            transaction: instance_txn(app, &instance, txn_id).await?,
            provisional: instance_txn(app, &instance, provisional_txn_id).await?,
            changed: true,
            taken: merged.taken,
            kept: merged.kept,
            splits_scaled: merged.splits_scaled,
            splits_dropped: merged.splits_dropped,
            receipts_moved: attached(&receipts),
        });
    }
    Err(conflict())
}

/// Undo a match: a person's decision that the two aren't the same purchase
/// after all. The imported transaction's enrichment goes back to what it was before the match (anything set on
/// it since is lost with it — the provisional one still has its own
/// values), the provisional one is open again, and the receipts that came
/// with it return to it. Any member.
pub async fn unmatch(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    provisional_txn_id: &str,
) -> Result<Matched> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    for _ in 0..3 {
        let prov = manual_txn(app, &instance, provisional_txn_id).await?;
        let Some(bank_id) = prov.manual.as_ref().and_then(|m| m.matched_txn_id.clone()) else {
            return Err(anyhow!(
                "provisional transaction {provisional_txn_id} isn't matched to anything"
            ));
        };
        let bank = instance_txn(app, &instance, &bank_id).await?;
        let Some(record) = bank
            .matched
            .as_ref()
            .filter(|m| m.provisional_txn_id == prov.id)
        else {
            return Err(conflict());
        };
        let e = &bank.enrichment;
        if e.transfer_txn_id.is_some()
            || e.refund_of_txn_id.is_some()
            || !e.refunded_by_txn_ids.is_empty()
        {
            return Err(anyhow!(
                "transaction {bank_id} has been linked to another since the match: unlink it first"
            ));
        }
        let mut restored = record.before.clone();
        restored.follow_up = e.follow_up.clone();
        let changed: Vec<enrich::Field> = enrich::Field::ALL
            .into_iter()
            .filter(|f| {
                let mut a = db::TxnEnrichment::default();
                let mut b = db::TxnEnrichment::default();
                provisional::copy_field(&mut a, e, *f);
                provisional::copy_field(&mut b, &restored, *f);
                a != b
            })
            .collect();
        let now = crate::clock::now_sec();
        let mut receipts = app.db().list_household_receipts_by_txn(&bank.id).await?;
        receipts.retain(|r| r.origin_txn_id.as_deref() == Some(prov.id.as_str()));
        let write = db::ProvisionalMatchWrite {
            bank: db::TxnEnrichmentWrite {
                txn_id: bank.id.clone(),
                expected_version: bank.enrichment_version,
                enrichment: restored.clone(),
                event: db::HouseholdEnrichmentEvent {
                    id: crate::dynamodb::new_id(),
                    instance_id: instance.id.clone(),
                    txn_id: bank.id.clone(),
                    created_at: now,
                    actor_user_id: Some(user_id.to_string()),
                    action: db::EnrichmentAction::Unmatch,
                    source: db::EnrichmentSource::Human,
                    confidence: None,
                    fields: changed.iter().map(|f| f.as_str().to_string()).collect(),
                    after: restored,
                },
            },
            matched: None,
            provisional_txn_id: prov.id.clone(),
            provisional_posted_key: prov.posted_key.clone(),
            at: now,
            receipt_ids: receipts.iter().map(|r| r.id.clone()).collect(),
        };
        if !app.db().unmatch_household_provisional(&write).await? {
            continue;
        }
        return Ok(Matched {
            transaction: instance_txn(app, &instance, &bank_id).await?,
            provisional: instance_txn(app, &instance, provisional_txn_id).await?,
            changed: true,
            taken: changed,
            kept: Vec::new(),
            splits_scaled: false,
            splits_dropped: false,
            receipts_moved: attached(&receipts),
        });
    }
    Err(conflict())
}

/// The instance's open provisional transactions, every account's or one's.
/// The index is eventually consistent, so each is checked again.
pub(super) async fn open_provisionals(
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
pub(super) async fn waiting(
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

/// How many of these haven't been removed. A removed one moves with the others,
/// but nobody sees it.
fn attached(receipts: &[db::HouseholdReceipt]) -> usize {
    receipts.iter().filter(|r| r.removed_at.is_none()).count()
}

fn conflict() -> anyhow::Error {
    ApiError::conflict("The transactions changed while matching them — try again").into()
}

/// The transaction a manual reservation key points at, if it is taken.
async fn reserved(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    key: &str,
) -> Result<Option<db::HouseholdTxn>> {
    let Some(txn_id) =
        one(app.db().get_household_import_keys(&[key]).await?).and_then(|k| k.txn_id)
    else {
        return Ok(None);
    };
    Ok(Some(instance_txn(app, instance, &txn_id).await?))
}

/// A manual transaction of the instance, `NOT_FOUND` otherwise.
async fn manual_txn(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    id: &str,
) -> Result<db::HouseholdTxn> {
    let txn = instance_txn(app, instance, id).await?;
    if txn.manual.is_none() {
        return Err(anyhow!(
            "{id} is an imported transaction, not a provisional one"
        ));
    }
    Ok(txn)
}

/// Imported transactions dated within the match window of any of `open`.
async fn bank_txns_near(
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
