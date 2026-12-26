//! The spending summary and the lines behind it. See
//! `household::service::spending`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasStorage};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household;
use crate::household::service::spending;

use super::enrichment::HouseholdTxnKind;
use super::transactions::HouseholdTransaction;
use crate::graphql::convert::into_all;

/// When `householdSpendingSummary` and `householdSpendingLines` count a
/// payment that has a spread.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum HouseholdSpendingBasis {
    /// Over the days it covers, pro rata by day.
    #[default]
    Spread,
    /// On the day it was paid, as the bank shows it.
    Paid,
}

impl From<household::summary::Basis> for HouseholdSpendingBasis {
    fn from(b: household::summary::Basis) -> Self {
        match b {
            household::summary::Basis::Spread => Self::Spread,
            household::summary::Basis::Paid => Self::Paid,
        }
    }
}

impl From<HouseholdSpendingBasis> for household::summary::Basis {
    fn from(b: HouseholdSpendingBasis) -> Self {
        match b {
            HouseholdSpendingBasis::Spread => Self::Spread,
            HouseholdSpendingBasis::Paid => Self::Paid,
        }
    }
}

/// How `householdSpendingSummary` groups spending.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdSpendingGroupBy {
    /// By category (`food.groceries`).
    Category,
    /// By the category's group (`food`).
    CategoryGroup,
    Merchant,
    /// By who it was for; the group with no key is the household.
    Beneficiary,
    Account,
    /// By calendar month (`YYYY-MM`), oldest first.
    Month,
    Event,
}

impl From<HouseholdSpendingGroupBy> for household::summary::GroupBy {
    fn from(g: HouseholdSpendingGroupBy) -> Self {
        use HouseholdSpendingGroupBy as G;
        match g {
            G::Category => Self::Category,
            G::CategoryGroup => Self::CategoryGroup,
            G::Merchant => Self::Merchant,
            G::Beneficiary => Self::Beneficiary,
            G::Account => Self::Account,
            G::Month => Self::Month,
            G::Event => Self::Event,
        }
    }
}

/// One group of a spending summary.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpendingGroup {
    /// What the group is: a category id or group, a merchant, person or
    /// account id, a month, an event. `null` for spending with no value
    /// for the grouping (no category, no merchant, the household as
    /// beneficiary, no event).
    pub key: Option<String>,
    /// The key's name, for display.
    pub label: String,
    /// Net of refunds, in AUD cents; negative when refunds outweigh
    /// purchases.
    pub spend_cents: i64,
    /// The same without spending that belongs to an event.
    pub baseline_spend_cents: i64,
    /// Lines counted (each part of a split counts).
    pub count: i32,
}

/// Money in and out for one kind, in AUD cents.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdKindTotal {
    pub kind: HouseholdTxnKind,
    pub money_in_cents: i64,
    /// Positive: what went out.
    pub money_out_cents: i64,
    pub count: i32,
}

/// Transactions with a real amount and no kind yet, in AUD cents.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdUnclassified {
    pub count: i32,
    pub money_in_cents: i64,
    /// Positive: what went out.
    pub money_out_cents: i64,
}

/// Lines left out for want of an exchange rate.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdUnconverted {
    pub currency: String,
    pub count: i32,
    /// In that currency, signed.
    pub amount_cents: i64,
}

/// `householdSpendingSummary`'s result. Every amount is AUD cents.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpendingSummary {
    pub from: String,
    pub to: String,
    pub currency: String,
    /// Household spending: kind `SPEND` net of `REFUND`, after the filters.
    pub spend_cents: i64,
    /// The same without spending that belongs to an event.
    pub baseline_spend_cents: i64,
    /// Spending flagged `business`: the sole trader's, in no group.
    pub business_spend_cents: i64,
    /// The part of `spendCents` with no category.
    pub uncategorised_spend_cents: i64,
    /// Largest first (months oldest first).
    pub groups: Vec<HouseholdSpendingGroup>,
    /// Every kind in the period, whatever the filters: transfers, income,
    /// fees, interest and tax are here, not in the spending.
    pub kinds: Vec<HouseholdKindTotal>,
    /// What has no kind yet, so is counted nowhere above.
    pub unclassified: HouseholdUnclassified,
    pub unconverted: Vec<HouseholdUnconverted>,
    /// Transactions in the period still in the review queue: the figures
    /// may move once they are settled.
    pub needs_review_count: i32,
    /// How payments with a spread were counted.
    pub basis: HouseholdSpendingBasis,
    /// The part of `spendCents` from payments made before the period,
    /// spread into it. Zero on the `PAID` basis, like the next two.
    pub spread_from_earlier_cents: i64,
    /// The part of `spendCents` from payments made after the period,
    /// spread back into it (bills in arrears) — so a recent month is short
    /// until its bill is paid.
    pub spread_from_later_cents: i64,
    /// Spending paid in the period that its spread counts outside it, so
    /// is not in `spendCents`. After the filters, like it.
    pub spread_out_cents: i64,
    /// The part of `spendCents` from provisional transactions: entered
    /// from a receipt and not yet seen in a bank's export. One whose bank
    /// transaction has since been imported without the two being matched
    /// is counted twice.
    pub provisional_spend_cents: i64,
    /// Provisional transactions dated in the period, whatever the filters.
    pub provisional_count: i32,
}

/// Filters for `householdSpendingSummary`. Each narrows the spending
/// (`spendCents`, the groups); `accountId` narrows everything.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdSpendingFilter {
    pub account_id: Option<ID>,
    /// A category id (`food.groceries`), or a group (`food`).
    pub category: Option<String>,
    pub merchant_id: Option<ID>,
    pub beneficiary_person_id: Option<ID>,
    /// An event of this household; an id it doesn't have is refused.
    pub event_id: Option<ID>,
}

impl From<HouseholdSpendingFilter> for spending::SpendingFilter {
    fn from(f: HouseholdSpendingFilter) -> Self {
        Self {
            account_id: f.account_id.map(|i| i.0),
            category: f.category,
            merchant_id: f.merchant_id.map(|i| i.0),
            beneficiary_person_id: f.beneficiary_person_id.map(|i| i.0),
            event_id: f.event_id.map(|i| i.0),
        }
    }
}

impl From<household::summary::Unconverted> for HouseholdUnconverted {
    fn from(u: household::summary::Unconverted) -> Self {
        Self {
            currency: u.currency,
            count: u.count as i32,
            amount_cents: u.amount_cents,
        }
    }
}

impl From<spending::SpendingSummary> for HouseholdSpendingSummary {
    fn from(r: spending::SpendingSummary) -> Self {
        let t = r.totals;
        Self {
            from: r.from,
            to: r.to,
            currency: household::summary::REPORT_CURRENCY.to_string(),
            spend_cents: t.spend_cents,
            baseline_spend_cents: t.baseline_spend_cents,
            business_spend_cents: t.business_spend_cents,
            uncategorised_spend_cents: t.uncategorised_spend_cents,
            groups: t
                .groups
                .into_iter()
                .zip(r.labels)
                .map(|(g, label)| HouseholdSpendingGroup {
                    label,
                    key: g.key,
                    spend_cents: g.spend_cents,
                    baseline_spend_cents: g.baseline_spend_cents,
                    count: g.count as i32,
                })
                .collect(),
            kinds: t
                .kinds
                .iter()
                .map(|k| HouseholdKindTotal {
                    kind: k.kind.into(),
                    money_in_cents: k.money_in_cents,
                    money_out_cents: k.money_out_cents,
                    count: k.count as i32,
                })
                .collect(),
            unclassified: HouseholdUnclassified {
                count: t.unclassified.count as i32,
                money_in_cents: t.unclassified.money_in_cents,
                money_out_cents: t.unclassified.money_out_cents,
            },
            unconverted: into_all(t.unconverted),
            needs_review_count: t.needs_review_count as i32,
            basis: r.basis.into(),
            spread_from_earlier_cents: t.spread_from_earlier_cents,
            spread_from_later_cents: t.spread_from_later_cents,
            spread_out_cents: t.spread_out_cents,
            provisional_spend_cents: t.provisional_spend_cents,
            provisional_count: t.provisional_count as i32,
        }
    }
}

/// One line the spending figures count: a transaction, or one part of a
/// split one, with the values it ends up with and its amount in AUD.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpendingLine {
    pub transaction: HouseholdTransaction,
    /// The day the line is counted on: the transaction's posted date, or,
    /// for a stretch of a spread payment, the first of its days. Its month
    /// is the month the summary groups it under.
    pub date: String,
    /// Set when the line is one calendar month's stretch of a payment
    /// with a spread; `amountCents` is then that stretch's share.
    pub spread: Option<HouseholdLineSpread>,
    /// The part's position in the transaction's split; `null` when it
    /// isn't split.
    pub part: Option<i32>,
    /// AUD cents, signed like the transaction (money out is negative),
    /// converted at the rate on or before its date.
    pub amount_cents: i64,
    /// `null`: nobody has said what it is, so it is counted nowhere.
    pub kind: Option<HouseholdTxnKind>,
    /// After a split part's own values and, for a refund, its purchase's.
    pub category: Option<String>,
    pub merchant_id: Option<ID>,
    pub beneficiary_person_id: Option<ID>,
    pub event_id: Option<ID>,
    /// The sole-trader business's, not the household's.
    pub business: bool,
    /// Counts in household spending: a `SPEND` or `REFUND` that isn't the
    /// business's. Spending is the negative of `amountCents`.
    pub spending: bool,
}

/// What a spread line is a stretch of.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdLineSpread {
    /// The whole spread, both inclusive.
    pub from: String,
    pub to: String,
    /// The last of this line's days (its first is the line's `date`).
    pub until: String,
    /// The whole payment — or part of a split one — in AUD cents.
    pub whole_amount_cents: i64,
}

/// `householdSpendingLines`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdSpendingLines {
    /// Oldest first, by the day each is counted on.
    pub lines: Vec<HouseholdSpendingLine>,
    /// How payments with a spread were counted.
    pub basis: HouseholdSpendingBasis,
    /// Household spending paid in the period that its spread counts
    /// outside it, so is in no line. Zero on the `PAID` basis.
    pub spread_out_cents: i64,
    /// Lines left out for want of an exchange rate.
    pub unconverted: Vec<HouseholdUnconverted>,
}

impl From<spending::SpendingLine> for HouseholdSpendingLine {
    fn from(l: spending::SpendingLine) -> Self {
        Self {
            transaction: l.txn.into(),
            date: l.date,
            spread: l.spread.map(|s| HouseholdLineSpread {
                from: s.from,
                to: s.to,
                until: s.until,
                whole_amount_cents: s.whole_cents,
            }),
            part: l.part.map(|p| p as i32),
            amount_cents: l.amount_cents,
            kind: l.kind.map(Into::into),
            category: l.category,
            merchant_id: l.merchant_id.map(ID),
            beneficiary_person_id: l.beneficiary_person_id.map(ID),
            event_id: l.event_id.map(ID),
            business: l.business,
            spending: l.spending,
        }
    }
}

impl From<spending::SpendingLines> for HouseholdSpendingLines {
    fn from(r: spending::SpendingLines) -> Self {
        Self {
            lines: into_all(r.lines),
            basis: r.basis.into(),
            spread_out_cents: r.spread_out_cents,
            unconverted: into_all(r.unconverted),
        }
    }
}

pub(super) struct HouseholdSpendingQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdSpendingQuery<A> {
    /// What the household spent from `from` to `to` (at most two years),
    /// in AUD cents, grouped one way. Only kind `SPEND`, net of `REFUND`,
    /// is spending: transfers never are, and every other kind is totalled
    /// in `kinds` beside it. A split counts as its parts; a linked refund
    /// without values of its own takes its purchase's; other currencies
    /// convert at the rate on or before the posted date; `business`
    /// spending is totalled apart; spending with an `event` is left out of
    /// the baseline figures. A `SPEND` or `REFUND` with a spread is counted
    /// over the days it covers, pro rata by day — only the days inside the
    /// period, wherever the payment itself is dated; `basis: PAID` counts
    /// every payment on the day it was made instead. Nothing is dropped
    /// silently: `unclassified`, `uncategorisedSpendCents`, `unconverted`
    /// and `needsReviewCount` say what the totals don't yet rest on, and
    /// `spreadFromEarlierCents`, `spreadFromLaterCents` and
    /// `spreadOutCents` what spreading moved across the period's edges.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    #[allow(clippy::too_many_arguments)]
    async fn household_spending_summary(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        #[graphql(default_with = "HouseholdSpendingGroupBy::Category")]
        group_by: HouseholdSpendingGroupBy,
        #[graphql(default)] filter: HouseholdSpendingFilter,
        #[graphql(default)] basis: HouseholdSpendingBasis,
    ) -> Result<HouseholdSpendingSummary> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(spending::summary(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            &spending::SummaryInput {
                from,
                to,
                group_by: group_by.into(),
                filter: filter.into(),
                basis: basis.into(),
            },
        )
        .await?
        .into())
    }

    /// The lines `householdSpendingSummary` adds up, one by one, for
    /// `from..=to` (at most two years), oldest first: each transaction, or
    /// each part of a split one, with the kind, category, merchant,
    /// beneficiary and event it ends up with (a refund takes its
    /// purchase's where it has none) and its amount in AUD. A payment with
    /// a spread is one line for each calendar month of its days inside the
    /// period (`date`, `spread`), whenever it was paid — unless `basis` is
    /// `PAID`. `spending` marks the ones household spending counts. Lines with no exchange
    /// rate are left out and reported in `unconverted`. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_spending_lines(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        account_id: Option<ID>,
        #[graphql(default)] basis: HouseholdSpendingBasis,
    ) -> Result<HouseholdSpendingLines> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(spending::lines(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            &from,
            &to,
            account_id.as_ref().map(|a| a.as_str()),
            basis.into(),
        )
        .await?
        .into())
    }
}
