//! The spending summary: what a household spent over a period, grouped one
//! way, as a pure function over the transactions read whole.
//!
//! **Only `spend`, net of `refund`, is spending.** A transfer never is, and
//! fees, interest, tax, income and investments are totalled by kind beside
//! the spending, not inside it. The rules, in the order they apply:
//!
//! - A split transaction counts as its parts, each with the values that
//!   differ from the transaction's own.
//! - A link fixes the kind (`enrich::pinned_kind`): both sides of a linked
//!   transfer are transfers whatever else they say.
//! - A refund reduces spending in the period it is dated in. Where it has
//!   no category, merchant, beneficiary, event or business flag of its own
//!   it takes its linked purchase's, so it nets against the same group.
//! - Amounts are converted to AUD at the rate on or before the posted date
//!   (`fx`). A line with no rate is left out and reported in `unconverted`.
//!   **A transaction that carries its exact AUD amount** (`aud_cents`, off
//!   a receipt — `enrich::set_aud_amount`) uses that instead, rate or no
//!   rate; the parts of a split share it in proportion.
//! - `business` lines are the sole-trader business's, not the household's:
//!   totalled apart, in no group.
//! - A line with an `event` (a trip, a build) is spending, but not
//!   *baseline* spending.
//! - A `spend` or `refund` with a spread (`household::spread`) is counted
//!   over the days it covers, pro rata by day, as one line per calendar
//!   month — only the days inside the period, wherever the payment itself
//!   is dated. A part of a split uses its own spread, else the
//!   transaction's. The amount is converted once, at the posted date's
//!   rate, before it is divided. [`Basis::Paid`] turns this off: every
//!   payment on the day it was made. Other kinds are never spread.
//!
//! Nothing is dropped silently: transactions with no kind, spending with no
//! category, lines that couldn't be converted and transactions still in the
//! review queue are each reported, so a total can be read knowing how much
//! of the period it rests on. Spreading moves spending across the period's
//! edges, so that is reported too: what the period counts from payments
//! made before or after it, and what was paid in it but counted outside.

use std::collections::{BTreeMap, HashMap};

use super::{enrich, spread};
use crate::db::{HouseholdTxn, SpreadSpec, TxnEnrichment, TxnKind, TxnSpread};

/// The currency every figure is reported in.
pub const REPORT_CURRENCY: &str = "AUD";

/// When a payment's spending is counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Basis {
    /// Over the days it covers, when it has a spread; else when paid.
    #[default]
    Spread,
    /// On the day it was paid, spreads ignored.
    Paid,
}

/// The days a report covers, both inclusive, and how it counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub basis: Basis,
}

impl Period<'_> {
    fn holds(&self, date: &str) -> bool {
        self.from <= date && date <= self.to
    }
}

/// How spending is grouped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupBy {
    /// The category id (`food.groceries`).
    Category,
    /// The category's group (`food`).
    CategoryGroup,
    Merchant,
    /// Who it was for; no key means the household.
    Beneficiary,
    Account,
    /// `YYYY-MM` of the day the line is counted on: the posted date, or
    /// a spread's month.
    Month,
    Event,
}

/// Which spending lines count. Every condition given must hold.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    /// A category id, or a group (`food`) for every category in it.
    pub category: Option<String>,
    pub merchant_id: Option<String>,
    pub beneficiary_person_id: Option<String>,
    /// A household event's id.
    pub event_id: Option<String>,
}

/// One group's spending. `key` is `None` for lines with no value for the
/// grouping (no category, no merchant, the household as beneficiary…).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub key: Option<String>,
    /// Net of refunds; can be negative when a period holds only refunds.
    pub spend_cents: i64,
    /// The same, without lines that belong to an event.
    pub baseline_spend_cents: i64,
    /// Lines counted (a split's parts count separately).
    pub count: u32,
}

/// Money in and out for one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindTotal {
    pub kind: TxnKind,
    pub money_in_cents: i64,
    /// Positive: what went out.
    pub money_out_cents: i64,
    pub count: u32,
}

/// Money in and out with a count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub count: u32,
    pub money_in_cents: i64,
    /// Positive: what went out.
    pub money_out_cents: i64,
}

impl Totals {
    fn add(&mut self, cents: i64) {
        self.count += 1;
        if cents >= 0 {
            self.money_in_cents += cents;
        } else {
            self.money_out_cents -= cents;
        }
    }
}

/// Lines left out because their currency has no rate on or before the date.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unconverted {
    pub currency: String,
    pub count: u32,
    /// In that currency, signed.
    pub amount_cents: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Household spending, net of refunds, after the filter.
    pub spend_cents: i64,
    /// The same without lines that belong to an event.
    pub baseline_spend_cents: i64,
    /// Spending flagged as the business's: in no group, after the filter.
    pub business_spend_cents: i64,
    /// The part of `spend_cents` with no category.
    pub uncategorised_spend_cents: i64,
    /// Largest spending first.
    pub groups: Vec<Group>,
    /// Every kind present, in `TxnKind`'s order — unfiltered.
    pub kinds: Vec<KindTotal>,
    /// Transactions with a real amount and no kind: counted nowhere above.
    pub unclassified: Totals,
    pub unconverted: Vec<Unconverted>,
    /// Transactions in the range still in the review queue (no kind, or a
    /// low-confidence unconfirmed field), so the figures may yet move.
    pub needs_review_count: u32,
    /// The part of `spend_cents` that comes from payments made before the
    /// period, spread into it.
    pub spread_from_earlier_cents: i64,
    /// The same from payments made after it, spread back into it — so a
    /// recent month is short until its bill in arrears is paid.
    pub spread_from_later_cents: i64,
    /// Household spending paid in the period that its spread counts
    /// outside it, so is not in `spend_cents`. After the filter, like it.
    pub spread_out_cents: i64,
    /// The part of `spend_cents` that comes from provisional transactions
    /// — entered from a receipt, not yet seen in a bank's export
    /// (`household::provisional`). Counted like any other spending; it is
    /// here because it rests on a receipt's reading, and because one whose
    /// bank side has since been imported without being matched is in
    /// `spend_cents` twice.
    pub provisional_spend_cents: i64,
    /// Provisional transactions dated in the period, before the filter.
    pub provisional_count: u32,
}

/// AUD/USD rates, oldest first: `(date, USD per 1 AUD in millionths)`.
pub type Rates = [(String, u64)];

/// `cents` of `currency` on `date` in AUD cents, or `None` when there is
/// no rate on or before that date (or the currency isn't supported).
pub fn to_aud_cents(currency: &str, cents: i64, date: &str, rates: &Rates) -> Option<i64> {
    match currency {
        "AUD" => Some(cents),
        "USD" => {
            let after = rates.partition_point(|(d, _)| d.as_str() <= date);
            let (_, rate) = rates.get(after.checked_sub(1)?)?;
            Some(super::fx::usd_cents_to_aud_cents(cents, *rate))
        }
        _ => None,
    }
}

/// The values a line is grouped and filtered by.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Values {
    kind: Option<TxnKind>,
    category: Option<String>,
    merchant_id: Option<String>,
    beneficiary_person_id: Option<String>,
    event: Option<String>,
    business: Option<bool>,
    spread: Option<TxnSpread>,
}

impl Values {
    fn of(e: &TxnEnrichment) -> Self {
        Self {
            kind: enrich::pinned_kind(e).or(e.kind),
            category: e.category.clone(),
            merchant_id: e.merchant_id.clone(),
            beneficiary_person_id: e.beneficiary_person_id.clone(),
            event: e.event_id.clone(),
            business: e.business,
            spread: e.spread.clone(),
        }
    }

    /// `self` where set, else `base` — except the kind, which a caller
    /// settles separately.
    fn over(self, base: &Values) -> Self {
        Self {
            kind: self.kind,
            category: self.category.or_else(|| base.category.clone()),
            merchant_id: self.merchant_id.or_else(|| base.merchant_id.clone()),
            beneficiary_person_id: self
                .beneficiary_person_id
                .or_else(|| base.beneficiary_person_id.clone()),
            event: self.event.or_else(|| base.event.clone()),
            business: self.business.or(base.business),
            spread: self.spread.or_else(|| base.spread.clone()),
        }
    }
}

/// What a refund inherits from its purchase: the purchase's own values,
/// with its largest part's laid over them when it is split.
fn purchase_values(purchase: &HouseholdTxn) -> Values {
    let own = Values::of(&purchase.enrichment);
    match purchase
        .enrichment
        .splits
        .iter()
        .max_by_key(|p| p.amount_cents.unsigned_abs())
    {
        Some(part) => part_values(part).over(&own),
        None => own,
    }
}

fn part_values(part: &crate::db::TxnSplit) -> Values {
    let v = &part.values;
    Values {
        kind: v.kind,
        category: v.category.clone(),
        merchant_id: v.merchant_id.clone(),
        beneficiary_person_id: v.beneficiary_person_id.clone(),
        event: v.event_id.clone(),
        business: v.business,
        spread: v.spread.as_ref().and_then(SpreadSpec::dates).cloned(),
    }
}

/// A transaction as the lines a report counts: itself, or its parts.
fn lines(txn: &HouseholdTxn, purchase: Option<&HouseholdTxn>) -> Vec<(i64, Values)> {
    let e = &txn.enrichment;
    let pinned = enrich::pinned_kind(e);
    let mut own = Values::of(e);
    if own.kind == Some(TxnKind::Refund)
        && let Some(p) = purchase
    {
        // Everything but the spread: a refund is counted when it was paid
        // unless it has a spread of its own.
        let mut inherited = purchase_values(p);
        inherited.spread = None;
        own = own.over(&inherited);
    }
    if e.splits.is_empty() {
        return vec![(txn.amount_cents, own)];
    }
    e.splits
        .iter()
        .map(|part| {
            let mut v = part_values(part).over(&own);
            v.kind = pinned.or(v.kind).or(own.kind);
            (part.amount_cents, v)
        })
        .collect()
}

fn category_group(category: &str) -> &str {
    category.split('.').next().unwrap_or(category)
}

fn passes(filter: &Filter, line: &Line<'_>) -> bool {
    let same = |want: &Option<String>, got: &Option<String>| {
        want.as_ref().is_none_or(|w| got.as_ref() == Some(w))
    };
    let category = filter.category.as_ref().is_none_or(|want| {
        line.category
            .as_deref()
            .is_some_and(|c| c == want || category_group(c) == want)
    });
    category
        && same(&filter.merchant_id, &line.merchant_id)
        && same(&filter.beneficiary_person_id, &line.beneficiary_person_id)
        && same(&filter.event_id, &line.event_id)
}

/// One line a report counts — a transaction, one part of a split one, or
/// one month's stretch of a spread one — with the values it ends up with
/// and its amount in AUD.
#[derive(Clone, Debug)]
pub struct Line<'a> {
    pub txn: &'a HouseholdTxn,
    /// The part's position in the transaction's split, if it is split.
    pub part: Option<usize>,
    /// The day it is counted on (`YYYY-MM-DD`): the posted date, or the
    /// first of the stretch's days.
    pub date: String,
    /// AUD cents, signed like the transaction (money out is negative).
    pub cents: i64,
    /// `None`: nobody has said what it is, so it is counted nowhere.
    pub kind: Option<TxnKind>,
    pub category: Option<String>,
    pub merchant_id: Option<String>,
    pub beneficiary_person_id: Option<String>,
    pub event_id: Option<String>,
    pub business: bool,
    /// Set when the line is a stretch of a spread payment.
    pub spread: Option<LineSpread>,
}

/// What a spread line is a stretch of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineSpread {
    /// The whole spread.
    pub from: String,
    pub to: String,
    /// The last of this stretch's days (its first is the line's `date`).
    pub until: String,
    /// The whole payment (or part of a split), in AUD cents.
    pub whole_cents: i64,
}

impl Line<'_> {
    /// Whether it is spending at all: a `spend` or the `refund` that takes
    /// one back — the household's or the business's.
    pub fn is_spend_kind(&self) -> bool {
        matches!(self.kind, Some(TxnKind::Spend | TxnKind::Refund))
    }

    /// Whether it counts in household spending (not the business's).
    pub fn is_household_spending(&self) -> bool {
        self.is_spend_kind() && !self.business
    }
}

/// Every line of `txns` counted in a period, oldest first, and what was
/// left out.
#[derive(Clone, Debug, Default)]
pub struct Lines<'a> {
    pub lines: Vec<Line<'a>>,
    /// What was paid in the period but is counted outside it: one line
    /// for each spread payment, dated when it was paid, holding the rest
    /// of its amount. In no total.
    pub outside: Vec<Line<'a>>,
    pub unconverted: Vec<Unconverted>,
}

/// The lines of `txns` that `period` counts (superseded ones are skipped).
/// `txns` holds the transactions posted in the period and, for
/// [`Basis::Spread`], those posted outside it whose spread reaches into it;
/// anything else posted outside is ignored. `purchases` holds the purchase
/// of every linked refund among them, by id — those outside the period
/// included. A zero amount with no kind is a bank notice nobody has
/// labelled: no money to account for, so no line.
pub fn spending_lines<'a>(
    txns: &'a [HouseholdTxn],
    purchases: &HashMap<String, HouseholdTxn>,
    rates: &Rates,
    period: &Period<'_>,
) -> Lines<'a> {
    let mut out = Lines::default();
    let mut unconverted: BTreeMap<String, Unconverted> = BTreeMap::new();
    for txn in txns.iter().filter(|t| t.superseded_at.is_none()) {
        let purchase = txn
            .enrichment
            .refund_of_txn_id
            .as_ref()
            .and_then(|id| purchases.get(id));
        let split = !txn.enrichment.splits.is_empty();
        let paid_in_period = period.holds(&txn.posted_date);
        // How much of the transaction the parts before this one took.
        let mut through = 0i64;
        for (i, (native, v)) in lines(txn, purchase).into_iter().enumerate() {
            let before = through;
            through += native;
            if v.kind.is_none() && native == 0 {
                continue;
            }
            // Only spending is spread; anything else is counted when paid.
            let spread = v.spread.filter(|_| {
                period.basis == Basis::Spread
                    && matches!(v.kind, Some(TxnKind::Spend | TxnKind::Refund))
            });
            let stretches = match &spread {
                Some(s) => spread::stretches(s, period.from, period.to),
                None => Vec::new(),
            };
            if !paid_in_period && stretches.is_empty() {
                continue;
            }
            // What a receipt says it came to in AUD beats a converted figure.
            let converted = enrich::exact_aud_cents(txn, before, native)
                .or_else(|| to_aud_cents(&txn.currency, native, &txn.posted_date, rates));
            let Some(cents) = converted else {
                let u = unconverted
                    .entry(txn.currency.clone())
                    .or_insert_with(|| Unconverted {
                        currency: txn.currency.clone(),
                        count: 0,
                        amount_cents: 0,
                    });
                u.count += 1;
                u.amount_cents += native;
                continue;
            };
            let line = |date: &str, cents: i64, spread: Option<LineSpread>| Line {
                txn,
                part: split.then_some(i),
                date: date.to_string(),
                cents,
                kind: v.kind,
                category: v.category.clone(),
                merchant_id: v.merchant_id.clone(),
                beneficiary_person_id: v.beneficiary_person_id.clone(),
                event_id: v.event.clone(),
                business: v.business == Some(true),
                spread,
            };
            let Some(s) = &spread else {
                out.lines.push(line(&txn.posted_date, cents, None));
                continue;
            };
            let of = |until: &str| LineSpread {
                from: s.from.clone(),
                to: s.to.clone(),
                until: until.to_string(),
                whole_cents: cents,
            };
            let mut inside = 0;
            for m in &stretches {
                let part = spread::share(cents, s, &m.from, &m.to);
                inside += part;
                if part != 0 {
                    out.lines.push(line(&m.from, part, Some(of(&m.to))));
                }
            }
            if paid_in_period && inside != cents {
                out.outside
                    .push(line(&txn.posted_date, cents - inside, Some(of(&s.to))));
            }
        }
    }
    // Oldest first by the day each is counted on; a day's keep their order.
    out.lines.sort_by(|a, b| a.date.cmp(&b.date));
    out.unconverted = unconverted.into_values().collect();
    out
}

/// Summarise `period` from `txns` — what [`spending_lines`] takes, with the
/// same `purchases` and `rates`.
pub fn summarize(
    txns: &[HouseholdTxn],
    purchases: &HashMap<String, HouseholdTxn>,
    rates: &Rates,
    group_by: GroupBy,
    filter: &Filter,
    period: &Period<'_>,
) -> Summary {
    let mut out = Summary::default();
    let mut groups: BTreeMap<Option<String>, Group> = BTreeMap::new();
    let mut kinds: BTreeMap<u8, KindTotal> = BTreeMap::new();
    const ORDER: [TxnKind; 9] = [
        TxnKind::Spend,
        TxnKind::Refund,
        TxnKind::Income,
        TxnKind::Transfer,
        TxnKind::Fee,
        TxnKind::Interest,
        TxnKind::Investment,
        TxnKind::Tax,
        TxnKind::Notice,
    ];
    out.needs_review_count = txns
        .iter()
        .filter(|t| {
            t.superseded_at.is_none()
                && period.holds(&t.posted_date)
                && t.amount_cents != 0
                && enrich::needs_review(&t.enrichment, enrich::DEFAULT_REVIEW_BELOW).is_some()
        })
        .count() as u32;
    out.provisional_count = txns
        .iter()
        .filter(|t| t.is_provisional() && period.holds(&t.posted_date))
        .count() as u32;
    let all = spending_lines(txns, purchases, rates, period);
    out.unconverted = all.unconverted;
    out.spread_out_cents = all
        .outside
        .iter()
        .filter(|l| l.is_household_spending() && passes(filter, l))
        .map(|l| -l.cents)
        .sum();
    for line in &all.lines {
        let cents = line.cents;
        let Some(kind) = line.kind else {
            out.unclassified.add(cents);
            continue;
        };
        let position = ORDER.iter().position(|k| *k == kind).unwrap_or(0) as u8;
        let total = kinds.entry(position).or_insert(KindTotal {
            kind,
            money_in_cents: 0,
            money_out_cents: 0,
            count: 0,
        });
        total.count += 1;
        if cents >= 0 {
            total.money_in_cents += cents;
        } else {
            total.money_out_cents -= cents;
        }
        if !line.is_spend_kind() || !passes(filter, line) {
            continue;
        }
        // Money out is spending; a refund's money in takes it back.
        let spend = -cents;
        if line.business {
            out.business_spend_cents += spend;
            continue;
        }
        let baseline = if line.event_id.is_some() { 0 } else { spend };
        out.spend_cents += spend;
        out.baseline_spend_cents += baseline;
        if line.category.is_none() {
            out.uncategorised_spend_cents += spend;
        }
        if line.txn.is_provisional() {
            out.provisional_spend_cents += spend;
        }
        if line.txn.posted_date.as_str() < period.from {
            out.spread_from_earlier_cents += spend;
        } else if line.txn.posted_date.as_str() > period.to {
            out.spread_from_later_cents += spend;
        }
        let key = match group_by {
            GroupBy::Category => line.category.clone(),
            GroupBy::CategoryGroup => line
                .category
                .as_deref()
                .map(|c| category_group(c).to_string()),
            GroupBy::Merchant => line.merchant_id.clone(),
            GroupBy::Beneficiary => line.beneficiary_person_id.clone(),
            GroupBy::Account => Some(line.txn.account_id.clone()),
            GroupBy::Month => line.date.get(..7).map(str::to_string),
            GroupBy::Event => line.event_id.clone(),
        };
        let g = groups.entry(key.clone()).or_insert(Group {
            key,
            spend_cents: 0,
            baseline_spend_cents: 0,
            count: 0,
        });
        g.spend_cents += spend;
        g.baseline_spend_cents += baseline;
        g.count += 1;
    }
    out.groups = groups.into_values().collect();
    if group_by == GroupBy::Month {
        out.groups.sort_by(|a, b| a.key.cmp(&b.key));
    } else {
        out.groups
            .sort_by(|a, b| b.spend_cents.cmp(&a.spend_cents).then(a.key.cmp(&b.key)));
    }
    out.kinds = kinds.into_values().collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{EnrichmentPatch, TxnSplit};

    fn txn(id: &str, date: &str, amount: i64, e: TxnEnrichment) -> HouseholdTxn {
        HouseholdTxn {
            id: id.into(),
            instance_id: "i1".into(),
            account_id: "acc1".into(),
            posted_date: date.into(),
            posted_key: format!("{date}#0001"),
            amount_cents: amount,
            currency: "AUD".into(),
            raw_description: id.into(),
            description_norm: id.to_uppercase(),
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
            enrichment: e,
            enrichment_version: 0,
        }
    }

    fn e(kind: TxnKind, category: Option<&str>) -> TxnEnrichment {
        TxnEnrichment {
            kind: Some(kind),
            category: category.map(str::to_string),
            ..Default::default()
        }
    }

    /// Every day there is, spreads counted.
    const ALL: Period<'static> = Period {
        from: "0001-01-01",
        to: "9999-12-31",
        basis: Basis::Spread,
    };

    fn run(txns: &[HouseholdTxn], group_by: GroupBy) -> Summary {
        summarize(
            txns,
            &HashMap::new(),
            &[],
            group_by,
            &Filter::default(),
            &ALL,
        )
    }

    fn keys(s: &Summary) -> Vec<(Option<&str>, i64)> {
        s.groups
            .iter()
            .map(|g| (g.key.as_deref(), g.spend_cents))
            .collect()
    }

    #[test]
    fn only_spend_net_of_refunds_is_spending() {
        let txns = vec![
            txn(
                "groceries",
                "2026-03-02",
                -10_000,
                e(TxnKind::Spend, Some("food.groceries")),
            ),
            txn(
                "dinner",
                "2026-03-05",
                -6_000,
                e(TxnKind::Spend, Some("food.eating_out")),
            ),
            txn(
                "power",
                "2026-03-06",
                -20_000,
                e(TxnKind::Spend, Some("utilities.electricity")),
            ),
            txn("nocat", "2026-03-07", -500, e(TxnKind::Spend, None)),
            txn(
                "salary",
                "2026-03-01",
                500_000,
                e(TxnKind::Income, Some("income.salary")),
            ),
            txn("xfer", "2026-03-03", -100_000, e(TxnKind::Transfer, None)),
            txn(
                "fee",
                "2026-03-04",
                -1_000,
                e(TxnKind::Fee, Some("financial.bank_fees")),
            ),
            txn("notice", "2026-03-04", 0, TxnEnrichment::default()),
            txn("mystery", "2026-03-08", -2_500, TxnEnrichment::default()),
        ];
        let s = run(&txns, GroupBy::CategoryGroup);
        assert_eq!(s.spend_cents, 36_500);
        assert_eq!(s.baseline_spend_cents, 36_500);
        assert_eq!(s.uncategorised_spend_cents, 500);
        assert_eq!(
            keys(&s),
            [
                (Some("utilities"), 20_000),
                (Some("food"), 16_000),
                (None, 500)
            ]
        );
        // Every kind is totalled beside the spending, in a fixed order.
        let kinds: Vec<(TxnKind, i64, i64)> = s
            .kinds
            .iter()
            .map(|k| (k.kind, k.money_in_cents, k.money_out_cents))
            .collect();
        assert_eq!(
            kinds,
            [
                (TxnKind::Spend, 0, 36_500),
                (TxnKind::Income, 500_000, 0),
                (TxnKind::Transfer, 0, 100_000),
                (TxnKind::Fee, 0, 1_000),
            ]
        );
        // What has no kind is reported, not dropped; a zero notice is nothing.
        assert_eq!(
            s.unclassified,
            Totals {
                count: 1,
                money_in_cents: 0,
                money_out_cents: 2_500
            }
        );
        assert_eq!(s.needs_review_count, 1);

        let by_category = run(&txns, GroupBy::Category);
        assert_eq!(
            by_category.groups[0].key.as_deref(),
            Some("utilities.electricity")
        );
        assert_eq!(by_category.groups.len(), 4);
        let by_month = run(&txns, GroupBy::Month);
        assert_eq!(keys(&by_month), [(Some("2026-03"), 36_500)]);
    }

    #[test]
    fn a_refund_nets_against_its_purchase() {
        let mut purchase = txn(
            "kmart",
            "2026-02-20",
            -8_000,
            TxnEnrichment {
                merchant_id: Some("m1".into()),
                event_id: Some("Party".into()),
                ..e(TxnKind::Spend, Some("shopping.other"))
            },
        );
        purchase.enrichment.refunded_by_txn_ids = vec!["back".into()];
        let refund = txn(
            "back",
            "2026-03-03",
            3_000,
            TxnEnrichment {
                refund_of_txn_id: Some("kmart".into()),
                ..Default::default()
            },
        );
        // The purchase is outside the period: the refund still takes its
        // category, merchant and event, and reduces March's spending.
        let purchases = HashMap::from([("kmart".to_string(), purchase.clone())]);
        let march = vec![
            refund.clone(),
            txn(
                "other",
                "2026-03-04",
                -1_000,
                e(TxnKind::Spend, Some("shopping.other")),
            ),
        ];
        let s = summarize(
            &march,
            &purchases,
            &[],
            GroupBy::Category,
            &Filter::default(),
            &ALL,
        );
        assert_eq!(keys(&s), [(Some("shopping.other"), -2_000)]);
        assert_eq!(s.spend_cents, -2_000);
        // The refund belongs to the event, so the baseline only has the rest.
        assert_eq!(s.baseline_spend_cents, 1_000);
        assert_eq!(s.kinds[1].kind, TxnKind::Refund);
        assert_eq!(s.kinds[1].money_in_cents, 3_000);
        let by_merchant = summarize(
            &march,
            &purchases,
            &[],
            GroupBy::Merchant,
            &Filter::default(),
            &ALL,
        );
        assert_eq!(keys(&by_merchant), [(None, 1_000), (Some("m1"), -3_000)]);
        // A refund with a category of its own keeps it.
        let mut own = refund.clone();
        own.enrichment.category = Some("food.groceries".into());
        let s = summarize(
            &[own],
            &purchases,
            &[],
            GroupBy::Category,
            &Filter::default(),
            &ALL,
        );
        assert_eq!(keys(&s), [(Some("food.groceries"), -3_000)]);
        // An unlinked refund with nothing set is uncategorised, still netted.
        let loose = txn("loose", "2026-03-05", 700, e(TxnKind::Refund, None));
        let s = run(&[loose], GroupBy::Category);
        assert_eq!((s.spend_cents, s.uncategorised_spend_cents), (-700, -700));
    }

    #[test]
    fn splits_events_business_and_transfers() {
        let part = |amount, category: &str, extra: EnrichmentPatch| TxnSplit {
            amount_cents: amount,
            note: None,
            values: EnrichmentPatch {
                category: Some(category.into()),
                ..extra
            },
        };
        let mut shop = txn(
            "shop",
            "2026-03-02",
            -10_000,
            e(TxnKind::Spend, Some("food.groceries")),
        );
        shop.enrichment.beneficiary_person_id = Some("p1".into());
        shop.enrichment.splits = vec![
            part(-7_000, "food.groceries", EnrichmentPatch::default()),
            part(
                -2_000,
                "shopping.gifts",
                EnrichmentPatch {
                    event_id: Some("Birthday".into()),
                    ..Default::default()
                },
            ),
            part(
                -1_000,
                "business.expenses",
                EnrichmentPatch {
                    business: Some(true),
                    ..Default::default()
                },
            ),
        ];
        // A linked transfer is a transfer even if its stored kind says spend.
        let mut linked = txn(
            "linked",
            "2026-03-03",
            -50_000,
            e(TxnKind::Spend, Some("other.misc")),
        );
        linked.enrichment.transfer_txn_id = Some("other".into());
        let txns = vec![shop, linked];

        // The lines behind the figures: one per part, each with the values
        // it ends up with, and they add up to the summary.
        let all = spending_lines(&txns, &HashMap::new(), &[], &ALL);
        let seen: Vec<_> = all
            .lines
            .iter()
            .map(|l| {
                (
                    l.txn.id.as_str(),
                    l.part,
                    l.cents,
                    l.kind,
                    l.category.as_deref(),
                    l.event_id.as_deref(),
                    l.is_household_spending(),
                )
            })
            .collect();
        let spend = Some(TxnKind::Spend);
        assert_eq!(
            seen,
            [
                (
                    "shop",
                    Some(0),
                    -7_000,
                    spend,
                    Some("food.groceries"),
                    None,
                    true
                ),
                (
                    "shop",
                    Some(1),
                    -2_000,
                    spend,
                    Some("shopping.gifts"),
                    Some("Birthday"),
                    true
                ),
                (
                    "shop",
                    Some(2),
                    -1_000,
                    spend,
                    Some("business.expenses"),
                    None,
                    false
                ),
                (
                    "linked",
                    None,
                    -50_000,
                    Some(TxnKind::Transfer),
                    Some("other.misc"),
                    None,
                    false
                ),
            ]
        );
        assert_eq!(all.lines[0].beneficiary_person_id.as_deref(), Some("p1"));
        let total: i64 = all
            .lines
            .iter()
            .filter(|l| l.is_household_spending())
            .map(|l| -l.cents)
            .sum();
        assert_eq!(total, run(&txns, GroupBy::Category).spend_cents);

        let s = run(&txns, GroupBy::Category);
        assert_eq!(
            keys(&s),
            [
                (Some("food.groceries"), 7_000),
                (Some("shopping.gifts"), 2_000)
            ]
        );
        assert_eq!(s.spend_cents, 9_000);
        assert_eq!(s.baseline_spend_cents, 7_000);
        assert_eq!(s.business_spend_cents, 1_000);
        assert_eq!(s.groups[0].count, 1);
        let transfer = s
            .kinds
            .iter()
            .find(|k| k.kind == TxnKind::Transfer)
            .unwrap();
        assert_eq!(transfer.money_out_cents, 50_000);

        // Parts inherit what they don't set.
        let by_person = run(&txns, GroupBy::Beneficiary);
        assert_eq!(keys(&by_person), [(Some("p1"), 9_000)]);
        let by_event = run(&txns, GroupBy::Event);
        assert_eq!(keys(&by_event), [(None, 7_000), (Some("Birthday"), 2_000)]);

        // Filters narrow the spending, by category group or exact id.
        let only = |filter: Filter| {
            summarize(
                &txns,
                &HashMap::new(),
                &[],
                GroupBy::Category,
                &filter,
                &ALL,
            )
            .spend_cents
        };
        assert_eq!(
            only(Filter {
                category: Some("food".into()),
                ..Default::default()
            }),
            7_000
        );
        assert_eq!(
            only(Filter {
                category: Some("shopping.gifts".into()),
                ..Default::default()
            }),
            2_000
        );
        assert_eq!(
            only(Filter {
                event_id: Some("Birthday".into()),
                ..Default::default()
            }),
            2_000
        );
        assert_eq!(
            only(Filter {
                beneficiary_person_id: Some("nobody".into()),
                ..Default::default()
            }),
            0
        );
    }

    #[test]
    fn converts_to_aud_or_says_it_could_not() {
        let rates = vec![
            ("2026-03-02".to_string(), 500_000),
            ("2026-03-05".to_string(), 800_000),
        ];
        assert_eq!(to_aud_cents("AUD", -100, "2020-01-01", &rates), Some(-100));
        // On or before: the 3rd and 4th use the 2nd's rate.
        assert_eq!(
            to_aud_cents("USD", -1_000, "2026-03-04", &rates),
            Some(-2_000)
        );
        assert_eq!(
            to_aud_cents("USD", -1_000, "2026-03-05", &rates),
            Some(-1_250)
        );
        assert_eq!(to_aud_cents("USD", -1_000, "2026-03-01", &rates), None);
        assert_eq!(to_aud_cents("EUR", -1_000, "2026-03-05", &rates), None);

        let usd = |id: &str, date: &str, amount| {
            let mut t = txn(id, date, amount, e(TxnKind::Spend, Some("travel.other")));
            t.currency = "USD".into();
            t
        };
        let txns = vec![
            usd("a", "2026-03-03", -1_000),
            usd("early", "2026-03-01", -4_000),
        ];
        let s = summarize(
            &txns,
            &HashMap::new(),
            &rates,
            GroupBy::Category,
            &Filter::default(),
            &ALL,
        );
        assert_eq!(s.spend_cents, 2_000);
        assert_eq!(
            s.unconverted,
            [Unconverted {
                currency: "USD".into(),
                count: 1,
                amount_cents: -4_000
            }]
        );
    }

    #[test]
    fn an_exact_aud_amount_beats_the_rate() {
        // 0.5 USD per AUD: US$10.00 would convert to A$20.00.
        let rates = vec![("2026-03-02".to_string(), 500_000)];
        let usd = |id: &str, date: &str, amount, e: TxnEnrichment| {
            let mut t = txn(id, date, amount, e);
            t.currency = "USD".into();
            t
        };
        let exact = |aud: i64, e: TxnEnrichment| TxnEnrichment {
            aud_cents: Some(aud),
            ..e
        };
        let groceries = e(TxnKind::Spend, Some("food.groceries"));
        // Three parts of US$10.00 sharing A$15.01: 3.33 + 3.33 + 3.34 in
        // USD, 5.00 + 5.00 + 5.01 in AUD — they add up to the receipt.
        let part = |amount_cents, category: &str| TxnSplit {
            amount_cents,
            note: None,
            values: EnrichmentPatch {
                category: Some(category.into()),
                ..Default::default()
            },
        };
        let split = TxnEnrichment {
            splits: vec![
                part(-333, "food.groceries"),
                part(-333, "home.other"),
                part(-334, "food.eating_out"),
            ],
            ..exact(1_501, groceries.clone())
        };
        let txns = vec![
            usd("rated", "2026-03-03", -1_000, groceries.clone()),
            usd(
                "receipt",
                "2026-03-03",
                -1_000,
                exact(1_537, groceries.clone()),
            ),
            // Before the first rate: only the receipt makes it countable.
            usd(
                "early",
                "2026-03-01",
                -1_000,
                exact(1_600, groceries.clone()),
            ),
            usd(
                "refund",
                "2026-03-04",
                500,
                exact(770, e(TxnKind::Refund, Some("food.groceries"))),
            ),
            usd("split", "2026-03-05", -1_000, split),
            // An AUD transaction never uses one, however it got there.
            txn("aud", "2026-03-06", -100, exact(999, groceries)),
        ];
        let all = spending_lines(&txns, &HashMap::new(), &rates, &ALL);
        let cents: Vec<(&str, i64)> = all
            .lines
            .iter()
            .map(|l| (l.txn.id.as_str(), l.cents))
            .collect();
        assert_eq!(
            cents,
            [
                ("early", -1_600),
                ("rated", -2_000),
                ("receipt", -1_537),
                ("refund", 770),
                ("split", -500),
                ("split", -500),
                ("split", -501),
                ("aud", -100),
            ]
        );
        assert!(all.unconverted.is_empty());
    }

    fn spread_e(category: &str, from: &str, to: &str) -> TxnEnrichment {
        TxnEnrichment {
            spread: Some(TxnSpread {
                from: from.into(),
                to: to.into(),
            }),
            ..e(TxnKind::Spend, Some(category))
        }
    }

    fn period<'a>(from: &'a str, to: &'a str, basis: Basis) -> Period<'a> {
        Period { from, to, basis }
    }

    fn summed(txns: &[HouseholdTxn], group_by: GroupBy, p: &Period<'_>) -> Summary {
        summarize(txns, &HashMap::new(), &[], group_by, &Filter::default(), p)
    }

    #[test]
    fn a_spread_payment_is_counted_over_its_days() {
        // $1,825 for 365 days from 14 March: $5 a day.
        let txns = vec![
            txn(
                "insurance",
                "2026-03-14",
                -182_500,
                spread_e("insurance.home", "2026-03-14", "2027-03-13"),
            ),
            txn(
                "groceries",
                "2026-04-02",
                -10_000,
                e(TxnKind::Spend, Some("food.groceries")),
            ),
        ];
        // The whole of it, month by month: a part month at each end.
        let s = run(&txns, GroupBy::Month);
        assert_eq!(s.spend_cents, 192_500);
        assert_eq!(s.groups.len(), 13);
        assert_eq!(keys(&s)[0], (Some("2026-03"), 9_000));
        assert_eq!(keys(&s)[1], (Some("2026-04"), 25_000));
        assert_eq!(keys(&s)[12], (Some("2027-03"), 6_500));
        assert_eq!(s.spread_out_cents, 0);

        // April alone: thirty days of it, and nothing said to be missing
        // that isn't.
        let april = period("2026-04-01", "2026-04-30", Basis::Spread);
        let s = summed(&txns, GroupBy::Category, &april);
        assert_eq!(
            keys(&s),
            [
                (Some("insurance.home"), 15_000),
                (Some("food.groceries"), 10_000)
            ]
        );
        assert_eq!(s.spread_from_earlier_cents, 15_000);
        assert_eq!(s.spread_from_later_cents, 0);
        assert_eq!(s.spread_out_cents, 0);
        // The kinds follow the spending.
        assert_eq!(s.kinds[0].money_out_cents, 25_000);

        // March: paid in it, mostly counted after it.
        let march = period("2026-03-01", "2026-03-31", Basis::Spread);
        let s = summed(&txns, GroupBy::Category, &march);
        assert_eq!(s.spend_cents, 9_000);
        assert_eq!(s.spread_out_cents, 173_500);
        assert_eq!(s.spread_from_earlier_cents, 0);

        // A period cut mid-month takes exactly its days.
        let ten_days = period("2026-06-10", "2026-06-19", Basis::Spread);
        assert_eq!(
            summed(&txns, GroupBy::Category, &ten_days).spend_cents,
            5_000
        );

        // As paid: all of it in March, none in April.
        let s = summed(
            &txns,
            GroupBy::Month,
            &period("2026-03-01", "2026-04-30", Basis::Paid),
        );
        assert_eq!(
            keys(&s),
            [(Some("2026-03"), 182_500), (Some("2026-04"), 10_000)]
        );
        assert_eq!(s.spread_out_cents, 0);
        let s = summed(
            &txns,
            GroupBy::Month,
            &period("2026-04-01", "2026-04-30", Basis::Paid),
        );
        assert_eq!(s.spend_cents, 10_000);
    }

    #[test]
    fn a_bill_in_arrears_is_counted_before_it_was_paid() {
        // Paid 5 July for April to June: 91 days, $910.
        let txns = vec![txn(
            "power",
            "2026-07-05",
            -91_000,
            spread_e("utilities.electricity", "2026-04-01", "2026-06-30"),
        )];
        let quarter = period("2026-04-01", "2026-06-30", Basis::Spread);
        let s = summed(&txns, GroupBy::Month, &quarter);
        assert_eq!(
            keys(&s),
            [
                (Some("2026-04"), 30_000),
                (Some("2026-05"), 31_000),
                (Some("2026-06"), 30_000)
            ]
        );
        assert_eq!(s.spread_from_later_cents, 91_000);
        assert_eq!(s.spread_from_earlier_cents, 0);
        // July paid it and counts none of it.
        let july = period("2026-07-01", "2026-07-31", Basis::Spread);
        let s = summed(&txns, GroupBy::Month, &july);
        assert_eq!(s.spend_cents, 0);
        assert_eq!(s.spread_out_cents, 91_000);
        // It is not in July's review count either way, and a transaction
        // posted outside the period with no spread reaching in is ignored.
        let may = period("2026-05-01", "2026-05-31", Basis::Paid);
        assert_eq!(summed(&txns, GroupBy::Month, &may).spend_cents, 0);
    }

    #[test]
    fn parts_spread_separately_and_only_spending_is_spread() {
        // Two years' ASIC as two parts, a year each; and a part with no
        // spread of its own in a transaction that has one.
        let mut asic = e(TxnKind::Spend, Some("financial.professional_fees"));
        let part = |amount: i64, from: &str, to: &str| TxnSplit {
            amount_cents: amount,
            note: None,
            values: EnrichmentPatch {
                spread: Some(SpreadSpec::Dates(TxnSpread {
                    from: from.into(),
                    to: to.into(),
                })),
                ..Default::default()
            },
        };
        asic.splits = vec![
            part(-36_500, "2026-01-01", "2026-12-31"),
            part(-36_500, "2027-01-01", "2027-12-31"),
        ];
        let mut mixed = spread_e("insurance.home", "2026-01-01", "2026-12-31");
        mixed.splits = vec![
            TxnSplit {
                amount_cents: -36_500,
                note: None,
                values: EnrichmentPatch::default(),
            },
            TxnSplit {
                amount_cents: -1_000,
                note: None,
                values: EnrichmentPatch {
                    kind: Some(TxnKind::Fee),
                    ..Default::default()
                },
            },
        ];
        let txns = vec![
            txn("asic", "2026-01-01", -73_000, asic),
            txn("mixed", "2026-01-01", -37_500, mixed),
        ];
        let jan27 = period("2027-01-01", "2027-01-31", Basis::Spread);
        let all = spending_lines(&txns, &HashMap::new(), &[], &jan27);
        assert_eq!(all.lines.len(), 1);
        assert_eq!((all.lines[0].part, all.lines[0].cents), (Some(1), -3_100));
        let spread = all.lines[0].spread.as_ref().unwrap();
        assert_eq!(
            (
                spread.from.as_str(),
                spread.until.as_str(),
                spread.whole_cents
            ),
            ("2027-01-01", "2027-01-31", -36_500)
        );

        // January 2026: a month of each spread part, and the fee whole —
        // a fee is not spending, so it is counted when it was paid.
        let jan26 = period("2026-01-01", "2026-01-31", Basis::Spread);
        let s = summed(&txns, GroupBy::Category, &jan26);
        assert_eq!(s.spend_cents, 6_200);
        let fee = s.kinds.iter().find(|k| k.kind == TxnKind::Fee).unwrap();
        assert_eq!(fee.money_out_cents, 1_000);
        // Paid in the period, counted after it: eleven months of each
        // 2026 part and all of 2027's.
        assert_eq!(s.spread_out_cents, 73_000 + 36_500 - 6_200);
    }

    #[test]
    fn a_refund_does_not_take_its_purchases_spread() {
        let purchase = txn(
            "policy",
            "2026-01-01",
            -36_500,
            spread_e("insurance.home", "2026-01-01", "2026-12-31"),
        );
        let refund = txn(
            "cancelled",
            "2026-06-10",
            10_000,
            TxnEnrichment {
                kind: Some(TxnKind::Refund),
                refund_of_txn_id: Some("policy".into()),
                ..Default::default()
            },
        );
        let purchases = HashMap::from([("policy".to_string(), purchase.clone())]);
        let june = period("2026-06-01", "2026-06-30", Basis::Spread);
        let txns = [purchase, refund];
        let s = summarize(
            &txns,
            &purchases,
            &[],
            GroupBy::Category,
            &Filter::default(),
            &june,
        );
        // Thirty days of the policy, less the whole refund, in its category.
        assert_eq!(keys(&s), [(Some("insurance.home"), 3_000 - 10_000)]);
    }

    #[test]
    fn a_spread_converts_once_at_the_posted_rate() {
        let rates = vec![("2026-01-01".to_string(), 500_000_u64)];
        let mut usd = txn(
            "hosting",
            "2026-01-01",
            -36_500,
            spread_e("utilities.subscriptions", "2026-01-01", "2026-12-31"),
        );
        usd.currency = "USD".into();
        let mut no_rate = usd.clone();
        no_rate.id = "early".into();
        no_rate.posted_date = "2025-06-01".into();
        let txns = [usd, no_rate];
        let feb = period("2026-02-01", "2026-02-28", Basis::Spread);
        let s = summarize(
            &txns,
            &HashMap::new(),
            &rates,
            GroupBy::Category,
            &Filter::default(),
            &feb,
        );
        // US$365 at 0.5 is A$730: $2 a day for 28 days.
        assert_eq!(s.spend_cents, 5_600);
        assert_eq!(s.unconverted.len(), 1);
        assert_eq!(s.unconverted[0].amount_cents, -36_500);
    }
}
