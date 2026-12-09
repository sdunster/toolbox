//! Rules: "transactions like this mean that", decided once and applied by
//! code. Pure — no I/O.
//!
//! A [`db::HouseholdRule`] is a matcher ([`db::RuleMatch`], every condition
//! given must hold) plus the enrichment values it sets. Rules run in
//! [`sort`] order — lowest `priority` first — and **per field the first
//! matching rule wins**, so a specific rule placed ahead of a general one
//! overrides just the fields it sets.
//!
//! Rule values are written as source `rule` through
//! [`enrich::apply_sourced`]: they replace an AI client's unconfirmed
//! guess, never anything a person set or confirmed, and applying the same
//! rules twice changes nothing. Changing or disabling a rule does **not**
//! take back values it already set — a later run only overwrites a field
//! when some rule still sets it.

use crate::db::{
    EnrichmentPatch, EnrichmentSource, FieldProvenance, HouseholdRule, HouseholdRuleFields,
    HouseholdTxn, RuleMatch, TxnEnrichment,
};
use crate::household::enrich::{self, Field, Proposed};
use crate::household::statement;

pub const MAX_RULE_NAME_LEN: usize = 80;
pub const MAX_RULES: usize = 500;
/// Shorter than this and a `description_contains` matches by accident.
pub const MIN_CONTAINS_LEN: usize = 3;
pub const MAX_CONTAINS_LEN: usize = 100;
pub const DEFAULT_PRIORITY: i32 = 100;
pub const MAX_PRIORITY: i32 = 10_000;
/// A rule is a person's standing decision, so its values are certain.
const RULE_CONFIDENCE: u8 = 100;

/// A rule's matcher as it arrives, before validation.
#[derive(Clone, Debug, Default)]
pub struct RawMatch<'a> {
    pub description_contains: Option<&'a str>,
    pub bank_txn_type: Option<&'a str>,
    pub bank_category: Option<&'a str>,
    pub account_id: Option<&'a str>,
    pub amount_min_cents: Option<i64>,
    pub amount_max_cents: Option<i64>,
}

fn exact(raw: Option<&str>, what: &str) -> Result<Option<String>, String> {
    match raw.map(statement::normalize_description) {
        None => Ok(None),
        Some(s) if s.is_empty() => Err(format!("{what} can't be blank — leave it out instead")),
        Some(s) if s.chars().count() > MAX_CONTAINS_LEN => {
            Err(format!("{what} is at most {MAX_CONTAINS_LEN} characters"))
        }
        Some(s) => Ok(Some(s)),
    }
}

/// Normalise a matcher the way transactions are normalised, and refuse one
/// that would match everything. `account_id` is checked by the caller.
pub fn validate_match(raw: &RawMatch<'_>) -> Result<RuleMatch, String> {
    let description_contains = exact(raw.description_contains, "descriptionContains")?;
    if let Some(d) = &description_contains
        && d.chars().count() < MIN_CONTAINS_LEN
    {
        return Err(format!(
            "descriptionContains needs at least {MIN_CONTAINS_LEN} characters"
        ));
    }
    let m = RuleMatch {
        description_contains,
        bank_txn_type: exact(raw.bank_txn_type, "bankTxnType")?,
        bank_category: exact(raw.bank_category, "bankCategory")?,
        account_id: match raw.account_id.map(str::trim) {
            Some("") => return Err("accountId can't be blank — leave it out instead".into()),
            other => other.map(str::to_string),
        },
        amount_min_cents: raw.amount_min_cents,
        amount_max_cents: raw.amount_max_cents,
    };
    if let (Some(min), Some(max)) = (m.amount_min_cents, m.amount_max_cents)
        && min > max
    {
        return Err("amountMinCents must be at most amountMaxCents".into());
    }
    if m == RuleMatch::default() {
        return Err("A rule needs at least one condition to match on".into());
    }
    // An account alone would stamp every transaction of the account.
    if m.description_contains.is_none() && m.bank_txn_type.is_none() && m.bank_category.is_none() {
        return Err(
            "A rule must match on the description, the bank's type or the bank's category — \
             an account or an amount alone is too broad"
                .into(),
        );
    }
    Ok(m)
}

/// Build a rule's fields from a validated matcher and patch.
pub fn validate_rule(
    name: &str,
    priority: Option<i32>,
    disabled: bool,
    matcher: RuleMatch,
    set: EnrichmentPatch,
) -> Result<HouseholdRuleFields, String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("A rule needs a name".into());
    }
    if name.chars().count() > MAX_RULE_NAME_LEN {
        return Err(format!(
            "A rule's name is at most {MAX_RULE_NAME_LEN} characters"
        ));
    }
    let priority = priority.unwrap_or(DEFAULT_PRIORITY);
    if !(0..=MAX_PRIORITY).contains(&priority) {
        return Err(format!("priority is 0 to {MAX_PRIORITY}"));
    }
    if set.fields().is_empty() {
        return Err("A rule must set at least one field".into());
    }
    // A rule applies to transactions on many dates, so fixed days can't be
    // right for all of them.
    if set.spread.as_ref().is_some_and(|s| s.dates().is_some()) {
        return Err(
            "A rule's spread is a number of months from each transaction's date, not fixed dates"
                .into(),
        );
    }
    Ok(HouseholdRuleFields {
        name,
        priority,
        disabled,
        matcher,
        set,
    })
}

/// Whether every condition of `m` holds for `txn`.
pub fn matches(m: &RuleMatch, txn: &HouseholdTxn) -> bool {
    let same = |want: &Option<String>, have: &Option<String>| match want {
        None => true,
        Some(w) => have
            .as_deref()
            .is_some_and(|h| statement::normalize_description(h) == *w),
    };
    // A rule is about how a bank words things; a provisional transaction's
    // description is whatever its receipt's reader wrote.
    txn.manual.is_none()
        && m.description_contains
            .as_deref()
            .is_none_or(|d| txn.description_norm.contains(d))
        && same(&m.bank_txn_type, &txn.bank_txn_type)
        && same(&m.bank_category, &txn.bank_category)
        && m.account_id
            .as_deref()
            .is_none_or(|a| txn.account_id.as_deref() == Some(a))
        && m.amount_min_cents.is_none_or(|min| txn.amount_cents >= min)
        && m.amount_max_cents.is_none_or(|max| txn.amount_cents <= max)
}

/// The order rules run in: priority, then oldest first, then id.
pub fn sort(rules: &mut [HouseholdRule]) {
    rules.sort_by(|a, b| {
        (a.fields.priority, a.created_at, &a.id).cmp(&(b.fields.priority, b.created_at, &b.id))
    });
}

/// What the enabled rules (already [`sort`]ed) say about `txn`: for each
/// field, the first matching rule's value, and which rule that was.
pub fn evaluate(
    rules: &[HouseholdRule],
    txn: &HouseholdTxn,
) -> (EnrichmentPatch, Vec<(Field, String)>) {
    let mut patch = EnrichmentPatch::default();
    let mut from = Vec::new();
    for rule in rules {
        if rule.fields.disabled || !matches(&rule.fields.matcher, txn) {
            continue;
        }
        for field in rule.fields.set.fields() {
            if from.iter().any(|(f, _)| *f == field) {
                continue;
            }
            patch.copy_field(field, &rule.fields.set);
            from.push((field, rule.id.clone()));
        }
    }
    (patch, from)
}

/// Apply the rules to one transaction's current enrichment.
pub fn apply(rules: &[HouseholdRule], txn: &HouseholdTxn, current: &TxnEnrichment) -> Proposed {
    let (mut patch, from) = evaluate(rules, txn);
    // A rule's spread is months from each transaction's own date. One that
    // can't be resolved is left as it is, and `apply_sourced` skips it.
    let _ = patch.resolve_spread(&txn.posted_date);
    enrich::apply_sourced(current, &patch, |field| FieldProvenance {
        source: EnrichmentSource::Rule,
        confidence: RULE_CONFIDENCE,
        confirmed: false,
        rule_id: from
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, id)| id.clone()),
    })
}

/// Enrich transactions that are about to be written for the first time.
pub fn enrich_new(rules: &[HouseholdRule], txns: &mut [HouseholdTxn]) {
    if rules.is_empty() {
        return;
    }
    for txn in txns {
        txn.enrichment = apply(rules, txn, &txn.enrichment).enrichment;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::TxnKind;

    fn txn(desc: &str, amount: i64) -> HouseholdTxn {
        HouseholdTxn {
            id: "t".into(),
            instance_id: "i".into(),
            account_id: Some("acct".into()),
            posted_date: "2026-01-09".into(),
            posted_key: "2026-01-09#0000".into(),
            amount_cents: amount,
            currency: "AUD".into(),
            raw_description: desc.into(),
            description_norm: statement::normalize_description(desc),
            balance_after_cents: None,
            bank_txn_type: Some("EFTPOS DEBIT".into()),
            bank_category: Some("Groceries".into()),
            bank_merchant: None,
            fingerprint: "f".into(),
            fingerprint_version: 1,
            occurrence_idx: 0,
            batch_id: "b".into(),
            line_no: 2,
            created_at: 0,
            superseded_at: None,
            superseded_by: None,
            manual: None,
            matched: None,
            enrichment: Default::default(),
            enrichment_version: 0,
        }
    }

    fn rule(id: &str, priority: i32, m: RawMatch<'_>, set: EnrichmentPatch) -> HouseholdRule {
        HouseholdRule {
            id: id.into(),
            instance_id: "i".into(),
            fields: validate_rule(id, Some(priority), false, validate_match(&m).unwrap(), set)
                .unwrap(),
            created_at: 0,
            updated_at: 0,
        }
    }

    fn contains(d: &str) -> RawMatch<'_> {
        RawMatch {
            description_contains: Some(d),
            ..Default::default()
        }
    }

    #[test]
    fn validates_a_matcher() {
        let m = validate_match(&RawMatch {
            description_contains: Some("  woolworths   metro "),
            bank_category: Some("groceries"),
            amount_max_cents: Some(-1),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(m.description_contains.as_deref(), Some("WOOLWORTHS METRO"));
        assert_eq!(m.bank_category.as_deref(), Some("GROCERIES"));

        let bad = |m: RawMatch| validate_match(&m).is_err();
        assert!(bad(RawMatch::default()));
        assert!(bad(contains("ab")));
        assert!(bad(contains("   ")));
        // An account or an amount alone is too broad.
        assert!(bad(RawMatch {
            account_id: Some("acct"),
            amount_min_cents: Some(0),
            ..Default::default()
        }));
        assert!(bad(RawMatch {
            description_contains: Some("woolworths"),
            amount_min_cents: Some(10),
            amount_max_cents: Some(5),
            ..Default::default()
        }));
        assert!(bad(RawMatch {
            bank_category: Some("Groceries"),
            account_id: Some(" "),
            ..Default::default()
        }));
    }

    #[test]
    fn validates_a_rule() {
        let m = validate_match(&contains("woolworths")).unwrap();
        let set = EnrichmentPatch {
            kind: Some(TxnKind::Spend),
            ..Default::default()
        };
        let r = validate_rule("  Woolies   shop ", None, false, m.clone(), set.clone()).unwrap();
        assert_eq!(
            (r.name.as_str(), r.priority),
            ("Woolies shop", DEFAULT_PRIORITY)
        );
        assert!(validate_rule(" ", None, false, m.clone(), set.clone()).is_err());
        assert!(validate_rule("x", Some(-1), false, m.clone(), set.clone()).is_err());
        assert!(validate_rule("x", Some(MAX_PRIORITY + 1), false, m.clone(), set).is_err());
        assert!(validate_rule("x", None, false, m, EnrichmentPatch::default()).is_err());
    }

    #[test]
    fn every_condition_must_hold() {
        let t = txn("Woolworths 1234  Sydney", -4_500);
        let m = |raw: RawMatch| matches(&validate_match(&raw).unwrap(), &t);
        assert!(m(contains("woolworths 1234")));
        assert!(!m(contains("coles")));
        assert!(m(RawMatch {
            bank_txn_type: Some("eftpos debit"),
            bank_category: Some("GROCERIES"),
            account_id: Some("acct"),
            amount_min_cents: Some(-4_500),
            amount_max_cents: Some(-4_500),
            ..Default::default()
        }));
        for raw in [
            RawMatch {
                bank_category: Some("Fuel"),
                ..Default::default()
            },
            RawMatch {
                bank_category: Some("Groceries"),
                account_id: Some("other"),
                ..Default::default()
            },
            RawMatch {
                bank_category: Some("Groceries"),
                amount_min_cents: Some(0),
                ..Default::default()
            },
            RawMatch {
                bank_category: Some("Groceries"),
                amount_max_cents: Some(-5_000),
                ..Default::default()
            },
        ] {
            assert!(!m(raw));
        }
        // A transaction with no bank category matches no category rule.
        let mut bare = t.clone();
        bare.bank_category = None;
        assert!(!matches(
            &validate_match(&RawMatch {
                bank_category: Some("Groceries"),
                ..Default::default()
            })
            .unwrap(),
            &bare
        ));
    }

    #[test]
    fn the_first_matching_rule_wins_each_field() {
        let general = rule(
            "general",
            100,
            RawMatch {
                bank_category: Some("Groceries"),
                ..Default::default()
            },
            EnrichmentPatch {
                kind: Some(TxnKind::Spend),
                category: Some("food.groceries".into()),
                essential: Some(true),
                ..Default::default()
            },
        );
        let specific = rule(
            "specific",
            10,
            contains("bws"),
            EnrichmentPatch {
                category: Some("food.alcohol".into()),
                ..Default::default()
            },
        );
        let mut disabled = rule(
            "disabled",
            1,
            contains("bws"),
            EnrichmentPatch {
                kind: Some(TxnKind::Fee),
                ..Default::default()
            },
        );
        disabled.fields.disabled = true;
        let mut rules = vec![general, specific, disabled];
        sort(&mut rules);
        assert_eq!(rules[0].id, "disabled");
        assert_eq!(rules[1].id, "specific");

        let t = txn("BWS 99 Sydney", -3_000);
        let out = apply(&rules, &t, &TxnEnrichment::default());
        assert_eq!(out.enrichment.kind, Some(TxnKind::Spend));
        assert_eq!(out.enrichment.category.as_deref(), Some("food.alcohol"));
        assert_eq!(out.enrichment.essential, Some(true));
        assert_eq!(
            out.enrichment.prov["category"].rule_id.as_deref(),
            Some("specific")
        );
        assert_eq!(
            out.enrichment.prov["kind"].rule_id.as_deref(),
            Some("general")
        );
        assert_eq!(out.enrichment.prov["kind"].source, EnrichmentSource::Rule);
        // Running them again changes nothing.
        let again = apply(&rules, &t, &out.enrichment);
        assert!(again.applied.is_empty() && again.skipped.is_empty());

        // Nothing matches: nothing is set.
        let other = txn("Shell Coles Express", -6_000);
        let mut other = other;
        other.bank_category = Some("Fuel".into());
        assert!(
            apply(&rules, &other, &TxnEnrichment::default())
                .enrichment
                .is_empty()
        );

        // New transactions are enriched before they're written.
        let mut fresh = vec![t.clone(), other];
        enrich_new(&rules, &mut fresh);
        assert_eq!(fresh[0].enrichment, out.enrichment);
        assert!(fresh[1].enrichment.is_empty());
    }

    #[test]
    fn a_rules_spread_is_months_from_each_transactions_date() {
        use crate::db::{SpreadSpec, TxnSpread};
        let set = |spread: SpreadSpec| EnrichmentPatch {
            spread: Some(spread),
            ..Default::default()
        };
        let matcher = || RawMatch {
            description_contains: Some("NRMA"),
            ..Default::default()
        };
        let months = |months, backward| SpreadSpec::Months { months, backward };
        let rules = [rule("r1", 100, matcher(), set(months(12, false)))];
        let t = txn("NRMA INSURANCE", -180_000);
        let p = apply(&rules, &t, &t.enrichment);
        assert_eq!(p.applied, [Field::Spread]);
        assert_eq!(
            p.enrichment.spread,
            Some(TxnSpread {
                from: "2026-01-09".into(),
                to: "2027-01-08".into(),
            })
        );
        assert_eq!(p.enrichment.prov["spread"].rule_id.as_deref(), Some("r1"));
        // Applying it again changes nothing.
        assert!(apply(&rules, &t, &p.enrichment).applied.is_empty());

        // In arrears: the three months up to the payment.
        let rules = [rule("r2", 100, matcher(), set(months(3, true)))];
        assert_eq!(
            apply(&rules, &t, &t.enrichment).enrichment.spread,
            Some(TxnSpread {
                from: "2025-10-10".into(),
                to: "2026-01-09".into(),
            })
        );

        // Fixed dates can't be right for every transaction a rule matches.
        let fixed = set(SpreadSpec::Dates(TxnSpread {
            from: "2026-01-01".into(),
            to: "2026-12-31".into(),
        }));
        assert!(
            validate_rule("r", None, false, validate_match(&matcher()).unwrap(), fixed).is_err()
        );
    }
}
