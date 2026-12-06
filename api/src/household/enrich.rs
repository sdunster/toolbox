//! Enrichment: what a transaction *means* (its kind, category, merchant,
//! who it was for…), layered on top of the bank's facts, which never change.
//!
//! Every enrichment field carries its provenance — who set it (`rule`,
//! `llm`, `human`), how confident they were (0–100) and whether a person has
//! confirmed it. Two operations change it, both pure here:
//!
//! - [`apply_proposal`]: a rule or an AI client suggests values. **A
//!   proposal never overwrites a field a human set or confirmed** — that
//!   field is reported as skipped.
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
}

impl Field {
    pub const ALL: [Field; 8] = [
        Field::Kind,
        Field::Category,
        Field::Merchant,
        Field::Tags,
        Field::Beneficiary,
        Field::Essential,
        Field::Business,
        Field::Event,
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
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str() == s)
    }
}

/// Values to set: `None` leaves a field alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    pub kind: Option<TxnKind>,
    /// A canonical category id.
    pub category: Option<String>,
    pub merchant_id: Option<String>,
    pub tags: Option<Vec<String>>,
    pub beneficiary_person_id: Option<String>,
    pub essential: Option<bool>,
    pub business: Option<bool>,
    pub event: Option<String>,
}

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
            })
            .collect()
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
    }
}

fn unset(e: &mut TxnEnrichment, field: Field) {
    set(e, field, &Patch::default());
    e.prov.remove(field.as_str());
}

/// What [`apply_proposal`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposed {
    pub enrichment: TxnEnrichment,
    /// Fields the proposal set.
    pub applied: Vec<Field>,
    /// Fields left alone because a human set or confirmed them.
    pub skipped: Vec<Field>,
}

/// Apply a rule's or an AI client's suggestion (`source` is never `Human`
/// here — use [`apply_confirmation`]). Applied fields are unconfirmed.
pub fn apply_proposal(
    current: &TxnEnrichment,
    patch: &Patch,
    source: EnrichmentSource,
    confidence: u8,
) -> Proposed {
    let mut enrichment = current.clone();
    let mut applied = Vec::new();
    let mut skipped = Vec::new();
    for field in patch.fields() {
        let locked = current
            .prov
            .get(field.as_str())
            .is_some_and(|p| p.confirmed || p.source == EnrichmentSource::Human);
        if locked {
            skipped.push(field);
            continue;
        }
        set(&mut enrichment, field, patch);
        enrichment.prov.insert(
            field.as_str().to_string(),
            FieldProvenance {
                source,
                confidence: confidence.min(100),
                confirmed: false,
            },
        );
        applied.push(field);
    }
    Proposed {
        enrichment,
        applied,
        skipped,
    }
}

/// Apply a person's decision: `clear` removes fields, `patch` sets fields
/// as theirs, and every other field already set becomes confirmed (its
/// source kept). Returns the result and the fields that changed in any way.
/// A field in both `patch` and `clear` is an error.
pub fn apply_confirmation(
    current: &TxnEnrichment,
    patch: &Patch,
    clear: &[Field],
) -> Result<(TxnEnrichment, Vec<Field>), String> {
    let setting = patch.fields();
    if let Some(f) = clear.iter().find(|f| setting.contains(f)) {
        return Err(format!("{} is both set and cleared", f.as_str()));
    }
    let human = FieldProvenance {
        source: EnrichmentSource::Human,
        confidence: 100,
        confirmed: true,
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
            e.prov.insert(field.as_str().to_string(), human);
            changed.push(field);
        } else if is_set(&e, field) {
            let p = e.prov.entry(field.as_str().to_string()).or_insert(human);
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
            S::Llm,
            70,
        );
        assert_eq!(out.applied, [Field::Kind, Field::Category]);
        assert!(out.skipped.is_empty());
        assert_eq!(out.enrichment.kind, Some(TxnKind::Spend));
        let p = out.enrichment.prov["category"];
        assert_eq!((p.source, p.confidence, p.confirmed), (S::Llm, 70, false));
        // A later proposal replaces an unconfirmed one.
        let again = apply_proposal(
            &out.enrichment,
            &patch(TxnKind::Spend, "food.eating_out"),
            S::Rule,
            100,
        );
        assert_eq!(
            again.enrichment.category.as_deref(),
            Some("food.eating_out")
        );
        assert_eq!(again.enrichment.prov["category"].source, S::Rule);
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
        let out = apply_proposal(
            &confirmed,
            &patch(TxnKind::Spend, "food.groceries"),
            S::Llm,
            99,
        );
        assert_eq!(out.skipped, [Field::Kind]);
        assert_eq!(out.applied, [Field::Category]);
        assert_eq!(out.enrichment.kind, Some(TxnKind::Transfer));
        assert_eq!(out.enrichment.category.as_deref(), Some("food.groceries"));

        // Confirming an AI's value locks it too.
        let (locked, changed) =
            apply_confirmation(&out.enrichment, &Patch::default(), &[]).unwrap();
        assert_eq!(changed, [Field::Category]);
        let p = locked.prov["category"];
        assert_eq!((p.source, p.confirmed), (S::Llm, true));
        let out = apply_proposal(&locked, &patch(TxnKind::Fee, "other.misc"), S::Rule, 100);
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
            S::Llm,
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
    fn review_queue() {
        let empty = TxnEnrichment::default();
        assert_eq!(needs_review(&empty, 80), Some(ReviewReason::NoKind));
        let low =
            apply_proposal(&empty, &patch(TxnKind::Spend, "other.misc"), S::Llm, 60).enrichment;
        assert_eq!(needs_review(&low, 80), Some(ReviewReason::LowConfidence));
        assert_eq!(needs_review(&low, 60), None);
        let high =
            apply_proposal(&empty, &patch(TxnKind::Spend, "other.misc"), S::Llm, 90).enrichment;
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
            S::Llm,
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
}
