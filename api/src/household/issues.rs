//! What about a transaction still needs a person's (or an AI client's)
//! attention: the "needs tweaking" checks behind
//! `householdTransactions(filter: { issue })` and
//! `householdTransactionIssueCounts`.
//!
//! Pure: [`issues`] looks at one row plus the two facts it can't know by
//! itself — whether the transaction has a receipt, and from when the
//! instance has an AUD/USD rate.
//!
//! **A check is dismissed with a tag**, so nothing new is stored: `no-link`
//! (an unlinked transfer, refund or business expense that is right as it
//! is), `no-receipt` and `no-spread`. A transfer to an account nobody
//! imports is better given the category `transfer.external`, which also
//! drops it from [`Issue::UnlinkedTransfer`].

use crate::db::{HouseholdTxn, TxnKind};

/// The spending categories a receipt is expected for, at
/// [`RECEIPT_MIN_CENTS`] or more: warranties, tax claims and insurance
/// claims. Anything marked business is expected to have one too.
pub const RECEIPT_CATEGORIES: &[&str] = &[
    "shopping.electronics",
    "housing.furnishings",
    "housing.tools",
    "housing.garden_equipment",
    "housing.improvements",
    "housing.maintenance",
    "health.medical",
    "health.dental",
    "health.pharmacy",
    "personal.education",
    "kids.education",
    "transport.vehicle_maintenance",
    "financial.accounting",
    "personal.donations",
    "travel.flights",
    "travel.accommodation",
    "business.expenses",
];

/// The smallest amount (a magnitude, in the transaction's currency) a
/// receipt is expected for.
pub const RECEIPT_MIN_CENTS: i64 = 10_000;

/// The spending categories that are usually paid for a period — a year's
/// insurance, a quarter's water — and so expected to be spread, at
/// [`SPREAD_MIN_CENTS`] or more (which leaves out monthly premiums).
pub const SPREAD_CATEGORIES: &[&str] = &[
    "insurance.health",
    "insurance.home",
    "insurance.life",
    "insurance.vehicle",
    "insurance.other",
    "transport.registration",
    "housing.rates",
    "utilities.water",
    "financial.accounting",
];

/// The smallest amount (a magnitude) a spread is expected for.
pub const SPREAD_MIN_CENTS: i64 = 20_000;

/// The tags that dismiss a check.
pub const TAG_NO_LINK: &str = "no-link";
pub const TAG_NO_RECEIPT: &str = "no-receipt";
pub const TAG_NO_SPREAD: &str = "no-spread";

/// Something about a transaction that needs attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Issue {
    /// No kind yet: counted nowhere.
    NoKind,
    /// Spending (or a refund) with no category.
    NoCategory,
    /// A transfer not linked to its other side, unless it is
    /// `transfer.external` or tagged `no-link`.
    UnlinkedTransfer,
    /// Money in, as spending or a refund, not linked to the purchase it
    /// gives back, unless tagged `no-link`.
    UnlinkedRefund,
    /// Spending in a [`RECEIPT_CATEGORIES`] category (or business) of at
    /// least [`RECEIPT_MIN_CENTS`] with no receipt, unless tagged
    /// `no-receipt`.
    MissingReceipt,
    /// Spending in a [`SPREAD_CATEGORIES`] category of at least
    /// [`SPREAD_MIN_CENTS`] that isn't spread, unless tagged `no-spread`.
    NotSpread,
    /// Entered by hand and not yet matched to its bank transaction.
    Provisional,
    /// Another currency with neither an exact AUD amount nor a rate on or
    /// before its date: left out of the totals.
    Unconverted,
    /// Flagged for follow-up.
    Flagged,
    /// Business spending not linked to an expense in a finance instance,
    /// unless tagged `no-link`.
    BusinessUnlinked,
}

impl Issue {
    pub const ALL: [Issue; 10] = [
        Issue::NoKind,
        Issue::NoCategory,
        Issue::UnlinkedTransfer,
        Issue::UnlinkedRefund,
        Issue::MissingReceipt,
        Issue::NotSpread,
        Issue::Provisional,
        Issue::Unconverted,
        Issue::Flagged,
        Issue::BusinessUnlinked,
    ];
}

/// What [`issues`] needs to know beyond the row.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    /// The transaction has a live receipt.
    pub has_receipt: bool,
    /// The earliest date the instance has an AUD/USD rate on or before;
    /// `None` when it has none.
    pub usd_rates_from: Option<&'a str>,
}

/// Every issue `txn` has, in [`Issue::ALL`]'s order.
pub fn issues(txn: &HouseholdTxn, ctx: Context<'_>) -> Vec<Issue> {
    Issue::ALL
        .into_iter()
        .filter(|i| has_issue(txn, *i, ctx))
        .collect()
}

/// Whether `txn` has `issue`.
pub fn has_issue(txn: &HouseholdTxn, issue: Issue, ctx: Context<'_>) -> bool {
    let e = &txn.enrichment;
    let tagged = |t: &str| e.tags.iter().any(|x| x.eq_ignore_ascii_case(t));
    let magnitude = txn.amount_cents.abs();
    let spend = e.kind == Some(TxnKind::Spend);
    // The categories of the transaction and its parts (a part without
    // one has the transaction's).
    let categories: Vec<Option<&str>> = if e.splits.is_empty() {
        vec![e.category.as_deref()]
    } else {
        e.splits
            .iter()
            .map(|p| p.values.category.as_deref().or(e.category.as_deref()))
            .collect()
    };
    let in_list = |list: &[&str]| categories.iter().flatten().any(|c| list.contains(c));
    let business = e.business == Some(true)
        || e.splits
            .iter()
            .any(|p| p.values.business.or(e.business) == Some(true));
    match issue {
        Issue::NoKind => e.kind.is_none() && txn.amount_cents != 0,
        Issue::NoCategory => {
            matches!(e.kind, Some(TxnKind::Spend | TxnKind::Refund))
                && categories.iter().any(Option::is_none)
        }
        Issue::UnlinkedTransfer => {
            e.kind == Some(TxnKind::Transfer)
                && e.transfer_txn_id.is_none()
                && e.category.as_deref() != Some("transfer.external")
                && !tagged(TAG_NO_LINK)
        }
        Issue::UnlinkedRefund => {
            txn.amount_cents > 0
                && matches!(e.kind, Some(TxnKind::Spend | TxnKind::Refund))
                && e.refund_of_txn_id.is_none()
                && !tagged(TAG_NO_LINK)
        }
        Issue::MissingReceipt => {
            spend
                && txn.amount_cents < 0
                && magnitude >= RECEIPT_MIN_CENTS
                && (in_list(RECEIPT_CATEGORIES) || business)
                && !ctx.has_receipt
                && !tagged(TAG_NO_RECEIPT)
        }
        Issue::NotSpread => {
            spend
                && txn.amount_cents < 0
                && magnitude >= SPREAD_MIN_CENTS
                && in_list(SPREAD_CATEGORIES)
                && e.spread.is_none()
                && e.splits.iter().all(|p| p.values.spread.is_none())
                && !tagged(TAG_NO_SPREAD)
        }
        Issue::Provisional => txn.is_provisional(),
        Issue::Unconverted => {
            txn.currency != "AUD"
                && e.aud_cents.is_none()
                && !(txn.currency == "USD"
                    && ctx
                        .usd_rates_from
                        .is_some_and(|from| txn.posted_date.as_str() >= from))
        }
        Issue::Flagged => e.follow_up.is_some(),
        Issue::BusinessUnlinked => {
            spend
                && txn.amount_cents < 0
                && business
                && e.finance_link.is_none()
                && !tagged(TAG_NO_LINK)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{EnrichmentPatch, TxnSplit, TxnSpread};

    fn txn(amount: i64, kind: Option<TxnKind>, category: Option<&str>) -> HouseholdTxn {
        let mut t = HouseholdTxn {
            id: "t".into(),
            instance_id: "i".into(),
            account_id: Some("a".into()),
            posted_date: "2026-06-01".into(),
            posted_key: "2026-06-01#0000".into(),
            amount_cents: amount,
            currency: "AUD".into(),
            raw_description: "X".into(),
            description_norm: "X".into(),
            balance_after_cents: None,
            bank_txn_type: None,
            bank_category: None,
            bank_merchant: None,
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
        };
        t.enrichment.kind = kind;
        t.enrichment.category = category.map(str::to_string);
        t
    }

    const NONE: Context<'static> = Context {
        has_receipt: false,
        usd_rates_from: Some("2023-01-03"),
    };

    #[test]
    fn every_listed_category_exists() {
        for id in RECEIPT_CATEGORIES.iter().chain(SPREAD_CATEGORIES) {
            assert_eq!(
                crate::household::category::canonical(id).map(|c| c.id),
                Some(*id),
                "{id}"
            );
        }
    }

    #[test]
    fn no_kind_and_no_category() {
        assert_eq!(issues(&txn(-500, None, None), NONE), vec![Issue::NoKind]);
        // A zero-amount notice line isn't worth asking about.
        assert!(issues(&txn(0, None, None), NONE).is_empty());
        assert_eq!(
            issues(&txn(-500, Some(TxnKind::Spend), None), NONE),
            vec![Issue::NoCategory]
        );
        assert!(issues(&txn(-500, Some(TxnKind::Income), None), NONE).is_empty());
        // A split with a part left uncategorised.
        let mut t = txn(-500, Some(TxnKind::Spend), None);
        t.enrichment.splits = vec![
            TxnSplit {
                amount_cents: -300,
                values: EnrichmentPatch {
                    category: Some("food.groceries".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            TxnSplit {
                amount_cents: -200,
                ..Default::default()
            },
        ];
        assert!(has_issue(&t, Issue::NoCategory, NONE));
        t.enrichment.category = Some("food.alcohol".into());
        assert!(!has_issue(&t, Issue::NoCategory, NONE));
    }

    #[test]
    fn unlinked_transfers_and_refunds() {
        let mut t = txn(-500, Some(TxnKind::Transfer), Some("transfer.internal"));
        assert!(has_issue(&t, Issue::UnlinkedTransfer, NONE));
        t.enrichment.transfer_txn_id = Some("u".into());
        assert!(!has_issue(&t, Issue::UnlinkedTransfer, NONE));
        let mut t = txn(-500, Some(TxnKind::Transfer), Some("transfer.external"));
        assert!(!has_issue(&t, Issue::UnlinkedTransfer, NONE));
        t.enrichment.category = None;
        t.enrichment.tags = vec!["No-Link".into()];
        assert!(!has_issue(&t, Issue::UnlinkedTransfer, NONE));

        let mut r = txn(500, Some(TxnKind::Refund), Some("food.groceries"));
        assert!(has_issue(&r, Issue::UnlinkedRefund, NONE));
        r.enrichment.refund_of_txn_id = Some("p".into());
        assert!(!has_issue(&r, Issue::UnlinkedRefund, NONE));
        // Money out is never an unlinked refund.
        assert!(!has_issue(
            &txn(-500, Some(TxnKind::Spend), None),
            Issue::UnlinkedRefund,
            NONE
        ));
    }

    #[test]
    fn missing_receipts_by_category_amount_or_business() {
        let t = txn(-10_000, Some(TxnKind::Spend), Some("shopping.electronics"));
        assert!(has_issue(&t, Issue::MissingReceipt, NONE));
        let with = Context {
            has_receipt: true,
            ..NONE
        };
        assert!(!has_issue(&t, Issue::MissingReceipt, with));
        // Under $100, or a category that doesn't call for one.
        let small = txn(-9_999, Some(TxnKind::Spend), Some("shopping.electronics"));
        assert!(!has_issue(&small, Issue::MissingReceipt, NONE));
        let mut g = txn(-50_000, Some(TxnKind::Spend), Some("food.groceries"));
        assert!(!has_issue(&g, Issue::MissingReceipt, NONE));
        // Anything business does.
        g.enrichment.business = Some(true);
        assert!(has_issue(&g, Issue::MissingReceipt, NONE));
        assert!(has_issue(&g, Issue::BusinessUnlinked, NONE));
        g.enrichment.tags = vec![TAG_NO_RECEIPT.into()];
        assert!(!has_issue(&g, Issue::MissingReceipt, NONE));
        // A transfer never needs one.
        let tr = txn(
            -50_000,
            Some(TxnKind::Transfer),
            Some("shopping.electronics"),
        );
        assert!(!has_issue(&tr, Issue::MissingReceipt, NONE));
    }

    #[test]
    fn not_spread() {
        let mut t = txn(-20_000, Some(TxnKind::Spend), Some("insurance.home"));
        assert!(has_issue(&t, Issue::NotSpread, NONE));
        let monthly = txn(-19_999, Some(TxnKind::Spend), Some("insurance.home"));
        assert!(!has_issue(&monthly, Issue::NotSpread, NONE));
        t.enrichment.spread = Some(TxnSpread {
            from: "2026-06-01".into(),
            to: "2027-05-31".into(),
        });
        assert!(!has_issue(&t, Issue::NotSpread, NONE));
        let mut tagged = txn(-90_000, Some(TxnKind::Spend), Some("utilities.water"));
        tagged.enrichment.tags = vec![TAG_NO_SPREAD.into()];
        assert!(!has_issue(&tagged, Issue::NotSpread, NONE));
    }

    #[test]
    fn unconverted() {
        let mut t = txn(-500, Some(TxnKind::Spend), Some("food.groceries"));
        assert!(!has_issue(&t, Issue::Unconverted, NONE));
        t.currency = "USD".into();
        assert!(!has_issue(&t, Issue::Unconverted, NONE));
        t.posted_date = "2022-12-30".into();
        assert!(has_issue(&t, Issue::Unconverted, NONE));
        let no_rates = Context {
            usd_rates_from: None,
            ..NONE
        };
        t.posted_date = "2026-06-01".into();
        assert!(has_issue(&t, Issue::Unconverted, no_rates));
        t.enrichment.aud_cents = Some(800);
        assert!(!has_issue(&t, Issue::Unconverted, no_rates));
    }
}
