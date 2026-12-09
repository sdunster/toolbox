//! Resolver bodies for provisional household transactions — see CLAUDE.md's
//! "Provisional transactions" entry and `household::provisional` for the
//! rules. `query.rs`/`mutations.rs` hold only thin wrappers.

use anyhow::{Result, anyhow};
use async_graphql::{Context, ID, InputObject, SimpleObject};

use crate::app::{App, HasDb};
use crate::db::{self, Handler as _};
use crate::finance;
use crate::household::{enrich, provisional};

use super::error::ApiError;
use super::household::{
    self as hh, HouseholdEnrichmentField, HouseholdEnrichmentInput, HouseholdTransaction,
};

/// A purchase entered from its receipt.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdProvisionalInput {
    /// The account it was paid from — where its bank transaction is
    /// expected to turn up. Leave it out when that isn't known: candidates
    /// are then looked for in every account, and matching it to its bank
    /// transaction settles the account.
    pub account_id: Option<ID>,
    /// `YYYY-MM-DD`, the day of the purchase.
    pub date: String,
    /// Signed from the account's side: a purchase is negative, a refund
    /// positive.
    pub amount_cents: i64,
    /// Defaults to the account's currency; required without `accountId`.
    pub currency: Option<String>,
    /// What it was, in a few words — usually the merchant as the receipt
    /// names it (at most 200 characters).
    pub description: String,
    /// What it was entered from (an email's Message-ID, a receipt or order
    /// number; at most 300 characters). Entering the same one again
    /// returns the transaction already there.
    pub source_ref: Option<String>,
}

/// What `updateHouseholdProvisionalTransaction` corrects: only what is
/// passed changes. The `sourceRef` can't — it is the idempotency key the
/// row was entered under.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdProvisionalUpdateInput {
    /// Move it to another account. An account can't be taken off.
    pub account_id: Option<ID>,
    /// `YYYY-MM-DD`.
    pub date: Option<String>,
    /// Signed from the account's side: a purchase is negative.
    pub amount_cents: Option<i64>,
    /// ISO code. Never defaulted: an edit that names none keeps the
    /// row's own, even when the account changes.
    pub currency: Option<String>,
    pub description: Option<String>,
}

/// `createHouseholdProvisionalTransaction`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalCreateResult {
    /// The provisional transaction — new, or the one already entered from
    /// the same `sourceRef`. `null` when nothing was created because
    /// `candidates` were found.
    pub transaction: Option<HouseholdTransaction>,
    pub created: bool,
    /// The same `sourceRef` was entered before; `transaction` is that one
    /// (which may since have been matched or voided).
    pub already_exists: bool,
    /// Imported transactions that could already be this purchase (the
    /// same amount, within a week). When there are any and `createAnyway`
    /// wasn't passed, nothing is created: attach the receipt to the right
    /// one instead.
    pub candidates: Vec<HouseholdTransaction>,
}

/// An open provisional transaction and where it stands.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalItem {
    pub transaction: HouseholdTransaction,
    /// Its account's imports have gone a week or more past it and it is
    /// still unmatched: its bank transaction is probably there under
    /// another amount or date (and counted twice), or it never reached
    /// the account. Without an account: every open account in its currency
    /// has been imported that far.
    pub stale: bool,
    /// Imported transactions that could be its bank side — the same
    /// amount, within a week — closest first.
    pub candidates: Vec<HouseholdTransaction>,
}

/// A provisional transaction and the imported one it could be matched to.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalSuggestion {
    pub provisional: HouseholdTransaction,
    pub transaction: HouseholdTransaction,
    pub days_apart: i32,
}

/// `matchHouseholdProvisionalTransaction`/`unmatch…`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalMatchResult {
    /// The imported transaction, as it is now.
    pub transaction: HouseholdTransaction,
    /// The provisional one, as it is now.
    pub provisional: HouseholdTransaction,
    /// `false` when they were already matched (or unmatched): nothing was
    /// written.
    pub changed: bool,
    /// Fields the imported transaction took from the provisional one (on
    /// an unmatch: fields put back as they were).
    pub taken: Vec<HouseholdEnrichmentField>,
    /// Fields the provisional one had that the imported one kept its own
    /// value for, because a person set or confirmed it.
    pub kept: Vec<HouseholdEnrichmentField>,
    /// The amounts differ, so the split was scaled to the imported amount.
    pub splits_scaled: bool,
    /// The split couldn't be scaled (a part would round to nothing) and
    /// was left behind.
    pub splits_dropped: bool,
    /// Receipts that changed hands.
    pub receipts_moved: i32,
}

fn conflict() -> anyhow::Error {
    ApiError::conflict("The transactions changed while matching them — try again").into()
}

/// The day each account's completed imports reach.
async fn covered_through<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<std::collections::HashMap<String, String>> {
    let mut out: std::collections::HashMap<String, String> = std::collections::HashMap::new();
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

/// The instance's open provisional transactions (every account's or
/// one's), each with whether it is stale.
pub(super) async fn waiting<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    account_id: Option<&str>,
) -> Result<Vec<(db::HouseholdTxn, bool)>> {
    let open = hh::open_provisionals(app, &instance.id, account_id).await?;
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

/// Imported transactions dated within the match window of any of `open`.
async fn bank_txns_near<A: App + HasDb>(
    app: &A,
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

/// `householdProvisionalTransactions`: every open one, oldest first.
pub async fn list<A: App + HasDb>(
    app: &A,
    instance_id: &str,
) -> Result<Vec<HouseholdProvisionalItem>> {
    let instance = hh::household_instance(app, instance_id).await?;
    let waiting = waiting(app, &instance, None).await?;
    let open: Vec<db::HouseholdTxn> = waiting.iter().map(|(t, _)| t.clone()).collect();
    let bank = bank_txns_near(app, &instance.id, &open).await?;
    Ok(waiting
        .into_iter()
        .map(|(t, stale)| HouseholdProvisionalItem {
            candidates: provisional::candidates(&t, &bank)
                .into_iter()
                .map(|i| bank[i].clone().into())
                .collect(),
            transaction: t.into(),
            stale,
        })
        .collect())
}

/// What `importHouseholdStatement` reports: pairs whose imported side is in
/// `account`.
pub(super) async fn suggestions_for_account<A: App + HasDb>(
    app: &A,
    account: &db::HouseholdAccount,
) -> Result<Vec<HouseholdProvisionalSuggestion>> {
    let open = hh::open_provisionals(app, &account.instance_id, None).await?;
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
        .map(|(p, b)| HouseholdProvisionalSuggestion {
            days_apart: finance::report::days_between(&open[p].posted_date, &bank[b].posted_date)
                .unsigned_abs() as i32,
            provisional: open[p].clone().into(),
            transaction: bank[b].clone().into(),
        })
        .collect())
}

/// The transaction a manual reservation key points at, if it is taken.
async fn reserved<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    key: &str,
) -> Result<Option<db::HouseholdTxn>> {
    let Some(txn_id) = app
        .db()
        .get_household_import_keys(&[key])
        .await?
        .into_iter()
        .next()
        .flatten()
        .and_then(|k| k.txn_id)
    else {
        return Ok(None);
    };
    Ok(Some(hh::instance_txn(app, instance, &txn_id).await?))
}

/// `createHouseholdProvisionalTransaction`.
pub async fn create<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    input: &HouseholdProvisionalInput,
    enrichment: Option<&HouseholdEnrichmentInput>,
    confidence: Option<i32>,
    create_anyway: bool,
) -> Result<HouseholdProvisionalCreateResult> {
    let instance = hh::household_instance(app, instance_id).await?;
    let account = match &input.account_id {
        Some(a) => Some(hh::instance_account(app, &instance.id, a.as_str()).await?),
        None => None,
    };
    let user_id = hh::caller_user_id(ctx);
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
        user_id,
        crate::clock::now_sec(),
        &finance::today_utc(),
    )
    .map_err(|e| anyhow!(e))?;

    // What it means, as its creator proposes — checked before anything is
    // written, and part of the row from the start (no history row: it was
    // born that way, like a rule's values at import).
    if let Some(values) = enrichment {
        let confidence = match confidence {
            Some(c) => hh::checked_confidence(c)?,
            None => return Err(anyhow!("confidence is required with enrichment")),
        };
        let mut patch = hh::raw_patch(values)
            .and_then(|raw| enrich::validate_patch(&raw))
            .map_err(|e| anyhow!(e))?;
        patch
            .resolve_spread(&txn.posted_date)
            .map_err(|e| anyhow!(e))?;
        hh::check_patch_refs(app, &instance, &[&patch]).await?;
        txn.enrichment = enrich::apply_proposal(&txn.enrichment, &patch, confidence).enrichment;
    }

    let existing = |t: db::HouseholdTxn| HouseholdProvisionalCreateResult {
        transaction: Some(t.into()),
        created: false,
        already_exists: true,
        candidates: Vec::new(),
    };
    let key = txn.key_id();
    if let Some(t) = reserved(app, &instance, &key).await? {
        return Ok(existing(t));
    }
    let bank = bank_txns_near(app, &instance.id, std::slice::from_ref(&txn)).await?;
    let candidates: Vec<HouseholdTransaction> = provisional::candidates(&txn, &bank)
        .into_iter()
        .map(|i| bank[i].clone().into())
        .collect();
    if !candidates.is_empty() && !create_anyway {
        return Ok(HouseholdProvisionalCreateResult {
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
    Ok(HouseholdProvisionalCreateResult {
        transaction: Some(txn.into()),
        created: true,
        already_exists: false,
        candidates,
    })
}

/// A manual transaction of the instance, `NOT_FOUND` otherwise.
async fn manual_txn<A: App + HasDb>(
    app: &A,
    instance: &db::Instance,
    id: &str,
) -> Result<db::HouseholdTxn> {
    let txn = hh::instance_txn(app, instance, id).await?;
    if txn.manual.is_none() {
        return Err(anyhow!(
            "{id} is an imported transaction, not a provisional one"
        ));
    }
    Ok(txn)
}

/// `voidHouseholdProvisionalTransaction`: give up on one. Its receipts stay
/// with it; nothing is deleted.
pub async fn void<A: App + HasDb>(
    app: &A,
    instance_id: &str,
    txn_id: &str,
    reason: Option<&str>,
) -> Result<HouseholdTransaction> {
    let instance = hh::household_instance(app, instance_id).await?;
    let reason = provisional::validate_void_reason(reason).map_err(|e| anyhow!(e))?;
    let txn = manual_txn(app, &instance, txn_id).await?;
    let m = txn.manual.as_ref().expect("checked manual");
    if m.voided_at.is_some() {
        return Ok(txn.into());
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
    Ok(manual_txn(app, &instance, txn_id).await?.into())
}

/// `updateHouseholdProvisionalTransaction`: correct an open provisional
/// transaction in place — a wrong currency, amount, date, description or
/// account — instead of voiding it and entering it again (a void is
/// permanent and keeps the `sourceRef`, so the purchase couldn't be
/// re-entered under it). Refused for an imported, matched or voided one.
/// The row's enrichment values, receipts and identity are untouched; one
/// versioned write also appends an `EDIT` history row.
pub async fn update<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    txn_id: &str,
    input: &HouseholdProvisionalUpdateInput,
) -> Result<HouseholdTransaction> {
    let instance = hh::household_instance(app, instance_id).await?;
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
    let user_id = hh::caller_user_id(ctx);
    for _ in 0..3 {
        let current = manual_txn(app, &instance, txn_id).await?;
        let account_id = match &input.account_id {
            Some(a) => Some(a.to_string()),
            None => current.account_id.clone(),
        };
        let account = match &account_id {
            Some(a) => Some(hh::instance_account(app, &instance.id, a).await?),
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
            return Ok(current.into());
        }
        let write = db::ProvisionalEditWrite {
            expected_version: current.enrichment_version,
            event: db::HouseholdEnrichmentEvent {
                id: crate::dynamodb::new_id(),
                instance_id: instance.id.clone(),
                txn_id: current.id.clone(),
                created_at: crate::clock::now_sec(),
                actor_user_id: user_id.map(str::to_string),
                action: db::EnrichmentAction::Edit,
                source: db::EnrichmentSource::Llm,
                confidence: None,
                fields: changed.iter().map(|f| f.as_str().to_string()).collect(),
                after: next.enrichment.clone(),
            },
            txn: next,
        };
        if app.db().update_household_provisional(&write).await? {
            return Ok(manual_txn(app, &instance, txn_id).await?.into());
        }
    }
    Err(conflict())
}

fn fields(v: Vec<enrich::Field>) -> Vec<HouseholdEnrichmentField> {
    v.into_iter().map(Into::into).collect()
}

/// `matchHouseholdProvisionalTransaction`.
pub async fn match_txn<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    provisional_txn_id: &str,
    txn_id: &str,
    confidence: i32,
    allow_amount_difference: bool,
) -> Result<HouseholdProvisionalMatchResult> {
    let instance = hh::household_instance(app, instance_id).await?;
    let confidence = hh::checked_confidence(confidence)?;
    let user_id = hh::caller_user_id(ctx);
    for _ in 0..3 {
        let prov = manual_txn(app, &instance, provisional_txn_id).await?;
        let bank = hh::instance_txn(app, &instance, txn_id).await?;
        let already = prov
            .manual
            .as_ref()
            .and_then(|m| m.matched_txn_id.as_deref())
            == Some(bank.id.as_str());
        if already {
            return Ok(HouseholdProvisionalMatchResult {
                transaction: bank.into(),
                provisional: prov.into(),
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
        let live =
            |rs: &[db::HouseholdReceipt]| rs.iter().filter(|r| r.removed_at.is_none()).count();
        let there = app.db().list_household_receipts_by_txn(&bank.id).await?;
        if live(&receipts) + live(&there) > db::MAX_HOUSEHOLD_RECEIPTS {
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
                    actor_user_id: user_id.map(str::to_string),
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
                matched_by_user_id: user_id.map(str::to_string),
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
        return Ok(HouseholdProvisionalMatchResult {
            transaction: hh::instance_txn(app, &instance, txn_id).await?.into(),
            provisional: hh::instance_txn(app, &instance, provisional_txn_id)
                .await?
                .into(),
            changed: true,
            taken: fields(merged.taken),
            kept: fields(merged.kept),
            splits_scaled: merged.splits_scaled,
            splits_dropped: merged.splits_dropped,
            receipts_moved: write.receipt_ids.len() as i32,
        });
    }
    Err(conflict())
}

/// `unmatchHouseholdProvisionalTransaction`: a person's decision that the
/// two aren't the same purchase after all. The imported transaction's
/// enrichment goes back to what it was before the match (anything set on
/// it since is lost with it — the provisional one still has its own
/// values), the provisional one is open again, and the receipts that came
/// with it return to it.
pub async fn unmatch<A: App + HasDb>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    provisional_txn_id: &str,
) -> Result<HouseholdProvisionalMatchResult> {
    let instance = hh::household_instance(app, instance_id).await?;
    let user_id = hh::caller_user_id(ctx);
    for _ in 0..3 {
        let prov = manual_txn(app, &instance, provisional_txn_id).await?;
        let Some(bank_id) = prov.manual.as_ref().and_then(|m| m.matched_txn_id.clone()) else {
            return Err(anyhow!(
                "provisional transaction {provisional_txn_id} isn't matched to anything"
            ));
        };
        let bank = hh::instance_txn(app, &instance, &bank_id).await?;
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
        let receipt_ids: Vec<String> = app
            .db()
            .list_household_receipts_by_txn(&bank.id)
            .await?
            .into_iter()
            .filter(|r| r.origin_txn_id.as_deref() == Some(prov.id.as_str()))
            .map(|r| r.id)
            .collect();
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
                    actor_user_id: user_id.map(str::to_string),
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
            receipt_ids,
        };
        if !app.db().unmatch_household_provisional(&write).await? {
            continue;
        }
        return Ok(HouseholdProvisionalMatchResult {
            transaction: hh::instance_txn(app, &instance, &bank_id).await?.into(),
            provisional: hh::instance_txn(app, &instance, provisional_txn_id)
                .await?
                .into(),
            changed: true,
            taken: fields(changed),
            kept: Vec::new(),
            splits_scaled: false,
            splits_dropped: false,
            receipts_moved: write.receipt_ids.len() as i32,
        });
    }
    Err(conflict())
}
