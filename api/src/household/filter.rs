//! A transaction listing's filter (`householdTransactions(filter:)`): what
//! a client needs to find the transaction a receipt belongs to in one
//! call instead of paging a month and scanning it.
//!
//! Pure: [`TxnFilter::matches`] looks at one row and whether it has a
//! receipt (the caller reads that once, instance-wide).

use crate::db::{HouseholdTxn, TxnKind};
use crate::household::issues::{self, Issue};

/// The most words a description filter may have.
pub const MAX_FILTER_WORDS: usize = 8;

/// Every condition given must hold.
#[derive(Clone, Debug, Default)]
pub struct TxnFilter {
    /// Uppercased words that must each appear in the description or the
    /// bank's merchant name.
    words: Vec<String>,
    /// Bounds on the amount's magnitude (its sign is ignored: a purchase
    /// and its refund both match `5000`).
    pub min_amount_cents: Option<i64>,
    pub max_amount_cents: Option<i64>,
    /// The merchant (enrichment) the transaction was given.
    pub merchant_id: Option<String>,
    /// Whether the transaction has a (live) receipt.
    pub has_receipt: Option<bool>,
    /// The kind it was given.
    pub kind: Option<TxnKind>,
    /// A category id (`food.groceries`), or a group (`food`) for every
    /// category in it. A split transaction matches when any part does.
    pub category: Option<String>,
    /// An event's id; a split transaction matches when any part has it.
    pub event_id: Option<String>,
    /// Who it was for; a split transaction matches when any part was.
    pub beneficiary_person_id: Option<String>,
    /// The statement import that added it.
    pub batch_id: Option<String>,
    /// `true`: money in only; `false`: money out only.
    pub money_in: Option<bool>,
    /// `true`: only those with a value still waiting for a person's yes.
    pub unconfirmed: Option<bool>,
    /// `true`: only those flagged for follow-up.
    pub flagged: Option<bool>,
    /// `true`: only provisional ones; `false`: only the bank's.
    pub provisional: Option<bool>,
    /// Only those with this issue (`household::issues`).
    pub issue: Option<Issue>,
    /// For [`Issue::Unconverted`]: the earliest date with an AUD/USD rate
    /// on or before it; `None` when the instance has none. Set by the
    /// caller, which reads the rates.
    pub usd_rates_from: Option<String>,
}

impl TxnFilter {
    /// A filter from its parts, refusing nonsense (negative or reversed
    /// bounds, too many words).
    pub fn new(
        description_contains: Option<&str>,
        min_amount_cents: Option<i64>,
        max_amount_cents: Option<i64>,
        merchant_id: Option<&str>,
        has_receipt: Option<bool>,
    ) -> Result<Self, String> {
        let words: Vec<String> = description_contains
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_uppercase)
            .collect();
        if words.len() > MAX_FILTER_WORDS {
            return Err(format!(
                "descriptionContains takes at most {MAX_FILTER_WORDS} words"
            ));
        }
        for (name, v) in [
            ("minAmountCents", min_amount_cents),
            ("maxAmountCents", max_amount_cents),
        ] {
            if v.is_some_and(|v| v < 0) {
                return Err(format!(
                    "{name} is a magnitude and can't be negative: a purchase's -4210 is 4210"
                ));
            }
        }
        if let (Some(lo), Some(hi)) = (min_amount_cents, max_amount_cents)
            && lo > hi
        {
            return Err("minAmountCents is more than maxAmountCents".into());
        }
        Ok(Self {
            words,
            min_amount_cents,
            max_amount_cents,
            merchant_id: merchant_id.map(str::to_string),
            has_receipt,
            ..Default::default()
        })
    }

    /// Whether the filter asks for anything at all.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
            && self.min_amount_cents.is_none()
            && self.max_amount_cents.is_none()
            && self.merchant_id.is_none()
            && self.has_receipt.is_none()
            && self.kind.is_none()
            && self.category.is_none()
            && self.event_id.is_none()
            && self.beneficiary_person_id.is_none()
            && self.batch_id.is_none()
            && self.money_in.is_none()
            && self.unconfirmed.is_none()
            && self.flagged.is_none()
            && self.provisional.is_none()
            && self.issue.is_none()
    }

    /// Whether any condition needs to know about receipts.
    pub fn needs_receipts(&self) -> bool {
        self.has_receipt.is_some() || self.issue == Some(Issue::MissingReceipt)
    }

    pub fn matches(&self, txn: &HouseholdTxn, has_receipt: bool) -> bool {
        if let Some(want) = self.has_receipt
            && want != has_receipt
        {
            return false;
        }
        let amount = txn.amount_cents.unsigned_abs();
        if self
            .min_amount_cents
            .is_some_and(|lo| amount < lo.unsigned_abs())
            || self
                .max_amount_cents
                .is_some_and(|hi| amount > hi.unsigned_abs())
        {
            return false;
        }
        if let Some(m) = &self.merchant_id
            && txn.enrichment.merchant_id.as_deref() != Some(m.as_str())
        {
            return false;
        }
        let e = &txn.enrichment;
        if self.kind.is_some() && e.kind != self.kind {
            return false;
        }
        if let Some(c) = &self.category
            && !any_value(
                txn,
                |p| p.category.as_deref(),
                e.category.as_deref(),
                |v| category_matches(v, c),
            )
        {
            return false;
        }
        if let Some(id) = &self.event_id
            && !any_value(
                txn,
                |p| p.event_id.as_deref(),
                e.event_id.as_deref(),
                |v| v == id,
            )
        {
            return false;
        }
        if let Some(id) = &self.beneficiary_person_id
            && !any_value(
                txn,
                |p| p.beneficiary_person_id.as_deref(),
                e.beneficiary_person_id.as_deref(),
                |v| v == id,
            )
        {
            return false;
        }
        if let Some(b) = &self.batch_id
            && (txn.manual.is_some() || &txn.batch_id != b)
        {
            return false;
        }
        if let Some(want) = self.money_in
            && want != (txn.amount_cents > 0)
        {
            return false;
        }
        if let Some(want) = self.unconfirmed
            && want != e.prov.values().any(|p| !p.confirmed)
        {
            return false;
        }
        if let Some(want) = self.flagged
            && want != e.follow_up.is_some()
        {
            return false;
        }
        if let Some(want) = self.provisional
            && want != txn.is_provisional()
        {
            return false;
        }
        if let Some(issue) = self.issue
            && !issues::has_issue(
                txn,
                issue,
                issues::Context {
                    has_receipt,
                    usd_rates_from: self.usd_rates_from.as_deref(),
                },
            )
        {
            return false;
        }
        if !self.words.is_empty() {
            let merchant = txn.bank_merchant.as_deref().unwrap_or_default();
            let haystack = format!(
                "{} {}",
                txn.description_norm.to_uppercase(),
                merchant.to_uppercase()
            );
            if !self.words.iter().all(|w| haystack.contains(w.as_str())) {
                return false;
            }
        }
        true
    }
}

/// Whether `id` is the category `want`, or in the group `want` when that
/// has no dot.
fn category_matches(id: &str, want: &str) -> bool {
    if want.contains('.') {
        id == want
    } else {
        id.split_once('.').is_some_and(|(group, _)| group == want)
    }
}

/// Whether the transaction's own value, or any split part's (a part
/// without one has the transaction's), passes `test`.
fn any_value<'a>(
    txn: &'a HouseholdTxn,
    part_value: impl Fn(&'a crate::db::EnrichmentPatch) -> Option<&'a str>,
    own: Option<&'a str>,
    test: impl Fn(&str) -> bool,
) -> bool {
    let splits = &txn.enrichment.splits;
    if splits.is_empty() {
        return own.is_some_and(&test);
    }
    splits
        .iter()
        .any(|p| part_value(&p.values).or(own).is_some_and(&test))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txn(amount: i64, desc: &str, merchant: Option<&str>) -> HouseholdTxn {
        HouseholdTxn {
            id: "t".into(),
            instance_id: "i".into(),
            account_id: Some("a".into()),
            posted_date: "2026-12-01".into(),
            posted_key: "2026-12-01#0000".into(),
            amount_cents: amount,
            currency: "AUD".into(),
            raw_description: desc.into(),
            description_norm: crate::household::statement::normalize_description(desc),
            balance_after_cents: None,
            bank_txn_type: None,
            bank_category: None,
            bank_merchant: merchant.map(str::to_string),
            fingerprint: String::new(),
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

    #[test]
    fn matches_every_condition_given() {
        let t = txn(-4210, "EFTPOS  Bunnings Warehouse 123", Some("Bunnings"));
        let f = |d, lo, hi, r| TxnFilter::new(d, lo, hi, None, r).unwrap();
        assert!(f(None, None, None, None).matches(&t, false));
        assert!(f(Some("bunnings 123"), None, None, None).matches(&t, false));
        assert!(!f(Some("bunnings officeworks"), None, None, None).matches(&t, false));
        // The sign is ignored and the bounds are inclusive.
        assert!(f(None, Some(4210), Some(4210), None).matches(&t, false));
        assert!(!f(None, Some(4211), None, None).matches(&t, false));
        assert!(!f(None, None, Some(4209), None).matches(&t, false));
        assert!(f(None, None, None, Some(false)).matches(&t, false));
        assert!(!f(None, None, None, Some(true)).matches(&t, false));
        assert!(f(None, None, None, Some(true)).matches(&t, true));
    }

    #[test]
    fn merchant_matches_by_id() {
        let mut t = txn(-100, "x", None);
        t.enrichment.merchant_id = Some("m1".into());
        let f = TxnFilter::new(None, None, None, Some("m1"), None).unwrap();
        assert!(f.matches(&t, false));
        t.enrichment.merchant_id = None;
        assert!(!f.matches(&t, false));
    }

    #[test]
    fn category_matches_an_id_or_a_group_and_any_split_part() {
        let mut t = txn(-100, "x", None);
        t.enrichment.category = Some("food.groceries".into());
        let f = |c: &str| TxnFilter {
            category: Some(c.into()),
            ..Default::default()
        };
        assert!(f("food.groceries").matches(&t, false));
        assert!(f("food").matches(&t, false));
        assert!(!f("food.eating_out").matches(&t, false));
        assert!(!f("foo").matches(&t, false));
        // A part with its own category matches; one without has the
        // transaction's.
        t.enrichment.splits = vec![
            crate::db::TxnSplit {
                amount_cents: -60,
                values: crate::db::EnrichmentPatch {
                    category: Some("shopping.gifts".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            crate::db::TxnSplit {
                amount_cents: -40,
                ..Default::default()
            },
        ];
        assert!(f("shopping").matches(&t, false));
        assert!(f("food.groceries").matches(&t, false));
        t.enrichment.splits[1].values.category = Some("health.pharmacy".into());
        assert!(!f("food.groceries").matches(&t, false));
    }

    #[test]
    fn status_conditions() {
        let mut t = txn(-100, "x", None);
        let f = |g: fn(&mut TxnFilter)| {
            let mut f = TxnFilter::default();
            g(&mut f);
            f
        };
        assert!(f(|f| f.money_in = Some(false)).matches(&t, false));
        assert!(!f(|f| f.money_in = Some(true)).matches(&t, false));
        assert!(!f(|f| f.kind = Some(TxnKind::Spend)).matches(&t, false));
        t.enrichment.kind = Some(TxnKind::Spend);
        assert!(f(|f| f.kind = Some(TxnKind::Spend)).matches(&t, false));
        assert!(f(|f| f.batch_id = Some("b".into())).matches(&t, false));
        assert!(!f(|f| f.batch_id = Some("c".into())).matches(&t, false));
        assert!(f(|f| f.unconfirmed = Some(false)).matches(&t, false));
        t.enrichment.prov.insert(
            "kind".into(),
            crate::db::FieldProvenance {
                source: crate::db::EnrichmentSource::Llm,
                confidence: 90,
                confirmed: false,
                rule_id: None,
            },
        );
        assert!(f(|f| f.unconfirmed = Some(true)).matches(&t, false));
        assert!(!f(|f| f.flagged = Some(true)).matches(&t, false));
        assert!(f(|f| f.provisional = Some(false)).matches(&t, false));
        assert!(!f(|f| f.provisional = Some(true)).matches(&t, false));
        assert!(!f(|f| f.event_id = Some("e".into())).matches(&t, false));
    }

    #[test]
    fn refuses_nonsense() {
        assert!(TxnFilter::new(None, Some(-1), None, None, None).is_err());
        assert!(TxnFilter::new(None, Some(5), Some(4), None, None).is_err());
        assert!(TxnFilter::new(Some("a b c d e f g h i"), None, None, None, None).is_err());
        assert!(
            TxnFilter::new(None, None, None, None, None)
                .unwrap()
                .is_empty()
        );
    }
}
