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

use crate::db::{EnrichmentSource, FieldProvenance, TxnEnrichment, TxnKind};

/// Most tags on one transaction.
pub const MAX_TAGS: usize = 10;
/// Longest tag.
pub const MAX_TAG_LEN: usize = 40;
/// Longest event name.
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
}

impl Field {
    pub const ALL: [Field; 12] = [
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
                Field::Event => self.event.is_some(),
                // Links and splits are never part of a patch.
                Field::Transfer | Field::Refund | Field::Splits | Field::Finance => false,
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
            Field::Event => self.event = from.event.clone(),
            Field::Transfer | Field::Refund | Field::Splits | Field::Finance => {}
        }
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
    pub event: Option<&'a str>,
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
    let event = text(raw.event, "event")?;
    if event
        .as_ref()
        .is_some_and(|e| e.chars().count() > MAX_EVENT_LEN)
    {
        return Err(format!(
            "event cannot be longer than {MAX_EVENT_LEN} characters"
        ));
    }
    Ok(Patch {
        kind: raw.kind,
        category,
        merchant_id: text(raw.merchant_id, "merchantId")?,
        tags,
        beneficiary_person_id: text(raw.beneficiary_person_id, "beneficiaryPersonId")?,
        essential: raw.essential,
        business: raw.business,
        event,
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
        Field::Event => e.event.is_some(),
        Field::Transfer => e.transfer_txn_id.is_some(),
        Field::Refund => e.refund_of_txn_id.is_some(),
        Field::Splits => !e.splits.is_empty(),
        Field::Finance => e.finance_link.is_some(),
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
        Field::Event => e.event = p.event.clone(),
        // Set by `household::links` only; a patch never carries them.
        Field::Transfer | Field::Refund | Field::Splits | Field::Finance => {}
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
/// or a kind that a link pins ([`pinned_kind`]). A field already holding the same value and provenance is neither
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
        if locked || pinned {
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
            event: Some("  Japan 2026 "),
            merchant_id: Some(" m1 "),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(p.category.as_deref(), Some("food.groceries"));
        assert_eq!(p.tags, Some(vec!["jetty build".to_string()]));
        assert_eq!(p.event.as_deref(), Some("Japan 2026"));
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
            event: Some(""),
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
        let long_event = "e".repeat(MAX_EVENT_LEN + 1);
        assert!(bad(RawPatch {
            event: Some(&long_event),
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
                event: Some("Trip".into()),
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
                event: Some("Trip".into()),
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
        assert_eq!(e.event, None);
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
                    event: Some("x".into()),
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
}
