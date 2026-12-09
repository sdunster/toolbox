//! Enrichment: what a transaction *means* (its kind, category, merchant,
//! who it was for…), layered on top of the bank's facts, which never change.
//!
//! Every enrichment field carries its provenance — who set it (`rule`,
//! `llm`, `human`), how confident they were (0–100) and whether a person has
//! confirmed it. Two operations change it, both pure here:
//!
//! - [`apply_proposal`] (an AI client) and [`apply_sourced`] (a rule):
//!   values that didn't come from a person. **Neither ever overwrites a
//!   field a human set or confirmed**, and an AI client's proposal doesn't
//!   overwrite a rule's value either — such fields are reported as skipped.
//! - [`apply_confirmation`]: a person's decision. Fields given are set as
//!   theirs; fields named in `clear` are removed; and every other field
//!   already set is marked confirmed, so "yes, that's right" is one call.
//!
//! The server never guesses a value: enrichment comes from deterministic
//! rules or is proposed by the MCP client (CLAUDE.md's "Household" entry).

use crate::db::{EnrichmentSource, FieldProvenance, SpreadSpec, TxnEnrichment, TxnKind};

/// Most tags on one transaction.
pub const MAX_TAGS: usize = 10;
/// Longest tag.
pub const MAX_TAG_LEN: usize = 40;
/// Longest event name (`household::event`).
pub const MAX_EVENT_LEN: usize = 60;
/// Most transactions in one propose/confirm call.
pub const MAX_BATCH: usize = 50;
/// Below this confidence an unconfirmed field needs review, by default.
pub const DEFAULT_REVIEW_BELOW: u8 = 80;

/// An enrichment field. `as_str` is its key in the provenance map and in
/// the history — never rename one without migrating stored rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Kind,
    Category,
    Merchant,
    Tags,
    Beneficiary,
    Essential,
    Business,
    Event,
    /// The link to the other side of a transfer (`household::links`).
    Transfer,
    /// A refund's link to its purchase.
    Refund,
    /// The parts a transaction is split into.
    Splits,
    /// The link to a finance instance's invoice or expense.
    Finance,
    /// The days it covers (`household::spread`).
    Spread,
    /// What it came to in AUD, exactly ([`set_aud_amount`]).
    AudAmount,
}

impl Field {
    pub const ALL: [Field; 14] = [
        Field::Kind,
        Field::Category,
        Field::Merchant,
        Field::Tags,
        Field::Beneficiary,
        Field::Essential,
        Field::Business,
        Field::Event,
        Field::Transfer,
        Field::Refund,
        Field::Splits,
        Field::Finance,
        Field::Spread,
        Field::AudAmount,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Field::Kind => "kind",
            Field::Category => "category",
            Field::Merchant => "merchant",
            Field::Tags => "tags",
            Field::Beneficiary => "beneficiary",
            Field::Essential => "essential",
            Field::Business => "business",
            Field::Event => "event",
            Field::Transfer => "transfer",
            Field::Refund => "refund",
            Field::Splits => "splits",
            Field::Finance => "finance",
            Field::Spread => "spread",
            Field::AudAmount => "aud_amount",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str() == s)
    }
}

/// Values to set: `None` leaves a field alone.
pub type Patch = crate::db::EnrichmentPatch;

impl Patch {
    /// The fields this patch sets.
    pub fn fields(&self) -> Vec<Field> {
        Field::ALL
            .into_iter()
            .filter(|f| match f {
                Field::Kind => self.kind.is_some(),
                Field::Category => self.category.is_some(),
                Field::Merchant => self.merchant_id.is_some(),
                Field::Tags => self.tags.is_some(),
                Field::Beneficiary => self.beneficiary_person_id.is_some(),
                Field::Essential => self.essential.is_some(),
                Field::Business => self.business.is_some(),
                Field::Event => self.event_id.is_some(),
                Field::Spread => self.spread.is_some(),
                // Links, splits and an exact AUD amount are never part of a
                // patch: each is about one whole transaction.
                Field::Transfer
                | Field::Refund
                | Field::Splits
                | Field::Finance
                | Field::AudAmount => false,
            })
            .collect()
    }

    /// Copy one field's value from another patch.
    pub fn copy_field(&mut self, field: Field, from: &Patch) {
        match field {
            Field::Kind => self.kind = from.kind,
            Field::Category => self.category = from.category.clone(),
            Field::Merchant => self.merchant_id = from.merchant_id.clone(),
            Field::Tags => self.tags = from.tags.clone(),
            Field::Beneficiary => self.beneficiary_person_id = from.beneficiary_person_id.clone(),
            Field::Essential => self.essential = from.essential,
            Field::Business => self.business = from.business,
            Field::Event => self.event_id = from.event_id.clone(),
            Field::Spread => self.spread = from.spread.clone(),
            Field::Transfer | Field::Refund | Field::Splits | Field::Finance | Field::AudAmount => {
            }
        }
    }

    /// Turn a spread given in months into the days it covers for a
    /// transaction posted on `posted_date`. Every patch is resolved before
    /// it is applied or stored on a transaction; only a rule keeps months.
    pub fn resolve_spread(&mut self, posted_date: &str) -> Result<(), String> {
        if let Some(spec) = &self.spread {
            let dates = super::spread::resolve(spec, posted_date)?;
            self.spread = Some(SpreadSpec::Dates(dates));
        }
        Ok(())
    }
}

/// A patch as it arrives, before [`validate_patch`].
#[derive(Clone, Debug, Default)]
pub struct RawPatch<'a> {
    pub kind: Option<TxnKind>,
    pub category: Option<&'a str>,
    pub merchant_id: Option<&'a str>,
    pub tags: Option<&'a [String]>,
    pub beneficiary_person_id: Option<&'a str>,
    pub essential: Option<bool>,
    pub business: Option<bool>,
    pub event_id: Option<&'a str>,
    pub spread: Option<SpreadSpec>,
}

/// Trim, lowercase and de-duplicate tags (order kept).
pub fn normalize_tags(raw: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for t in raw {
        let t = t
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if t.is_empty() {
            continue;
        }
        if t.chars().count() > MAX_TAG_LEN {
            return Err(format!(
                "a tag cannot be longer than {MAX_TAG_LEN} characters"
            ));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.len() > MAX_TAGS {
        return Err(format!("at most {MAX_TAGS} tags"));
    }
    Ok(out)
}

/// Check a patch's own values (ids are checked against the instance by the
/// caller). A blank string or an empty tag list is refused, not treated as
/// "clear" — clearing is explicit.
pub fn validate_patch(raw: &RawPatch<'_>) -> Result<Patch, String> {
    let text = |v: Option<&str>, field: &str| -> Result<Option<String>, String> {
        match v.map(str::trim) {
            None => Ok(None),
            Some("") => Err(format!(
                "{field} cannot be blank (leave it out, or clear it explicitly)"
            )),
            Some(s) => Ok(Some(s.to_string())),
        }
    };
    let category = match text(raw.category, "category")? {
        None => None,
        Some(c) => Some(
            super::category::canonical(&c)
                .ok_or_else(|| format!("{c:?} is not a category (see the category list)"))?
                .id
                .to_string(),
        ),
    };
    let tags = match raw.tags {
        None => None,
        Some(t) => {
            let t = normalize_tags(t)?;
            if t.is_empty() {
                return Err("tags cannot be empty (leave it out, or clear it explicitly)".into());
            }
            Some(t)
        }
    };
    Ok(Patch {
        kind: raw.kind,
        category,
        merchant_id: text(raw.merchant_id, "merchantId")?,
        tags,
        beneficiary_person_id: text(raw.beneficiary_person_id, "beneficiaryPersonId")?,
        essential: raw.essential,
        business: raw.business,
        event_id: text(raw.event_id, "eventId")?,
        legacy_event_name: None,
        spread: raw
            .spread
            .as_ref()
            .map(super::spread::validate_spec)
            .transpose()?,
    })
}

/// Whether `field` has a value.
pub fn is_set(e: &TxnEnrichment, field: Field) -> bool {
    match field {
        Field::Kind => e.kind.is_some(),
        Field::Category => e.category.is_some(),
        Field::Merchant => e.merchant_id.is_some(),
        Field::Tags => !e.tags.is_empty(),
        Field::Beneficiary => e.beneficiary_person_id.is_some(),
        Field::Essential => e.essential.is_some(),
        Field::Business => e.business.is_some(),
        Field::Event => e.event_id.is_some(),
        Field::Transfer => e.transfer_txn_id.is_some(),
        Field::Refund => e.refund_of_txn_id.is_some(),
        Field::Splits => !e.splits.is_empty(),
        Field::Finance => e.finance_link.is_some(),
        Field::Spread => e.spread.is_some(),
        Field::AudAmount => e.aud_cents.is_some(),
    }
}

/// The kind a link pins: a transaction linked as one side of a transfer is
/// a transfer, and one linked to its purchase is a refund, until unlinked.
pub fn pinned_kind(e: &TxnEnrichment) -> Option<TxnKind> {
    if e.transfer_txn_id.is_some() {
        Some(TxnKind::Transfer)
    } else if e.refund_of_txn_id.is_some() {
        Some(TxnKind::Refund)
    } else {
        None
    }
}

fn set(e: &mut TxnEnrichment, field: Field, p: &Patch) {
    match field {
        Field::Kind => e.kind = p.kind,
        Field::Category => e.category = p.category.clone(),
        Field::Merchant => e.merchant_id = p.merchant_id.clone(),
        Field::Tags => e.tags = p.tags.clone().unwrap_or_default(),
        Field::Beneficiary => e.beneficiary_person_id = p.beneficiary_person_id.clone(),
        Field::Essential => e.essential = p.essential,
        Field::Business => e.business = p.business,
        Field::Event => e.event_id = p.event_id.clone(),
        // Dates only: a caller resolves months first (`Patch::resolve_spread`).
        Field::Spread => e.spread = p.spread.as_ref().and_then(SpreadSpec::dates).cloned(),
        // Set by `household::links` and [`set_aud_amount`] only; a patch
        // never carries them.
        Field::Transfer | Field::Refund | Field::Splits | Field::Finance | Field::AudAmount => {}
    }
}

fn unset(e: &mut TxnEnrichment, field: Field) {
    set(e, field, &Patch::default());
    if field == Field::Splits {
        e.splits.clear();
    }
    if field == Field::Finance {
        e.finance_link = None;
    }
    if field == Field::AudAmount {
        e.aud_cents = None;
    }
    e.prov.remove(field.as_str());
}

/// What [`apply_proposal`] or [`apply_sourced`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposed {
    pub enrichment: TxnEnrichment,
    /// Fields whose value or provenance changed.
    pub applied: Vec<Field>,
    /// Fields left alone because something that outranks the writer set
    /// them: a person always, and a rule over an AI client.
    pub skipped: Vec<Field>,
}

/// Who outranks whom when nothing is confirmed: a person, then a rule (a
/// person approved it), then an AI client's guess.
fn rank(source: EnrichmentSource) -> u8 {
    match source {
        EnrichmentSource::Llm => 1,
        EnrichmentSource::Rule => 2,
        EnrichmentSource::Human => 3,
    }
}

/// Apply values that didn't come from a person. Each field of `patch` is
/// set with the provenance `prov_for` gives it (unconfirmed), unless the
/// field is locked: confirmed, set by a source that outranks the new one,
/// a kind that a link pins ([`pinned_kind`]), or a spread on a linked
/// transfer. A field already holding the same value and provenance is neither
/// applied nor skipped, so applying the same thing twice changes nothing.
pub fn apply_sourced(
    current: &TxnEnrichment,
    patch: &Patch,
    prov_for: impl Fn(Field) -> FieldProvenance,
) -> Proposed {
    let mut enrichment = current.clone();
    let mut applied = Vec::new();
    let mut skipped = Vec::new();
    for field in patch.fields() {
        let prov = prov_for(field);
        let locked = current
            .prov
            .get(field.as_str())
            .is_some_and(|p| p.confirmed || rank(p.source) > rank(prov.source));
        // A link pins the kind: nothing but unlinking changes it.
        let pinned =
            field == Field::Kind && pinned_kind(current).is_some_and(|k| patch.kind != Some(k));
        // A transfer is never spending, so it has nothing to spread; and a
        // spread still in months was never resolved for this transaction.
        let unspreadable = field == Field::Spread
            && (current.transfer_txn_id.is_some()
                || patch.spread.as_ref().is_some_and(|s| s.dates().is_none()));
        if locked || pinned || unspreadable {
            skipped.push(field);
            continue;
        }
        let mut next = enrichment.clone();
        set(&mut next, field, patch);
        next.prov.insert(field.as_str().to_string(), prov);
        if next != enrichment {
            enrichment = next;
            applied.push(field);
        }
    }
    Proposed {
        enrichment,
        applied,
        skipped,
    }
}

/// Apply an AI client's suggestion. Applied fields are unconfirmed.
pub fn apply_proposal(current: &TxnEnrichment, patch: &Patch, confidence: u8) -> Proposed {
    apply_sourced(current, patch, |_| FieldProvenance {
        source: EnrichmentSource::Llm,
        confidence: confidence.min(100),
        confirmed: false,
        rule_id: None,
    })
}

/// Apply a person's decision: `clear` removes fields, `patch` sets fields
/// as theirs, and every other field already set becomes confirmed (its
/// source kept). Returns the result and the fields that changed in any way.
/// A field in both `patch` and `clear` is an error, and so is clearing a
/// link (that takes both transactions) or changing a kind a link pins.
pub fn apply_confirmation(
    current: &TxnEnrichment,
    patch: &Patch,
    clear: &[Field],
) -> Result<(TxnEnrichment, Vec<Field>), String> {
    let setting = patch.fields();
    if let Some(f) = clear.iter().find(|f| setting.contains(f)) {
        return Err(format!("{} is both set and cleared", f.as_str()));
    }
    if clear
        .iter()
        .any(|f| matches!(f, Field::Transfer | Field::Refund))
    {
        return Err("a link is removed by unlinking the transaction, not by clearing it".into());
    }
    if let Some(pinned) = pinned_kind(current) {
        let changes = patch.kind.is_some_and(|k| k != pinned) || clear.contains(&Field::Kind);
        if changes {
            return Err(format!(
                "its kind is fixed by its {} link; unlink it first",
                if pinned == TxnKind::Transfer {
                    "transfer"
                } else {
                    "refund"
                }
            ));
        }
    }
    if let Some(spread) = &patch.spread {
        if current.transfer_txn_id.is_some() {
            return Err("a linked transfer can't be spread; unlink it first".into());
        }
        if spread.dates().is_none() {
            return Err("the spread's months were not resolved to dates".into());
        }
    }
    let human = FieldProvenance {
        source: EnrichmentSource::Human,
        confidence: 100,
        confirmed: true,
        rule_id: None,
    };
    let mut e = current.clone();
    let mut changed = Vec::new();
    for field in Field::ALL {
        if clear.contains(&field) {
            if is_set(&e, field) {
                unset(&mut e, field);
                changed.push(field);
            }
        } else if setting.contains(&field) {
            set(&mut e, field, patch);
            e.prov.insert(field.as_str().to_string(), human.clone());
            changed.push(field);
        } else if is_set(&e, field) {
            let p = e
                .prov
                .entry(field.as_str().to_string())
                .or_insert_with(|| human.clone());
            if !p.confirmed {
                p.confirmed = true;
                changed.push(field);
            }
        }
    }
    Ok((e, changed))
}

/// The largest exact AUD amount: a guard against a slipped decimal point.
pub const MAX_AUD_CENTS: i64 = 1_000_000_000;

/// Whether `txn` can carry an exact AUD amount of `aud_cents`: it is in
/// another currency, it moved money, and the amount is a positive
/// magnitude (the sign is the transaction's own).
pub fn check_aud_amount(txn: &crate::db::HouseholdTxn, aud_cents: i64) -> Result<(), String> {
    if txn.currency == "AUD" {
        return Err("the transaction is already in AUD".into());
    }
    if txn.amount_cents == 0 {
        return Err("the transaction has no amount to give in AUD".into());
    }
    if !(1..=MAX_AUD_CENTS).contains(&aud_cents) {
        return Err(format!(
            "audCents is the amount in AUD cents, above 0 and at most {MAX_AUD_CENTS} \
             (never negative: the transaction's own sign is used)"
        ));
    }
    Ok(())
}

/// What [`set_aud_amount`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudOutcome {
    /// The amount was set (unconfirmed).
    Applied(Box<TxnEnrichment>),
    /// The same amount was already there.
    Unchanged,
    /// A person set or confirmed the existing amount: left alone.
    Skipped,
}

/// Propose what a transaction in another currency came to in AUD, exactly
/// — read off a receipt or a purchase confirmation — replacing an
/// unconfirmed amount. Like a link, it is about the whole transaction, so
/// it is no part of a [`Patch`]: a rule can't set one and a split part
/// can't carry one (a part takes its share). Removed by a confirmation's
/// `clear`.
pub fn set_aud_amount(e: &TxnEnrichment, aud_cents: i64, confidence: u8) -> AudOutcome {
    let key = Field::AudAmount.as_str();
    let prov = FieldProvenance {
        source: EnrichmentSource::Llm,
        confidence: confidence.min(100),
        confirmed: false,
        rule_id: None,
    };
    if e.aud_cents == Some(aud_cents) && e.prov.get(key).is_some_and(|p| p.confirmed || *p == prov)
    {
        return AudOutcome::Unchanged;
    }
    if e.prov.get(key).is_some_and(|p| p.confirmed) {
        return AudOutcome::Skipped;
    }
    let mut next = e.clone();
    next.aud_cents = Some(aud_cents);
    next.prov.insert(key.into(), prov);
    AudOutcome::Applied(Box::new(next))
}

/// The exact AUD amount of `native_cents` of a transaction — all of it, or
/// the part of a split that follows `before_cents` of it — when the
/// transaction carries one: signed like the transaction, and shared pro
/// rata as the difference of a cumulative figure (half away from zero), so
/// the parts of a split add up to the amount given exactly. `None` when
/// there is no exact amount to use.
pub fn exact_aud_cents(
    txn: &crate::db::HouseholdTxn,
    before_cents: i64,
    native_cents: i64,
) -> Option<i64> {
    let aud = txn.enrichment.aud_cents?;
    if txn.currency == "AUD" || txn.amount_cents == 0 {
        return None;
    }
    let total = i128::from(txn.amount_cents);
    let signed = i128::from(aud) * total.signum();
    let through = |native: i64| -> i128 {
        // `native` runs from 0 to `total`, so its share of the amount is
        // never negative: the result takes the transaction's sign.
        let n = (i128::from(native) * signed).abs();
        let q = (n + total.abs() / 2) / total.abs();
        if signed >= 0 { q } else { -q }
    };
    Some((through(before_cents + native_cents) - through(before_cents)) as i64)
}

/// Why a transaction is in the review queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewReason {
    /// It has no kind, so no report can count it correctly.
    NoKind,
    /// A field was proposed with low confidence and nobody has confirmed it.
    LowConfidence,
}

/// Whether a transaction needs a person to look at it: no kind yet, or an
/// unconfirmed field proposed with confidence below `below`.
pub fn needs_review(e: &TxnEnrichment, below: u8) -> Option<ReviewReason> {
    if e.kind.is_none() {
        return Some(ReviewReason::NoKind);
    }
    Field::ALL
        .into_iter()
        .filter(|f| is_set(e, *f))
        .filter_map(|f| e.prov.get(f.as_str()))
        .any(|p| !p.confirmed && p.confidence < below)
        .then_some(ReviewReason::LowConfidence)
}

/// Whether a transaction is waiting for a person's yes: it has at least one
/// set field that nobody has confirmed. A transaction with nothing set
/// isn't — there is nothing to say yes to.
pub fn has_unconfirmed(e: &TxnEnrichment) -> bool {
    Field::ALL
        .into_iter()
        .filter(|f| is_set(e, *f))
        .any(|f| e.prov.get(f.as_str()).is_none_or(|p| !p.confirmed))
}

/// The name a follow-up change goes by in the history's `fields` (it is not
/// a [`Field`]).
pub const FOLLOW_UP_HISTORY_FIELD: &str = "follow_up";
/// Longest follow-up note.
pub const MAX_FOLLOW_UP_NOTE_LEN: usize = 500;

/// Trim a follow-up note; blank means none.
pub fn validate_follow_up_note(note: Option<&str>) -> Result<Option<String>, String> {
    let note = note.map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > MAX_FOLLOW_UP_NOTE_LEN) {
        return Err(format!(
            "a follow-up note cannot be longer than {MAX_FOLLOW_UP_NOTE_LEN} characters"
        ));
    }
    Ok(note.map(str::to_string))
}

/// Flag a transaction for follow-up: a person wants to be asked about it.
/// Nothing else about its enrichment changes. `None` when it is already
/// flagged with the same note, so flagging twice writes nothing.
pub fn flag_follow_up(
    current: &TxnEnrichment,
    note: Option<String>,
    at: u64,
    by_user_id: Option<&str>,
) -> Option<TxnEnrichment> {
    if current.follow_up.as_ref().is_some_and(|f| f.note == note) {
        return None;
    }
    let mut e = current.clone();
    e.follow_up = Some(crate::db::TxnFollowUp {
        note,
        flagged_at: at,
        flagged_by_user_id: by_user_id.map(str::to_string),
    });
    Some(e)
}

/// Take a follow-up flag off. `None` when there isn't one.
pub fn clear_follow_up(current: &TxnEnrichment) -> Option<TxnEnrichment> {
    current.follow_up.as_ref()?;
    let mut e = current.clone();
    e.follow_up = None;
    Some(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use EnrichmentSource as S;

    fn patch(kind: TxnKind, category: &str) -> Patch {
        Patch {
            kind: Some(kind),
            category: Some(category.into()),
            ..Default::default()
        }
    }

    fn by_rule(id: &str) -> impl Fn(Field) -> FieldProvenance {
        let id = id.to_string();
        move |_| FieldProvenance {
            source: S::Rule,
            confidence: 100,
            confirmed: false,
            rule_id: Some(id.clone()),
        }
    }

    #[test]
    fn validates_and_normalises() {
        let tags = vec![
            " Jetty  Build ".to_string(),
            "jetty build".into(),
            "".into(),
        ];
        let p = validate_patch(&RawPatch {
            category: Some(" Food.Groceries "),
            tags: Some(&tags),
            event_id: Some("  Japan 2026 "),
            merchant_id: Some(" m1 "),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(p.category.as_deref(), Some("food.groceries"));
        assert_eq!(p.tags, Some(vec!["jetty build".to_string()]));
        assert_eq!(p.event_id.as_deref(), Some("Japan 2026"));
        assert_eq!(p.merchant_id.as_deref(), Some("m1"));
        assert_eq!(
            p.fields(),
            [Field::Category, Field::Merchant, Field::Tags, Field::Event]
        );

        let bad = |r: RawPatch| validate_patch(&r).is_err();
        assert!(bad(RawPatch {
            category: Some("food"),
            ..Default::default()
        }));
        assert!(bad(RawPatch {
            category: Some(" "),
            ..Default::default()
        }));
        assert!(bad(RawPatch {
            event_id: Some(""),
            ..Default::default()
        }));
        assert!(bad(RawPatch {
            tags: Some(&[]),
            ..Default::default()
        }));
        let long = vec!["x".repeat(MAX_TAG_LEN + 1)];
        assert!(bad(RawPatch {
            tags: Some(&long),
            ..Default::default()
        }));
        let many: Vec<String> = (0..=MAX_TAGS).map(|i| format!("t{i}")).collect();
        assert!(bad(RawPatch {
            tags: Some(&many),
            ..Default::default()
        }));
    }

    #[test]
    fn a_proposal_sets_unconfirmed_fields() {
        let out = apply_proposal(
            &TxnEnrichment::default(),
            &patch(TxnKind::Spend, "food.groceries"),
            70,
        );
        assert_eq!(out.applied, [Field::Kind, Field::Category]);
        assert!(out.skipped.is_empty());
        assert_eq!(out.enrichment.kind, Some(TxnKind::Spend));
        let p = &out.enrichment.prov["category"];
        assert_eq!((p.source, p.confidence, p.confirmed), (S::Llm, 70, false));
        // A later proposal replaces an unconfirmed one; only what differs
        // counts as applied.
        let again = apply_proposal(
            &out.enrichment,
            &patch(TxnKind::Spend, "food.eating_out"),
            70,
        );
        assert_eq!(again.applied, [Field::Category]);
        assert_eq!(
            again.enrichment.category.as_deref(),
            Some("food.eating_out")
        );
        // The very same proposal again changes nothing.
        let same = apply_proposal(
            &again.enrichment,
            &patch(TxnKind::Spend, "food.eating_out"),
            70,
        );
        assert!(same.applied.is_empty() && same.skipped.is_empty());
        assert_eq!(same.enrichment, again.enrichment);
    }

    #[test]
    fn a_rule_outranks_an_ai_client_but_not_a_person() {
        let guess = apply_proposal(
            &TxnEnrichment::default(),
            &patch(TxnKind::Spend, "other.misc"),
            90,
        )
        .enrichment;
        // A rule replaces the guess and records which rule it was.
        let ruled = apply_sourced(
            &guess,
            &patch(TxnKind::Fee, "financial.bank_fees"),
            by_rule("r1"),
        );
        assert_eq!(ruled.applied, [Field::Kind, Field::Category]);
        let p = &ruled.enrichment.prov["kind"];
        assert_eq!((p.source, p.rule_id.as_deref()), (S::Rule, Some("r1")));
        // Applying the rule again is a no-op.
        let twice = apply_sourced(
            &ruled.enrichment,
            &patch(TxnKind::Fee, "financial.bank_fees"),
            by_rule("r1"),
        );
        assert!(twice.applied.is_empty());
        // An AI client can't overwrite the rule's values, only add to them.
        let later = apply_proposal(
            &ruled.enrichment,
            &Patch {
                kind: Some(TxnKind::Spend),
                event_id: Some("Trip".into()),
                ..Default::default()
            },
            99,
        );
        assert_eq!(later.skipped, [Field::Kind]);
        assert_eq!(later.applied, [Field::Event]);
        assert_eq!(later.enrichment.kind, Some(TxnKind::Fee));
        // A person's decision beats the rule, and then the rule can't undo it.
        let (decided, _) = apply_confirmation(
            &ruled.enrichment,
            &Patch {
                kind: Some(TxnKind::Tax),
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        let rerun = apply_sourced(
            &decided,
            &patch(TxnKind::Fee, "financial.bank_fees"),
            by_rule("r1"),
        );
        assert_eq!(rerun.skipped, [Field::Kind, Field::Category]);
        assert_eq!(rerun.enrichment, decided);
    }

    #[test]
    fn a_proposal_never_overwrites_a_human() {
        let (confirmed, _) = apply_confirmation(
            &TxnEnrichment::default(),
            &Patch {
                kind: Some(TxnKind::Transfer),
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        let out = apply_proposal(&confirmed, &patch(TxnKind::Spend, "food.groceries"), 99);
        assert_eq!(out.skipped, [Field::Kind]);
        assert_eq!(out.applied, [Field::Category]);
        assert_eq!(out.enrichment.kind, Some(TxnKind::Transfer));
        assert_eq!(out.enrichment.category.as_deref(), Some("food.groceries"));

        // Confirming an AI's value locks it too.
        let (locked, changed) =
            apply_confirmation(&out.enrichment, &Patch::default(), &[]).unwrap();
        assert_eq!(changed, [Field::Category]);
        let p = &locked.prov["category"];
        assert_eq!((p.source, p.confirmed), (S::Llm, true));
        let out = apply_proposal(&locked, &patch(TxnKind::Fee, "other.misc"), 100);
        assert_eq!(out.skipped, [Field::Kind, Field::Category]);
        assert_eq!(out.enrichment, locked);
    }

    #[test]
    fn confirmation_sets_clears_and_confirms() {
        let proposed = apply_proposal(
            &TxnEnrichment::default(),
            &Patch {
                kind: Some(TxnKind::Spend),
                category: Some("food.groceries".into()),
                event_id: Some("Trip".into()),
                tags: Some(vec!["a".into()]),
                ..Default::default()
            },
            40,
        )
        .enrichment;
        let (e, changed) = apply_confirmation(
            &proposed,
            &Patch {
                category: Some("food.alcohol".into()),
                essential: Some(false),
                ..Default::default()
            },
            &[Field::Event, Field::Merchant],
        )
        .unwrap();
        // Kind confirmed, category replaced, tags confirmed, essential set,
        // event cleared; merchant wasn't set, so clearing it changed nothing.
        assert_eq!(
            changed,
            [
                Field::Kind,
                Field::Category,
                Field::Tags,
                Field::Essential,
                Field::Event
            ]
        );
        assert_eq!(e.event_id, None);
        assert!(!e.prov.contains_key("event"));
        assert_eq!(e.category.as_deref(), Some("food.alcohol"));
        assert_eq!(e.prov["category"].source, S::Human);
        assert_eq!(e.prov["kind"].source, S::Llm);
        assert!(e.prov.values().all(|p| p.confirmed));
        assert_eq!(e.essential, Some(false));
        // Confirming again changes nothing.
        assert_eq!(
            apply_confirmation(&e, &Patch::default(), &[]).unwrap(),
            (e.clone(), vec![])
        );
        // Set and clear the same field: refused.
        assert!(
            apply_confirmation(
                &e,
                &Patch {
                    event_id: Some("x".into()),
                    ..Default::default()
                },
                &[Field::Event]
            )
            .is_err()
        );
    }

    #[test]
    fn a_link_pins_the_kind() {
        let linked = TxnEnrichment {
            kind: Some(TxnKind::Transfer),
            transfer_txn_id: Some("other".into()),
            ..Default::default()
        };
        assert_eq!(pinned_kind(&linked), Some(TxnKind::Transfer));
        // A proposal or a rule can't make it anything else…
        let out = apply_proposal(&linked, &patch(TxnKind::Spend, "food.groceries"), 99);
        assert_eq!(out.skipped, [Field::Kind]);
        assert_eq!(out.applied, [Field::Category]);
        let out = apply_sourced(&linked, &patch(TxnKind::Fee, "other.misc"), by_rule("r1"));
        assert_eq!(out.skipped, [Field::Kind]);
        // …and neither can a person, short of unlinking.
        let kind = |k| Patch {
            kind: Some(k),
            ..Default::default()
        };
        assert!(apply_confirmation(&linked, &kind(TxnKind::Spend), &[]).is_err());
        assert!(apply_confirmation(&linked, &Patch::default(), &[Field::Kind]).is_err());
        assert!(apply_confirmation(&linked, &Patch::default(), &[Field::Transfer]).is_err());
        assert!(apply_confirmation(&linked, &Patch::default(), &[Field::Refund]).is_err());
        // Confirming it as it stands is fine, and confirms the link too.
        let mut proposed = linked.clone();
        for f in ["kind", "transfer"] {
            proposed.prov.insert(
                f.into(),
                FieldProvenance {
                    source: S::Llm,
                    confidence: 60,
                    confirmed: false,
                    rule_id: None,
                },
            );
        }
        assert_eq!(
            needs_review(&proposed, 80),
            Some(ReviewReason::LowConfidence)
        );
        let (e, changed) = apply_confirmation(&proposed, &kind(TxnKind::Transfer), &[]).unwrap();
        assert_eq!(changed, [Field::Kind, Field::Transfer]);
        assert!(e.prov["transfer"].confirmed);
        assert_eq!(needs_review(&e, 80), None);

        let refund = TxnEnrichment {
            refund_of_txn_id: Some("purchase".into()),
            ..Default::default()
        };
        assert_eq!(pinned_kind(&refund), Some(TxnKind::Refund));
    }

    #[test]
    fn clearing_splits_removes_them() {
        let split = TxnEnrichment {
            kind: Some(TxnKind::Spend),
            splits: vec![
                crate::db::TxnSplit {
                    amount_cents: -700,
                    ..Default::default()
                },
                crate::db::TxnSplit {
                    amount_cents: -300,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(is_set(&split, Field::Splits));
        let (e, changed) = apply_confirmation(&split, &Patch::default(), &[Field::Splits]).unwrap();
        assert!(e.splits.is_empty());
        assert!(changed.contains(&Field::Splits));
    }

    #[test]
    fn review_queue() {
        let empty = TxnEnrichment::default();
        assert_eq!(needs_review(&empty, 80), Some(ReviewReason::NoKind));
        let low = apply_proposal(&empty, &patch(TxnKind::Spend, "other.misc"), 60).enrichment;
        assert_eq!(needs_review(&low, 80), Some(ReviewReason::LowConfidence));
        assert_eq!(needs_review(&low, 60), None);
        let high = apply_proposal(&empty, &patch(TxnKind::Spend, "other.misc"), 90).enrichment;
        assert_eq!(needs_review(&high, 80), None);
        let (confirmed, _) = apply_confirmation(&low, &Patch::default(), &[]).unwrap();
        assert_eq!(needs_review(&confirmed, 80), None);
        // A category without a kind still needs one.
        let no_kind = apply_proposal(
            &empty,
            &Patch {
                category: Some("other.misc".into()),
                ..Default::default()
            },
            100,
        )
        .enrichment;
        assert_eq!(needs_review(&no_kind, 80), Some(ReviewReason::NoKind));
    }

    #[test]
    fn field_names_round_trip() {
        for f in Field::ALL {
            assert_eq!(Field::parse(f.as_str()), Some(f));
        }
        assert_eq!(Field::parse("nope"), None);
    }

    #[test]
    fn follow_up_is_separate_from_enrichment() {
        let proposed = apply_proposal(
            &TxnEnrichment::default(),
            &patch(TxnKind::Spend, "food.groceries"),
            60,
        )
        .enrichment;
        assert!(has_unconfirmed(&proposed));
        assert!(!has_unconfirmed(&TxnEnrichment::default()));

        let flagged =
            flag_follow_up(&proposed, Some("who is this?".into()), 10, Some("u1")).unwrap();
        let f = flagged.follow_up.clone().unwrap();
        assert_eq!(
            (
                f.note.as_deref(),
                f.flagged_at,
                f.flagged_by_user_id.as_deref()
            ),
            (Some("who is this?"), 10, Some("u1"))
        );
        // The values and their provenance are untouched.
        assert_eq!(flagged.kind, proposed.kind);
        assert_eq!(flagged.prov, proposed.prov);
        // Flagging again with the same note changes nothing; a new note does.
        assert!(flag_follow_up(&flagged, Some("who is this?".into()), 20, None).is_none());
        assert!(flag_follow_up(&flagged, None, 20, None).is_some());

        // Neither a proposal nor a confirmation touches the flag.
        let again = apply_proposal(&flagged, &patch(TxnKind::Spend, "food.eating_out"), 70);
        assert_eq!(again.enrichment.follow_up, flagged.follow_up);
        let (confirmed, _) = apply_confirmation(&flagged, &Patch::default(), &[]).unwrap();
        assert_eq!(confirmed.follow_up, flagged.follow_up);
        assert!(!has_unconfirmed(&confirmed));

        let cleared = clear_follow_up(&flagged).unwrap();
        assert_eq!(cleared, proposed);
        assert!(clear_follow_up(&cleared).is_none());
        // An empty enrichment with only a flag is not "empty" (it is stored).
        let only_flag = flag_follow_up(&TxnEnrichment::default(), None, 1, None).unwrap();
        assert!(!only_flag.is_empty());
    }

    #[test]
    fn follow_up_note_is_trimmed_and_bounded() {
        assert_eq!(validate_follow_up_note(None).unwrap(), None);
        assert_eq!(validate_follow_up_note(Some("  ")).unwrap(), None);
        assert_eq!(
            validate_follow_up_note(Some(" ask Cathy "))
                .unwrap()
                .as_deref(),
            Some("ask Cathy")
        );
        let long = "x".repeat(MAX_FOLLOW_UP_NOTE_LEN + 1);
        assert!(validate_follow_up_note(Some(&long)).is_err());
    }

    fn spread_patch(spec: SpreadSpec) -> Patch {
        Patch {
            spread: Some(spec),
            ..Default::default()
        }
    }

    fn year() -> crate::db::TxnSpread {
        crate::db::TxnSpread {
            from: "2026-03-14".into(),
            to: "2027-03-13".into(),
        }
    }

    #[test]
    fn a_spread_is_a_field_like_any_other() {
        // Months are resolved against the posted date before applying.
        let mut p = spread_patch(SpreadSpec::Months {
            months: 12,
            backward: false,
        });
        p.resolve_spread("2026-03-14").unwrap();
        assert_eq!(p.spread, Some(SpreadSpec::Dates(year())));
        let proposed = apply_proposal(&TxnEnrichment::default(), &p, 70);
        assert_eq!(proposed.applied, [Field::Spread]);
        assert_eq!(proposed.enrichment.spread, Some(year()));
        assert_eq!(proposed.enrichment.prov["spread"].confidence, 70);
        // The same again changes nothing.
        let again = apply_proposal(&proposed.enrichment, &p, 70);
        assert!(again.applied.is_empty() && again.skipped.is_empty());

        // A person confirms it; a later proposal is then skipped.
        let (confirmed, changed) =
            apply_confirmation(&proposed.enrichment, &Patch::default(), &[]).unwrap();
        assert_eq!(changed, [Field::Spread]);
        let other = spread_patch(SpreadSpec::Dates(crate::db::TxnSpread {
            from: "2026-01-01".into(),
            to: "2026-06-30".into(),
        }));
        let skipped = apply_proposal(&confirmed, &other, 99);
        assert_eq!(skipped.skipped, [Field::Spread]);
        assert_eq!(skipped.enrichment.spread, Some(year()));

        // A person can change it, or clear it.
        let (theirs, _) = apply_confirmation(&confirmed, &other, &[]).unwrap();
        assert_eq!(theirs.spread.as_ref().unwrap().to, "2026-06-30");
        let (cleared, changed) =
            apply_confirmation(&theirs, &Patch::default(), &[Field::Spread]).unwrap();
        assert_eq!(changed, [Field::Spread]);
        assert_eq!(cleared.spread, None);
        assert!(!cleared.prov.contains_key("spread"));
    }

    #[test]
    fn a_spread_needs_dates_and_not_a_transfer() {
        // Months nobody resolved are never stored.
        let months = spread_patch(SpreadSpec::Months {
            months: 12,
            backward: false,
        });
        let p = apply_proposal(&TxnEnrichment::default(), &months, 90);
        assert_eq!(p.skipped, [Field::Spread]);
        assert_eq!(p.enrichment, TxnEnrichment::default());
        assert!(apply_confirmation(&TxnEnrichment::default(), &months, &[]).is_err());

        // A linked transfer is never spending, so it has nothing to spread.
        let transfer = TxnEnrichment {
            kind: Some(TxnKind::Transfer),
            transfer_txn_id: Some("other".into()),
            ..Default::default()
        };
        let dates = spread_patch(SpreadSpec::Dates(year()));
        assert_eq!(
            apply_proposal(&transfer, &dates, 90).skipped,
            [Field::Spread]
        );
        assert!(apply_confirmation(&transfer, &dates, &[]).is_err());

        // A bad spread is refused when the patch is validated.
        let bad = validate_patch(&RawPatch {
            spread: Some(SpreadSpec::Months {
                months: 0,
                backward: false,
            }),
            ..Default::default()
        });
        assert!(bad.is_err());
    }

    #[test]
    fn a_spread_round_trips_as_json() {
        // On a transaction it is dates; in a rule's patch, months.
        let e = TxnEnrichment {
            spread: Some(year()),
            ..Default::default()
        };
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(
            json,
            r#"{"spread":{"from":"2026-03-14","to":"2027-03-13"}}"#
        );
        assert_eq!(serde_json::from_str::<TxnEnrichment>(&json).unwrap(), e);

        for (spec, json) in [
            (
                SpreadSpec::Months {
                    months: 12,
                    backward: false,
                },
                r#"{"spread":{"months":12}}"#,
            ),
            (
                SpreadSpec::Months {
                    months: 3,
                    backward: true,
                },
                r#"{"spread":{"months":3,"backward":true}}"#,
            ),
            (
                SpreadSpec::Dates(year()),
                r#"{"spread":{"from":"2026-03-14","to":"2027-03-13"}}"#,
            ),
        ] {
            let p = spread_patch(spec);
            assert_eq!(serde_json::to_string(&p).unwrap(), json);
            assert_eq!(serde_json::from_str::<Patch>(json).unwrap(), p);
        }

        // A split part flattens its patch, spread included.
        let part = crate::db::TxnSplit {
            amount_cents: -100,
            note: None,
            values: spread_patch(SpreadSpec::Dates(year())),
        };
        let json = serde_json::to_string(&part).unwrap();
        assert_eq!(
            serde_json::from_str::<crate::db::TxnSplit>(&json).unwrap(),
            part
        );
    }

    #[test]
    fn an_exact_aud_amount_is_a_proposal_only_a_person_overrides() {
        let AudOutcome::Applied(e) = set_aud_amount(&TxnEnrichment::default(), 1_537, 90) else {
            panic!("not applied");
        };
        assert_eq!(e.aud_cents, Some(1_537));
        let p = &e.prov["aud_amount"];
        assert_eq!((p.source, p.confidence, p.confirmed), (S::Llm, 90, false));
        assert!(is_set(&e, Field::AudAmount));
        // The same again writes nothing; another figure replaces it.
        assert_eq!(set_aud_amount(&e, 1_537, 90), AudOutcome::Unchanged);
        let AudOutcome::Applied(e) = set_aud_amount(&e, 1_540, 70) else {
            panic!("not replaced");
        };
        assert_eq!(e.aud_cents, Some(1_540));
        // No patch carries it, so a proposal or rule can't touch it.
        assert!(!Patch::default().fields().contains(&Field::AudAmount));

        // Confirmed, it stays whatever is proposed next…
        let (confirmed, changed) = apply_confirmation(&e, &Patch::default(), &[]).unwrap();
        assert_eq!(changed, [Field::AudAmount]);
        assert!(confirmed.prov["aud_amount"].confirmed);
        assert_eq!(set_aud_amount(&confirmed, 1_540, 99), AudOutcome::Unchanged);
        assert_eq!(set_aud_amount(&confirmed, 9_999, 99), AudOutcome::Skipped);
        // …until a person clears it.
        let (cleared, changed) =
            apply_confirmation(&confirmed, &Patch::default(), &[Field::AudAmount]).unwrap();
        assert_eq!(changed, [Field::AudAmount]);
        assert_eq!(cleared, TxnEnrichment::default());
    }

    #[test]
    fn an_exact_aud_amount_is_signed_and_shared_like_the_transaction() {
        let txn = |currency: &str, amount_cents: i64, aud: Option<i64>| crate::db::HouseholdTxn {
            id: "t1".into(),
            instance_id: "i1".into(),
            account_id: Some("acc1".into()),
            posted_date: "2026-03-03".into(),
            posted_key: "2026-03-03#0001".into(),
            amount_cents,
            currency: currency.into(),
            raw_description: "t1".into(),
            description_norm: "T1".into(),
            balance_after_cents: None,
            bank_txn_type: None,
            bank_category: None,
            bank_merchant: None,
            fingerprint: "fp".into(),
            fingerprint_version: 1,
            occurrence_idx: 0,
            batch_id: "b1".into(),
            line_no: 1,
            created_at: 0,
            superseded_at: None,
            superseded_by: None,
            manual: None,
            matched: None,
            enrichment: TxnEnrichment {
                aud_cents: aud,
                ..Default::default()
            },
            enrichment_version: 0,
        };
        let bought = txn("USD", -1_000, Some(1_501));
        assert_eq!(exact_aud_cents(&bought, 0, -1_000), Some(-1_501));
        // Parts are differences of a cumulative figure: they add up exactly.
        assert_eq!(exact_aud_cents(&bought, 0, -333), Some(-500));
        assert_eq!(exact_aud_cents(&bought, -333, -333), Some(-500));
        assert_eq!(exact_aud_cents(&bought, -666, -334), Some(-501));
        let refunded = txn("USD", 500, Some(770));
        assert_eq!(exact_aud_cents(&refunded, 0, 500), Some(770));
        assert_eq!(exact_aud_cents(&txn("USD", -1_000, None), 0, -1_000), None);
        assert_eq!(
            exact_aud_cents(&txn("AUD", -1_000, Some(5)), 0, -1_000),
            None
        );

        assert!(check_aud_amount(&bought, 1_501).is_ok());
        assert!(check_aud_amount(&refunded, 770).is_ok());
        for bad in [0, -1_501, MAX_AUD_CENTS + 1] {
            assert!(check_aud_amount(&bought, bad).is_err(), "{bad}");
        }
        assert!(check_aud_amount(&txn("AUD", -1_000, None), 1_000).is_err());
        assert!(check_aud_amount(&txn("USD", 0, None), 1_000).is_err());
    }
}
