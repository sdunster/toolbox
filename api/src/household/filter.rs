//! A transaction listing's filter (`householdTransactions(filter:)`): what
//! a client needs to find the transaction a receipt belongs to in one
//! call instead of paging a month and scanning it.
//!
//! Pure: [`TxnFilter::matches`] looks at one row and whether it has a
//! receipt (the caller reads that once, instance-wide).

use crate::db::HouseholdTxn;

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
        })
    }

    /// Whether the filter asks for anything at all.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
            && self.min_amount_cents.is_none()
            && self.max_amount_cents.is_none()
            && self.merchant_id.is_none()
            && self.has_receipt.is_none()
    }

    /// Whether any condition needs to know about receipts.
    pub fn needs_receipts(&self) -> bool {
        self.has_receipt.is_some()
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
