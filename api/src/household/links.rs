//! Links: what ties transactions together, and what divides one up.
//!
//! - A **transfer** between two of the household's accounts is two
//!   transactions, one in each account. Linking them makes both `transfer`
//!   and has each name the other, so a report can leave both out.
//! - A **refund** is linked to the purchase it gives money back for, so a
//!   report can net it against that purchase.
//! - A **split** divides one transaction into parts that sum to its amount,
//!   each with its own category (a supermarket shop that was part gift).
//!
//! All three are enrichment (`db::TxnEnrichment`), with provenance like any
//! other field: a link or split is proposed with a confidence, stays in the
//! review queue while that is low, and is confirmed with the rest of the
//! transaction. A link pins the kind (`enrich::pinned_kind`) until it is
//! removed by unlinking, which takes both transactions and is a person's
//! decision. Everything here is pure; the resolvers load the rows and write
//! both sides in one transaction.
//!
//! The server never guesses a link: [`suggest_transfers`] only lists
//! candidate pairs for the MCP client (and the user) to accept.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::enrich::{self, Field, Patch, RawPatch};
use crate::db::{
    EnrichmentSource, FieldProvenance, HouseholdTxn, TxnEnrichment, TxnKind, TxnSplit,
};

/// The two sides of a transfer are posted at most this many days apart.
pub const MAX_TRANSFER_DAYS: i64 = 14;
/// How far apart [`suggest_transfers`] looks, by default and at most.
pub const DEFAULT_SUGGEST_DAYS: i64 = 3;
/// Fewest and most parts of a split.
pub const MIN_SPLITS: usize = 2;
pub const MAX_SPLITS: usize = 20;
/// Most refunds linked to one purchase.
pub const MAX_REFUNDS: usize = 10;
/// Longest note on a split part.
pub const MAX_NOTE_LEN: usize = 100;
/// What both sides of a linked transfer are categorised as.
pub const TRANSFER_CATEGORY: &str = "transfer.internal";
/// A shared word counts as a reference when it's at least this long and
/// has a digit in it.
const MIN_REFERENCE_LEN: usize = 8;

/// One transaction's new enrichment, and the fields that changed (empty
/// when nothing did).
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub enrichment: TxnEnrichment,
    pub applied: Vec<Field>,
}

fn proposed(confidence: u8) -> FieldProvenance {
    FieldProvenance {
        source: EnrichmentSource::Llm,
        confidence: confidence.min(100),
        confirmed: false,
        rule_id: None,
    }
}

fn days_apart(a: &HouseholdTxn, b: &HouseholdTxn) -> i64 {
    crate::finance::report::days_between(&a.posted_date, &b.posted_date).abs()
}

fn live(t: &HouseholdTxn) -> Result<(), String> {
    if t.superseded_at.is_some() {
        return Err(format!("transaction {} was superseded", t.id));
    }
    Ok(())
}

/// A link ties two of the bank's transactions together. A provisional one
/// (entered from a receipt, `HouseholdTxn::manual`) is matched to its bank
/// transaction first, which then carries the link.
fn imported(t: &HouseholdTxn) -> Result<(), String> {
    if t.manual.is_some() {
        return Err(format!(
            "transaction {} is provisional: match it to its bank transaction and link that",
            t.id
        ));
    }
    Ok(())
}

/// Set `kind` (and, when given, a category) as a proposal. A kind someone
/// or something that outranks a proposal set to anything else refuses the
/// link; a category that can't be set is simply left.
fn with_kind(
    t: &HouseholdTxn,
    linked: &TxnEnrichment,
    kind: TxnKind,
    category: Option<&str>,
    confidence: u8,
) -> Result<(TxnEnrichment, Vec<Field>), String> {
    let patch = Patch {
        kind: Some(kind),
        category: category.map(str::to_string),
        ..Default::default()
    };
    let out = enrich::apply_proposal(linked, &patch, confidence);
    if out.enrichment.kind != Some(kind) {
        return Err(format!(
            "transaction {}'s kind was set to something else by a person or a rule; change it first",
            t.id
        ));
    }
    Ok((out.enrichment, out.applied))
}

/// Link the two sides of a transfer. `Ok(None)` when they are already
/// linked to each other.
pub fn link_transfer(
    a: &HouseholdTxn,
    b: &HouseholdTxn,
    confidence: u8,
) -> Result<Option<(Change, Change)>, String> {
    if a.id == b.id {
        return Err("a transaction can't be linked to itself".into());
    }
    live(a)?;
    live(b)?;
    imported(a)?;
    imported(b)?;
    if a.enrichment.transfer_txn_id.as_deref() == Some(b.id.as_str())
        && b.enrichment.transfer_txn_id.as_deref() == Some(a.id.as_str())
    {
        return Ok(None);
    }
    if a.account_id == b.account_id {
        return Err("a transfer's two sides are in different accounts".into());
    }
    if a.amount_cents == 0
        || b.amount_cents == 0
        || a.amount_cents.signum() == b.amount_cents.signum()
    {
        return Err("a transfer is money out of one account and into the other".into());
    }
    if a.currency == b.currency && a.amount_cents != -b.amount_cents {
        return Err("the two amounts differ; a transfer's sides are equal and opposite".into());
    }
    if days_apart(a, b) > MAX_TRANSFER_DAYS {
        return Err(format!(
            "the two transactions are more than {MAX_TRANSFER_DAYS} days apart"
        ));
    }
    for t in [a, b] {
        let e = &t.enrichment;
        if let Some(other) = &e.transfer_txn_id {
            return Err(format!(
                "transaction {} is already linked to {other}; unlink it first",
                t.id
            ));
        }
        if e.refund_of_txn_id.is_some() || !e.refunded_by_txn_ids.is_empty() {
            return Err(format!("transaction {} has a refund link", t.id));
        }
        if !e.splits.is_empty() {
            return Err(format!(
                "transaction {} is split; a transfer can't be",
                t.id
            ));
        }
        if e.spread.is_some() {
            return Err(format!(
                "transaction {} is spread over a period; a transfer can't be",
                t.id
            ));
        }
    }
    let side = |t: &HouseholdTxn, other: &HouseholdTxn| -> Result<Change, String> {
        let mut linked = t.enrichment.clone();
        linked.transfer_txn_id = Some(other.id.clone());
        linked
            .prov
            .insert(Field::Transfer.as_str().into(), proposed(confidence));
        let (enrichment, mut applied) = with_kind(
            t,
            &linked,
            TxnKind::Transfer,
            Some(TRANSFER_CATEGORY),
            confidence,
        )?;
        applied.push(Field::Transfer);
        Ok(Change {
            enrichment,
            applied,
        })
    };
    Ok(Some((side(a, b)?, side(b, a)?)))
}

/// Remove a transfer link from `t` and, when it points back, from `other`
/// (the transaction `t` names). The kind and category stay as they are.
/// `Ok(None)` when `t` has no transfer link.
pub fn unlink_transfer(
    t: &HouseholdTxn,
    other: Option<&HouseholdTxn>,
) -> Option<(Change, Option<Change>)> {
    t.enrichment.transfer_txn_id.as_ref()?;
    let clear = |x: &HouseholdTxn| {
        let mut e = x.enrichment.clone();
        e.transfer_txn_id = None;
        e.prov.remove(Field::Transfer.as_str());
        Change {
            enrichment: e,
            applied: vec![Field::Transfer],
        }
    };
    let other = other
        .filter(|o| o.enrichment.transfer_txn_id.as_deref() == Some(t.id.as_str()))
        .map(clear);
    Some((clear(t), other))
}

/// Link a refund to the purchase it gives money back for.
/// `already_refunded_cents` is what the purchase's other linked refunds *in
/// the purchase's currency* add up to. `Ok(None)` when they are already
/// linked.
///
/// A refund may be in another currency (a card purchase in USD, reimbursed
/// in AUD): both amounts are kept, as with a transfer, and the "no more than
/// the purchase" cap then doesn't apply — the two amounts can't be compared
/// without a rate, and a missing rate must not be why a link is refused.
pub fn link_refund(
    refund: &HouseholdTxn,
    purchase: &HouseholdTxn,
    already_refunded_cents: i64,
    confidence: u8,
) -> Result<Option<(Change, Change)>, String> {
    if refund.id == purchase.id {
        return Err("a transaction can't be its own refund".into());
    }
    live(refund)?;
    live(purchase)?;
    imported(refund)?;
    imported(purchase)?;
    let listed = purchase.enrichment.refunded_by_txn_ids.contains(&refund.id);
    if refund.enrichment.refund_of_txn_id.as_deref() == Some(purchase.id.as_str()) && listed {
        return Ok(None);
    }
    if refund.amount_cents <= 0 {
        return Err("a refund is money in".into());
    }
    if purchase.amount_cents >= 0 {
        return Err("the purchase a refund is for is money out".into());
    }
    if refund.posted_date < purchase.posted_date {
        return Err("a refund can't be dated before its purchase".into());
    }
    if let Some(other) = &refund.enrichment.refund_of_txn_id {
        return Err(format!(
            "transaction {} is already a refund of {other}; unlink it first",
            refund.id
        ));
    }
    if !refund.enrichment.refunded_by_txn_ids.is_empty() {
        return Err(format!("transaction {} has refunds of its own", refund.id));
    }
    if purchase.enrichment.refund_of_txn_id.is_some() {
        return Err(format!("transaction {} is itself a refund", purchase.id));
    }
    for t in [refund, purchase] {
        if t.enrichment.transfer_txn_id.is_some() {
            return Err(format!("transaction {} is linked as a transfer", t.id));
        }
    }
    if purchase.enrichment.refunded_by_txn_ids.len() >= MAX_REFUNDS {
        return Err(format!("at most {MAX_REFUNDS} refunds on one purchase"));
    }
    if refund.currency == purchase.currency
        && already_refunded_cents + refund.amount_cents > -purchase.amount_cents
    {
        return Err("the refunds would add up to more than the purchase".into());
    }

    let mut linked = refund.enrichment.clone();
    linked.refund_of_txn_id = Some(purchase.id.clone());
    linked
        .prov
        .insert(Field::Refund.as_str().into(), proposed(confidence));
    let (enrichment, mut applied) = with_kind(refund, &linked, TxnKind::Refund, None, confidence)?;
    applied.push(Field::Refund);

    let mut bought = purchase.enrichment.clone();
    if !listed {
        bought.refunded_by_txn_ids.push(refund.id.clone());
    }
    Ok(Some((
        Change {
            enrichment,
            applied,
        },
        Change {
            enrichment: bought,
            applied: vec![Field::Refund],
        },
    )))
}

/// Remove a refund's link, and its entry on the purchase it names (when
/// that row was found). `None` when `refund` isn't linked to a purchase.
pub fn unlink_refund(
    refund: &HouseholdTxn,
    purchase: Option<&HouseholdTxn>,
) -> Option<(Change, Option<Change>)> {
    refund.enrichment.refund_of_txn_id.as_ref()?;
    let mut e = refund.enrichment.clone();
    e.refund_of_txn_id = None;
    e.prov.remove(Field::Refund.as_str());
    let purchase = purchase
        .filter(|p| p.enrichment.refunded_by_txn_ids.contains(&refund.id))
        .map(|p| {
            let mut e = p.enrichment.clone();
            e.refunded_by_txn_ids.retain(|id| id != &refund.id);
            Change {
                enrichment: e,
                applied: vec![Field::Refund],
            }
        });
    Some((
        Change {
            enrichment: e,
            applied: vec![Field::Refund],
        },
        purchase,
    ))
}

/// One part of a split as it arrives.
#[derive(Clone, Debug, Default)]
pub struct RawSplit<'a> {
    pub amount_cents: i64,
    pub note: Option<&'a str>,
    pub values: RawPatch<'a>,
}

/// Check a split's parts against the transaction: 2 to 20 of them, each
/// non-zero and signed like the transaction, summing exactly to its amount.
/// Merchant and person ids are checked against the instance by the caller.
pub fn validate_splits(txn: &HouseholdTxn, raw: &[RawSplit<'_>]) -> Result<Vec<TxnSplit>, String> {
    if txn.amount_cents == 0 {
        return Err("a zero-amount transaction can't be split".into());
    }
    if !(MIN_SPLITS..=MAX_SPLITS).contains(&raw.len()) {
        return Err(format!("a split has {MIN_SPLITS} to {MAX_SPLITS} parts"));
    }
    let mut parts = Vec::with_capacity(raw.len());
    let mut sum: i64 = 0;
    for (i, r) in raw.iter().enumerate() {
        let n = i + 1;
        if r.amount_cents == 0 || r.amount_cents.signum() != txn.amount_cents.signum() {
            return Err(format!(
                "part {n}: its amount must be non-zero and signed like the transaction's"
            ));
        }
        sum = sum
            .checked_add(r.amount_cents)
            .ok_or_else(|| "the parts' amounts overflow".to_string())?;
        let note = match r.note.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) if s.chars().count() > MAX_NOTE_LEN => {
                return Err(format!(
                    "part {n}: note cannot be longer than {MAX_NOTE_LEN} characters"
                ));
            }
            other => other.map(str::to_string),
        };
        let mut values = enrich::validate_patch(&r.values).map_err(|e| format!("part {n}: {e}"))?;
        values
            .resolve_spread(&txn.posted_date)
            .map_err(|e| format!("part {n}: {e}"))?;
        parts.push(TxnSplit {
            amount_cents: r.amount_cents,
            note,
            values,
        });
    }
    if sum != txn.amount_cents {
        return Err(format!(
            "the parts add up to {sum} cents, not the transaction's {}",
            txn.amount_cents
        ));
    }
    Ok(parts)
}

/// What [`split`] did.
#[derive(Clone, Debug, PartialEq)]
pub enum SplitOutcome {
    /// The parts were set (unconfirmed).
    Applied(Box<TxnEnrichment>),
    /// The same parts were already there.
    Unchanged,
    /// A person set or confirmed the existing split: left alone.
    Skipped,
}

/// Propose a transaction's split (already validated parts), replacing an
/// unconfirmed one.
pub fn split(
    e: &TxnEnrichment,
    parts: Vec<TxnSplit>,
    confidence: u8,
) -> Result<SplitOutcome, String> {
    if e.transfer_txn_id.is_some() {
        return Err("a transfer can't be split".into());
    }
    let key = Field::Splits.as_str();
    if e.prov.get(key).is_some_and(|p| p.confirmed) {
        return Ok(SplitOutcome::Skipped);
    }
    let prov = proposed(confidence);
    if e.splits == parts && e.prov.get(key) == Some(&prov) {
        return Ok(SplitOutcome::Unchanged);
    }
    let mut next = e.clone();
    next.splits = parts;
    next.prov.insert(key.into(), prov);
    Ok(SplitOutcome::Applied(Box::new(next)))
}

/// What [`link_finance`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinanceOutcome {
    /// The link was set (unconfirmed).
    Applied(Box<TxnEnrichment>),
    /// The same link was already there.
    Unchanged,
    /// A person set or confirmed the existing link: left alone.
    Skipped,
}

/// Whether `txn` can be the bank's side of a finance record of `kind`: an
/// invoice payment is money in, an expense money out.
pub fn check_finance_link(
    txn: &HouseholdTxn,
    kind: crate::db::FinanceLinkKind,
) -> Result<(), String> {
    use crate::db::FinanceLinkKind as K;
    if txn.enrichment.transfer_txn_id.is_some() {
        return Err("a linked transfer can't be a finance record's payment".into());
    }
    match kind {
        K::InvoicePayment if txn.amount_cents <= 0 => {
            Err("an invoice payment is money in; this transaction isn't".into())
        }
        K::Expense if txn.amount_cents >= 0 => {
            Err("an expense is money out; this transaction isn't".into())
        }
        _ => Ok(()),
    }
}

/// Propose a transaction's link to a finance record (already checked to
/// exist), replacing an unconfirmed one.
pub fn link_finance(
    e: &TxnEnrichment,
    link: crate::db::TxnFinanceLink,
    confidence: u8,
) -> FinanceOutcome {
    let key = Field::Finance.as_str();
    let prov = proposed(confidence);
    if e.finance_link.as_ref() == Some(&link)
        && e.prov.get(key).is_some_and(|p| p.confirmed || *p == prov)
    {
        return FinanceOutcome::Unchanged;
    }
    if e.prov.get(key).is_some_and(|p| p.confirmed) {
        return FinanceOutcome::Skipped;
    }
    let mut next = e.clone();
    next.finance_link = Some(link);
    next.prov.insert(key.into(), prov);
    FinanceOutcome::Applied(Box::new(next))
}

/// A candidate transfer: money leaving one account and the same amount
/// arriving in another within a few days.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferSuggestion {
    /// The money-out side.
    pub from_txn_id: String,
    /// The money-in side.
    pub to_txn_id: String,
    pub days_apart: i64,
    /// A reference both descriptions carry, when there is one — strong
    /// evidence the two are one transfer.
    pub shared_reference: Option<String>,
    /// How many other transactions either side could equally be paired
    /// with: `0` means the pair is the only candidate for both.
    pub alternatives: u32,
}

/// Words in a description that look like a reference: long, with a digit.
fn references(description_norm: &str) -> HashSet<&str> {
    description_norm
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= MIN_REFERENCE_LEN && w.chars().any(|c| c.is_ascii_digit()))
        .collect()
}

/// Whether a transaction could still be one side of a transfer: not
/// superseded, a real amount, unlinked, unsplit, and not already decided
/// to be something else.
fn linkable(t: &HouseholdTxn) -> bool {
    let e = &t.enrichment;
    t.superseded_at.is_none()
        && t.manual.is_none()
        && t.amount_cents != 0
        && e.transfer_txn_id.is_none()
        && e.refund_of_txn_id.is_none()
        && e.refunded_by_txn_ids.is_empty()
        && e.splits.is_empty()
        && matches!(e.kind, None | Some(TxnKind::Transfer))
}

/// Candidate transfer pairs among `txns`: equal and opposite amounts in the
/// same currency, in different accounts, posted at most `max_days` apart.
/// Each transaction appears in at most one suggestion — pairs sharing a
/// reference first, then the closest in time — ordered by the money-out
/// side's date. Nothing is linked: these are for someone to accept.
pub fn suggest_transfers(txns: &[HouseholdTxn], max_days: i64) -> Vec<TransferSuggestion> {
    let mut ins: HashMap<(&str, i64), Vec<&HouseholdTxn>> = HashMap::new();
    for t in txns.iter().filter(|t| linkable(t) && t.amount_cents > 0) {
        ins.entry((t.currency.as_str(), t.amount_cents))
            .or_default()
            .push(t);
    }
    struct Edge<'a> {
        from: &'a HouseholdTxn,
        to: &'a HouseholdTxn,
        days: i64,
        reference: Option<String>,
    }
    let mut edges: Vec<Edge<'_>> = Vec::new();
    let mut degree: BTreeMap<&str, u32> = BTreeMap::new();
    for from in txns.iter().filter(|t| linkable(t) && t.amount_cents < 0) {
        let Some(candidates) = ins.get(&(from.currency.as_str(), -from.amount_cents)) else {
            continue;
        };
        let refs = references(&from.description_norm);
        for to in candidates {
            let days = days_apart(from, to);
            if to.account_id == from.account_id || days > max_days {
                continue;
            }
            let mut shared: Vec<&str> = references(&to.description_norm)
                .intersection(&refs)
                .copied()
                .collect();
            shared.sort_unstable();
            *degree.entry(from.id.as_str()).or_default() += 1;
            *degree.entry(to.id.as_str()).or_default() += 1;
            edges.push(Edge {
                from,
                to,
                days,
                reference: shared.first().map(|s| s.to_string()),
            });
        }
    }
    edges.sort_by(|x, y| {
        (
            x.reference.is_none(),
            x.days,
            &x.from.posted_key,
            &x.from.id,
            &x.to.posted_key,
            &x.to.id,
        )
            .cmp(&(
                y.reference.is_none(),
                y.days,
                &y.from.posted_key,
                &y.from.id,
                &y.to.posted_key,
                &y.to.id,
            ))
    });
    let mut used: HashSet<&str> = HashSet::new();
    let mut picked: Vec<(&HouseholdTxn, TransferSuggestion)> = Vec::new();
    for e in edges {
        if used.contains(e.from.id.as_str()) || used.contains(e.to.id.as_str()) {
            continue;
        }
        used.insert(e.from.id.as_str());
        used.insert(e.to.id.as_str());
        let alternatives = degree[e.from.id.as_str()] + degree[e.to.id.as_str()] - 2;
        picked.push((
            e.from,
            TransferSuggestion {
                from_txn_id: e.from.id.clone(),
                to_txn_id: e.to.id.clone(),
                days_apart: e.days,
                shared_reference: e.reference,
                alternatives,
            },
        ));
    }
    picked.sort_by(|(a, _), (b, _)| (&a.posted_key, &a.id).cmp(&(&b.posted_key, &b.id)));
    picked.into_iter().map(|(_, s)| s).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txn(id: &str, account: &str, date: &str, amount: i64, description: &str) -> HouseholdTxn {
        HouseholdTxn {
            id: id.into(),
            instance_id: "i1".into(),
            account_id: Some(account.into()),
            posted_date: date.into(),
            posted_key: format!("{date}#0001"),
            amount_cents: amount,
            currency: "AUD".into(),
            raw_description: description.into(),
            description_norm: description.to_uppercase(),
            balance_after_cents: None,
            bank_txn_type: None,
            bank_category: None,
            bank_merchant: None,
            fingerprint: format!("fp-{id}"),
            fingerprint_version: 1,
            occurrence_idx: 0,
            batch_id: "b1".into(),
            line_no: 1,
            created_at: 0,
            superseded_at: None,
            superseded_by: None,
            manual: None,
            matched: None,
            enrichment: TxnEnrichment::default(),
            enrichment_version: 0,
        }
    }

    fn with(mut t: HouseholdTxn, e: TxnEnrichment) -> HouseholdTxn {
        t.enrichment = e;
        t
    }

    fn human(e: &TxnEnrichment, kind: TxnKind) -> TxnEnrichment {
        enrich::apply_confirmation(
            e,
            &Patch {
                kind: Some(kind),
                ..Default::default()
            },
            &[],
        )
        .unwrap()
        .0
    }

    #[test]
    fn links_a_transfer_both_ways() {
        let a = txn("a", "acc1", "2026-03-02", -50_000, "To savings");
        let b = txn("b", "acc2", "2026-03-03", 50_000, "From everyday");
        let (ca, cb) = link_transfer(&a, &b, 85).unwrap().unwrap();
        assert_eq!(ca.enrichment.transfer_txn_id.as_deref(), Some("b"));
        assert_eq!(cb.enrichment.transfer_txn_id.as_deref(), Some("a"));
        for c in [&ca, &cb] {
            assert_eq!(c.enrichment.kind, Some(TxnKind::Transfer));
            assert_eq!(c.enrichment.category.as_deref(), Some(TRANSFER_CATEGORY));
            assert_eq!(c.applied, [Field::Kind, Field::Category, Field::Transfer]);
            let p = &c.enrichment.prov["transfer"];
            assert_eq!(
                (p.source, p.confidence, p.confirmed),
                (EnrichmentSource::Llm, 85, false)
            );
        }
        // Linking the same pair again, either way round, changes nothing.
        let (a2, b2) = (with(a, ca.enrichment), with(b, cb.enrichment));
        assert_eq!(link_transfer(&a2, &b2, 85), Ok(None));
        assert_eq!(link_transfer(&b2, &a2, 10), Ok(None));
        // A third transaction can't take either side.
        let c = txn("c", "acc3", "2026-03-03", 50_000, "Other");
        assert!(
            link_transfer(&a2, &c, 85)
                .unwrap_err()
                .contains("already linked")
        );

        // Unlinking clears both, and leaves the kind.
        let (ua, ub) = unlink_transfer(&a2, Some(&b2)).unwrap();
        let ub = ub.unwrap();
        for u in [&ua, &ub] {
            assert_eq!(u.enrichment.transfer_txn_id, None);
            assert!(!u.enrichment.prov.contains_key("transfer"));
            assert_eq!(u.enrichment.kind, Some(TxnKind::Transfer));
        }
        // A counterpart that doesn't point back is left alone.
        assert_eq!(unlink_transfer(&a2, Some(&c)).unwrap().1, None);
        assert_eq!(unlink_transfer(&c, None), None);
    }

    #[test]
    fn refuses_what_is_not_a_transfer() {
        let a = txn("a", "acc1", "2026-03-02", -50_000, "Out");
        let err = |b: &HouseholdTxn| link_transfer(&a, b, 90).unwrap_err();
        assert!(err(&a).contains("itself"));
        assert!(err(&txn("b", "acc1", "2026-03-02", 50_000, "In")).contains("different accounts"));
        assert!(err(&txn("b", "acc2", "2026-03-02", -50_000, "In")).contains("out of one"));
        assert!(err(&txn("b", "acc2", "2026-03-02", 0, "In")).contains("out of one"));
        assert!(err(&txn("b", "acc2", "2026-03-02", 49_999, "In")).contains("differ"));
        assert!(err(&txn("b", "acc2", "2026-03-17", 50_000, "In")).contains("days apart"));
        let mut gone = txn("b", "acc2", "2026-03-02", 50_000, "In");
        gone.superseded_at = Some(1);
        assert!(err(&gone).contains("superseded"));
        // A different currency keeps both amounts: only the signs must differ.
        let mut usd = txn("b", "acc2", "2026-03-04", 31_500, "In");
        usd.currency = "USD".into();
        assert!(link_transfer(&a, &usd, 90).unwrap().is_some());
        // A kind a person set to something else refuses the link…
        let b = txn("b", "acc2", "2026-03-02", 50_000, "In");
        let spend = with(b.clone(), human(&b.enrichment, TxnKind::Spend));
        assert!(err(&spend).contains("kind was set"));
        // …but one they set to transfer is fine, and stays theirs.
        let transfer = with(b.clone(), human(&b.enrichment, TxnKind::Transfer));
        let (_, cb) = link_transfer(&a, &transfer, 90).unwrap().unwrap();
        assert_eq!(cb.enrichment.prov["kind"].source, EnrichmentSource::Human);
        assert_eq!(cb.applied, [Field::Category, Field::Transfer]);
        // A split transaction can't be a transfer.
        let mut split_b = b.clone();
        split_b.enrichment.splits = vec![TxnSplit::default()];
        assert!(err(&split_b).contains("split"));
    }

    #[test]
    fn links_refunds_up_to_the_purchase() {
        let purchase = txn("p", "acc1", "2026-03-02", -10_000, "Shop");
        let r1 = txn("r1", "acc1", "2026-03-09", 4_000, "Shop refund");
        let (cr, cp) = link_refund(&r1, &purchase, 0, 70).unwrap().unwrap();
        assert_eq!(cr.enrichment.refund_of_txn_id.as_deref(), Some("p"));
        assert_eq!(cr.enrichment.kind, Some(TxnKind::Refund));
        assert_eq!(cr.applied, [Field::Kind, Field::Refund]);
        assert_eq!(cp.enrichment.refunded_by_txn_ids, ["r1"]);
        assert_eq!(cp.enrichment.kind, None);
        let (r1, purchase) = (with(r1, cr.enrichment), with(purchase, cp.enrichment));
        assert_eq!(link_refund(&r1, &purchase, 4_000, 70), Ok(None));

        // A second refund fits only while the total stays within the purchase.
        let r2 = txn("r2", "acc2", "2026-03-10", 6_001, "Shop refund");
        assert!(
            link_refund(&r2, &purchase, 4_000, 70)
                .unwrap_err()
                .contains("more than")
        );
        let r3 = txn("r3", "acc2", "2026-03-10", 6_000, "Shop refund");
        let (_, cp) = link_refund(&r3, &purchase, 4_000, 70).unwrap().unwrap();
        assert_eq!(cp.enrichment.refunded_by_txn_ids, ["r1", "r3"]);

        let err = |r: &HouseholdTxn, p: &HouseholdTxn| link_refund(r, p, 0, 70).unwrap_err();
        assert!(err(&purchase, &purchase).contains("own refund"));
        assert!(err(&txn("x", "acc1", "2026-03-09", -5, "x"), &purchase).contains("money in"));
        assert!(err(&r3, &txn("x", "acc1", "2026-03-01", 5, "x")).contains("money out"));
        assert!(err(&txn("x", "acc1", "2026-03-01", 5, "x"), &purchase).contains("before"));
        let other = txn("q", "acc1", "2026-03-01", -10_000, "Other shop");
        assert!(err(&r1, &other).contains("already a refund"));

        // Another currency keeps both amounts: the cap can't be checked.
        let mut aud = txn("r4", "acc2", "2026-03-10", 50_000, "Reimbursed");
        aud.currency = "AUD".into();
        let mut usd = purchase.clone();
        usd.currency = "USD".into();
        let (cr, cp) = link_refund(&aud, &usd, 4_000, 70).unwrap().unwrap();
        assert_eq!(cr.enrichment.refund_of_txn_id.as_deref(), Some("p"));
        assert_eq!(cp.enrichment.refunded_by_txn_ids, ["r1", "r4"]);

        // Unlinking takes it off both.
        let (ur, up) = unlink_refund(&r1, Some(&purchase)).unwrap();
        assert_eq!(ur.enrichment.refund_of_txn_id, None);
        assert_eq!(ur.enrichment.kind, Some(TxnKind::Refund));
        assert!(up.unwrap().enrichment.refunded_by_txn_ids.is_empty());
        assert_eq!(unlink_refund(&purchase, None), None);
    }

    #[test]
    fn splits_sum_to_the_amount() {
        let t = txn("t", "acc1", "2026-03-02", -10_000, "Supermarket");
        let part = |amount, category: &'static str| RawSplit {
            amount_cents: amount,
            note: Some("  half  "),
            values: RawPatch {
                category: Some(category),
                ..Default::default()
            },
        };
        let parts = validate_splits(
            &t,
            &[
                part(-7_500, "food.groceries"),
                part(-2_500, "shopping.gifts"),
            ],
        )
        .unwrap();
        assert_eq!(parts[0].note.as_deref(), Some("half"));
        assert_eq!(parts[1].values.category.as_deref(), Some("shopping.gifts"));

        let bad = |raw: &[RawSplit<'_>]| validate_splits(&t, raw).unwrap_err();
        assert!(bad(&[part(-10_000, "food.groceries")]).contains("2 to 20"));
        assert!(
            bad(&[
                part(-7_500, "food.groceries"),
                part(-2_400, "shopping.gifts")
            ])
            .contains("add up")
        );
        assert!(
            bad(&[
                part(-12_500, "food.groceries"),
                part(2_500, "shopping.gifts")
            ])
            .contains("signed like")
        );
        assert!(
            bad(&[part(-10_000, "food.groceries"), part(0, "shopping.gifts")]).contains("non-zero")
        );
        assert!(bad(&[part(-7_500, "nope"), part(-2_500, "shopping.gifts")]).contains("part 1"));
        let many: Vec<RawSplit<'_>> = (0..=MAX_SPLITS).map(|_| part(-1, "other.misc")).collect();
        assert!(bad(&many).contains("2 to 20"));

        // Proposing sets them; the same again changes nothing; a confirmed
        // split is left alone.
        let SplitOutcome::Applied(e) = split(&t.enrichment, parts.clone(), 60).unwrap() else {
            panic!("expected the split to apply");
        };
        assert_eq!(e.splits, parts);
        assert_eq!(e.prov["splits"].confidence, 60);
        let t2 = with(t.clone(), (*e).clone());
        assert_eq!(
            split(&t2.enrichment, parts.clone(), 60),
            Ok(SplitOutcome::Unchanged)
        );
        assert!(matches!(
            split(&t2.enrichment, parts.clone(), 90),
            Ok(SplitOutcome::Applied(_))
        ));
        let (confirmed, _) = enrich::apply_confirmation(&e, &Patch::default(), &[]).unwrap();
        let t3 = with(t.clone(), confirmed);
        assert_eq!(
            split(&t3.enrichment, parts.clone(), 99),
            Ok(SplitOutcome::Skipped)
        );
        // A transfer can't be split.
        let mut linked = t.clone();
        linked.enrichment.transfer_txn_id = Some("x".into());
        assert!(split(&linked.enrichment, parts, 60).is_err());
    }

    #[test]
    fn suggests_pairs_once_each() {
        let txns = vec![
            // A pair sharing a reference, two days apart.
            txn(
                "o1",
                "acc1",
                "2026-03-02",
                -40_000,
                "ONLINE X1234567890 Linked Acc Trns",
            ),
            txn(
                "i1",
                "acc2",
                "2026-03-04",
                40_000,
                "ONLINE X1234567890 Linked Acc Trns",
            ),
            // The same amount again the same week, without a reference:
            // it pairs with what's left.
            txn("o2", "acc1", "2026-03-03", -40_000, "Transfer to savings"),
            txn("i2", "acc2", "2026-03-03", 40_000, "Transfer from everyday"),
            // Too far apart, the same account, and one already decided.
            txn("o3", "acc1", "2026-03-02", -999, "Out"),
            txn("i3", "acc2", "2026-03-20", 999, "In"),
            txn("o4", "acc1", "2026-03-02", -555, "Out"),
            txn("i4", "acc1", "2026-03-02", 555, "In"),
            txn("o5", "acc1", "2026-03-02", -777, "Out"),
            with(
                txn("i5", "acc2", "2026-03-02", 777, "Salary"),
                human(&TxnEnrichment::default(), TxnKind::Income),
            ),
        ];
        let got = suggest_transfers(&txns, DEFAULT_SUGGEST_DAYS);
        let pairs: Vec<(&str, &str)> = got
            .iter()
            .map(|s| (s.from_txn_id.as_str(), s.to_txn_id.as_str()))
            .collect();
        assert_eq!(pairs, [("o1", "i1"), ("o2", "i2")]);
        assert_eq!(got[0].shared_reference.as_deref(), Some("X1234567890"));
        assert_eq!(got[0].days_apart, 2);
        // Each side had two candidates.
        assert_eq!(got[0].alternatives, 2);
        assert_eq!(got[1].shared_reference, None);

        // A lone pair has no alternatives, and a linked one drops out.
        let lone = vec![txns[2].clone(), txns[3].clone()];
        let got = suggest_transfers(&lone, DEFAULT_SUGGEST_DAYS);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].alternatives, 0);
        let (ca, cb) = link_transfer(&lone[0], &lone[1], 90).unwrap().unwrap();
        let linked = vec![
            with(lone[0].clone(), ca.enrichment),
            with(lone[1].clone(), cb.enrichment),
        ];
        assert!(suggest_transfers(&linked, DEFAULT_SUGGEST_DAYS).is_empty());
    }
    #[test]
    fn finance_links_are_proposals_a_person_can_lock_or_clear() {
        use crate::db::{FinanceLinkKind, TxnFinanceLink};
        let link = |id: &str| TxnFinanceLink {
            instance_id: "fin".into(),
            kind: FinanceLinkKind::InvoicePayment,
            id: id.into(),
        };
        let paid = txn("paid", "acc", "2026-03-02", 110_000, "ACME PTY LTD INV 12");
        let bought = txn("bought", "acc", "2026-03-03", -5_500, "HARDWARE");

        // An invoice payment is money in, an expense money out.
        assert!(check_finance_link(&paid, FinanceLinkKind::InvoicePayment).is_ok());
        assert!(check_finance_link(&paid, FinanceLinkKind::Expense).is_err());
        assert!(check_finance_link(&bought, FinanceLinkKind::Expense).is_ok());
        assert!(check_finance_link(&bought, FinanceLinkKind::InvoicePayment).is_err());
        let transfer = with(
            bought.clone(),
            TxnEnrichment {
                transfer_txn_id: Some("other".into()),
                ..Default::default()
            },
        );
        assert!(check_finance_link(&transfer, FinanceLinkKind::Expense).is_err());

        // Proposed, repeated (nothing to write), then replaced while unconfirmed.
        let FinanceOutcome::Applied(e) = link_finance(&paid.enrichment, link("inv1"), 90) else {
            panic!("expected a link");
        };
        assert_eq!(e.finance_link, Some(link("inv1")));
        assert!(!e.prov["finance"].confirmed);
        assert_eq!(
            link_finance(&e, link("inv1"), 90),
            FinanceOutcome::Unchanged
        );
        let FinanceOutcome::Applied(e) = link_finance(&e, link("inv2"), 70) else {
            panic!("expected a replacement");
        };
        assert_eq!(e.finance_link, Some(link("inv2")));
        // The link pins nothing and sets no kind.
        assert_eq!(e.kind, None);
        assert_eq!(enrich::pinned_kind(&e), None);

        // Confirmed with the rest of the transaction, it is locked.
        let (confirmed, changed) = enrich::apply_confirmation(&e, &Patch::default(), &[]).unwrap();
        assert_eq!(changed, [Field::Finance]);
        assert_eq!(
            link_finance(&confirmed, link("inv1"), 99),
            FinanceOutcome::Skipped
        );
        assert_eq!(
            link_finance(&confirmed, link("inv2"), 99),
            FinanceOutcome::Unchanged
        );
        // Only a person's clear removes it.
        let (cleared, changed) =
            enrich::apply_confirmation(&confirmed, &Patch::default(), &[Field::Finance]).unwrap();
        assert_eq!(changed, [Field::Finance]);
        assert!(cleared.is_empty());
    }
}
