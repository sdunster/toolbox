//! GraphQL types for a household's investments (see CLAUDE.md's
//! "Investments" entry), and their conversions from and to
//! `household::service::portfolio`, which holds the operations.

use async_graphql::{Enum, ID, InputObject, SimpleObject};

use crate::db::{self, HoldingEventDetail as Detail};
use crate::household::portfolio::{self as pf, EventKind};
use crate::household::service::portfolio;

use super::household::{id_strings, into_all};

/// What an entry in a holding's history records.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
#[graphql(remote = "pf::EventKind")]
pub enum HouseholdHoldingEventKind {
    Buy,
    Sell,
    /// Or a consolidation.
    Split,
    /// Resets the cost base to market value on that day, and the date
    /// acquired to it.
    BecameResident,
    /// A deemed sale at market value (CGT event I1), then the same reset.
    CeasedResident,
    /// Cash out of capital: lowers the cost base.
    ReturnOfCapital,
    /// A change to the cost base with no cash, such as an AMIT statement's.
    CostBaseAdjustment,
    Dividend,
}

#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
#[graphql(remote = "pf::Treatment")]
pub enum HouseholdGainTreatment {
    /// Held at least 12 months: the 50% discount applies.
    Discount,
    NoDiscount,
    Loss,
    /// Made while a foreign resident: listed, not counted.
    ForeignResident,
}

/// `createHouseholdHolding`/`updateHouseholdHolding`'s argument (update is a
/// full replace). Owners and currency can't change once there is a history.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdHoldingInput {
    /// `VAS.AX`, `AAPL`; stored uppercase.
    pub symbol: String,
    pub name: String,
    /// The currency it trades in; `null`/blank means `AUD`.
    pub currency: Option<String>,
    /// One person, or several who own it jointly in equal shares.
    pub owner_person_ids: Vec<ID>,
    /// The brokerage account it is held in.
    pub account_id: Option<ID>,
    pub notes: Option<String>,
}

impl From<HouseholdHoldingInput> for portfolio::HoldingInput {
    fn from(h: HouseholdHoldingInput) -> Self {
        Self {
            symbol: h.symbol,
            name: h.name,
            currency: h.currency,
            owner_person_ids: id_strings(h.owner_person_ids),
            account_id: h.account_id.map(|a| a.0),
            notes: h.notes,
        }
    }
}

#[derive(InputObject, Clone, Debug)]
pub struct HouseholdParcelInput {
    /// The `BUY` entry that made the parcel.
    pub buy_event_id: ID,
    /// In units as they were on the day of the sale.
    pub units: String,
}

/// One entry. Which fields apply depends on `kind`; one that doesn't is
/// refused. Amounts are in the holding's currency.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdHoldingEventInput {
    pub kind: HouseholdHoldingEventKind,
    /// `YYYY-MM-DD`: for a trade, the contract date (not settlement).
    pub date: String,
    /// `BUY`/`SELL`: how many, up to 8 decimals. `SPLIT`: optionally the
    /// whole holding afterwards, when rounding changed it.
    pub units: Option<String>,
    /// `BUY`/`SELL`: give this or `amountCents`. A residency change: the
    /// market value of one unit that day. Up to 6 decimals.
    pub unit_price: Option<String>,
    /// `BUY`/`SELL`: the total before fees. `RETURN_OF_CAPITAL`: the cash
    /// paid. `COST_BASE_ADJUSTMENT`: signed. `DIVIDEND`: before any tax
    /// withheld, franking credits not included.
    pub amount_cents: Option<i64>,
    /// `BUY`/`SELL`: brokerage.
    pub fees_cents: Option<i64>,
    /// `SELL`: the parcels sold; first in, first out when left out.
    pub parcels: Option<Vec<HouseholdParcelInput>>,
    /// `SPLIT`: 4 and 1 for a 4-for-1; 1 and 10 for a 1-for-10
    /// consolidation.
    pub new_units: Option<i32>,
    pub old_units: Option<i32>,
    /// A residency change: which owners' it was; all when left out.
    pub person_ids: Option<Vec<ID>>,
    pub franked_cents: Option<i64>,
    pub franking_credit_cents: Option<i64>,
    pub tax_withheld_cents: Option<i64>,
    /// Units of the holding's currency per 1 AUD that day. Left out, the
    /// household's loaded rate is used (USD only).
    pub fx_rate: Option<String>,
    pub note: Option<String>,
}

impl From<HouseholdHoldingEventInput> for portfolio::EventInput {
    fn from(e: HouseholdHoldingEventInput) -> Self {
        Self {
            kind: e.kind.into(),
            date: e.date,
            units: e.units,
            unit_price: e.unit_price,
            amount_cents: e.amount_cents,
            fees_cents: e.fees_cents,
            parcels: e
                .parcels
                .into_iter()
                .flatten()
                .map(|p| (p.buy_event_id.0, p.units))
                .collect(),
            new_units: e.new_units,
            old_units: e.old_units,
            person_ids: id_strings(e.person_ids.unwrap_or_default()),
            franked_cents: e.franked_cents,
            franking_credit_cents: e.franking_credit_cents,
            tax_withheld_cents: e.tax_withheld_cents,
            fx_rate: e.fx_rate,
            note: e.note,
        }
    }
}

#[derive(InputObject, Clone, Debug)]
pub struct HouseholdNewHoldingEventInput {
    pub holding_id: ID,
    pub event: HouseholdHoldingEventInput,
}

impl From<HouseholdNewHoldingEventInput> for portfolio::NewEvent {
    fn from(n: HouseholdNewHoldingEventInput) -> Self {
        Self {
            holding_id: n.holding_id.0,
            event: n.event.into(),
        }
    }
}

#[derive(InputObject, Clone, Debug)]
pub struct HouseholdPriceInput {
    pub symbol: String,
    /// The day the price was read (`YYYY-MM-DD`).
    pub date: String,
    /// In the holding's currency.
    pub unit_price: String,
}

impl From<HouseholdPriceInput> for portfolio::PriceInput {
    fn from(p: HouseholdPriceInput) -> Self {
        Self {
            symbol: p.symbol,
            date: p.date,
            unit_price: p.unit_price,
        }
    }
}

/// An AUD summary of one holding or several. A market figure is `null` when
/// a holding has no price recorded.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdReturnFigures {
    /// For tax, of what is held now.
    pub cost_base_cents: i64,
    /// What was actually paid for what is held now. Differs from the cost
    /// base after a residency reset or an adjustment.
    pub invested_cents: i64,
    /// Everything ever paid, including for units since sold.
    pub bought_cents: i64,
    pub market_value_cents: Option<i64>,
    /// Market value less what was paid.
    pub unrealised_cents: Option<i64>,
    /// Market value less the cost base: what selling would add to taxable
    /// gains, before any discount.
    pub unrealised_taxable_cents: Option<i64>,
    pub realised_cents: i64,
    /// Dividends after tax withheld, and capital returned.
    pub income_cents: i64,
    pub total_return_cents: Option<i64>,
    /// `totalReturnCents` as a percentage of `boughtCents`, in basis points.
    pub total_return_bps: Option<i64>,
}

impl From<pf::Figures> for HouseholdReturnFigures {
    fn from(f: pf::Figures) -> Self {
        Self {
            cost_base_cents: f.cost_base_cents,
            invested_cents: f.invested_cents,
            bought_cents: f.bought_cents,
            market_value_cents: f.market_value_cents,
            unrealised_cents: f.unrealised_cents(),
            unrealised_taxable_cents: f.unrealised_taxable_cents(),
            realised_cents: f.realised_cents,
            income_cents: f.income_cents,
            total_return_cents: f.total_return_cents(),
            total_return_bps: f.total_return_bps(),
        }
    }
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdParcelOwner {
    pub person_id: ID,
    /// The day it counts as acquired for CGT.
    pub acquired: String,
    /// AUD.
    pub cost_base_cents: i64,
    /// Whether a sale today would get the 12-month discount.
    pub held_twelve_months: bool,
}

/// What is left of one purchase.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdParcel {
    pub buy_event_id: ID,
    pub bought: String,
    /// In today's units.
    pub units: String,
    /// AUD.
    pub cost_base_cents: i64,
    pub invested_cents: i64,
    pub owners: Vec<HouseholdParcelOwner>,
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdParcelPick {
    pub buy_event_id: ID,
    pub units: String,
}

/// One entry in a holding's history, as recorded. See
/// `HouseholdHoldingEventInput` for what each field means.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdHoldingEvent {
    pub id: ID,
    pub kind: HouseholdHoldingEventKind,
    pub date: String,
    pub units: Option<String>,
    pub unit_price: Option<String>,
    pub amount_cents: Option<i64>,
    pub fees_cents: Option<i64>,
    pub parcels: Vec<HouseholdParcelPick>,
    pub new_units: Option<i32>,
    pub old_units: Option<i32>,
    pub person_ids: Vec<ID>,
    pub franked_cents: Option<i64>,
    pub franking_credit_cents: Option<i64>,
    pub tax_withheld_cents: Option<i64>,
    pub fx_rate: Option<String>,
    pub note: Option<String>,
    pub created_at: i64,
}

impl From<&db::HoldingEvent> for HouseholdHoldingEvent {
    fn from(e: &db::HoldingEvent) -> Self {
        let mut v = Self {
            id: ID(e.id.clone()),
            kind: EventKind::of(&e.detail).into(),
            date: e.date.clone(),
            units: None,
            unit_price: None,
            amount_cents: None,
            fees_cents: None,
            parcels: vec![],
            new_units: None,
            old_units: None,
            person_ids: vec![],
            franked_cents: None,
            franking_credit_cents: None,
            tax_withheld_cents: None,
            fx_rate: e.fx_rate_micros.map(|r| pf::format_price(r as i64)),
            note: e.note.clone(),
            created_at: e.created_at as i64,
        };
        match &e.detail {
            Detail::Buy {
                units,
                amount_cents,
                fees_cents,
            } => {
                v.units = Some(pf::format_units(*units));
                v.amount_cents = Some(*amount_cents);
                v.fees_cents = Some(*fees_cents);
            }
            Detail::Sell {
                units,
                amount_cents,
                fees_cents,
                parcels,
            } => {
                v.units = Some(pf::format_units(*units));
                v.amount_cents = Some(*amount_cents);
                v.fees_cents = Some(*fees_cents);
                v.parcels = parcels
                    .iter()
                    .map(|p| HouseholdParcelPick {
                        buy_event_id: ID(p.buy_event_id.clone()),
                        units: pf::format_units(p.units),
                    })
                    .collect();
            }
            Detail::Split {
                new_units,
                old_units,
                total_after,
            } => {
                v.new_units = Some(*new_units as i32);
                v.old_units = Some(*old_units as i32);
                v.units = total_after.map(pf::format_units);
            }
            Detail::BecameResident {
                unit_price_micros,
                person_ids,
            }
            | Detail::CeasedResident {
                unit_price_micros,
                person_ids,
            } => {
                v.unit_price = Some(pf::format_price(*unit_price_micros));
                v.person_ids = person_ids.iter().cloned().map(ID).collect();
            }
            Detail::ReturnOfCapital { amount_cents }
            | Detail::CostBaseAdjustment { amount_cents } => {
                v.amount_cents = Some(*amount_cents);
            }
            Detail::Dividend {
                amount_cents,
                franked_cents,
                franking_credit_cents,
                tax_withheld_cents,
            } => {
                v.amount_cents = Some(*amount_cents);
                v.franked_cents = Some(*franked_cents);
                v.franking_credit_cents = Some(*franking_credit_cents);
                v.tax_withheld_cents = Some(*tax_withheld_cents);
            }
        }
        v
    }
}

/// One owner's gain or loss on one parcel. AUD.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdGain {
    pub holding_id: ID,
    pub event_id: ID,
    pub kind: HouseholdHoldingEventKind,
    pub person_id: ID,
    pub date: String,
    pub acquired: String,
    /// The whole holding's, of which this owner has one `ownerCount`th.
    pub units: String,
    pub owner_count: i32,
    /// After brokerage.
    pub proceeds_cents: i64,
    pub cost_base_cents: i64,
    pub gain_cents: i64,
    pub treatment: HouseholdGainTreatment,
}

impl From<&pf::GainRow> for HouseholdGain {
    fn from(g: &pf::GainRow) -> Self {
        Self {
            holding_id: ID(g.holding_id.clone()),
            event_id: ID(g.event_id.clone()),
            kind: g.kind.into(),
            person_id: ID(g.person_id.clone()),
            date: g.date.clone(),
            acquired: g.acquired.clone(),
            units: pf::format_units(g.units),
            owner_count: g.owner_count as i32,
            proceeds_cents: g.proceeds_cents,
            cost_base_cents: g.cost_cents,
            gain_cents: g.gain_cents,
            treatment: g.treatment.into(),
        }
    }
}

/// One security held by one person, or jointly, as it stands today.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdHoldingInfo {
    pub id: ID,
    pub symbol: String,
    pub name: String,
    pub currency: String,
    pub owner_person_ids: Vec<ID>,
    pub account_id: Option<ID>,
    pub notes: Option<String>,
    pub units: String,
    /// In the holding's currency and today's units.
    pub unit_price: Option<String>,
    pub price_date: Option<String>,
    pub figures: HouseholdReturnFigures,
    /// Money-weighted yearly return in basis points; `null` in the first
    /// year or without a price.
    pub annualised_return_bps: Option<i64>,
    pub parcels: Vec<HouseholdParcel>,
    pub gains: Vec<HouseholdGain>,
    /// In the order they apply.
    pub events: Vec<HouseholdHoldingEvent>,
    /// What makes its figures doubtful.
    pub problems: Vec<String>,
}

impl From<portfolio::ValuedHolding> for HouseholdHoldingInfo {
    fn from(v: portfolio::ValuedHolding) -> Self {
        let (h, p) = (v.holding, v.position);
        let parcels = p
            .replay
            .parcels
            .iter()
            .zip(v.held_twelve_months)
            .map(|(parcel, held)| HouseholdParcel {
                buy_event_id: ID(parcel.buy_event_id.clone()),
                bought: parcel.bought.clone(),
                units: pf::format_units(parcel.units),
                cost_base_cents: parcel.cost_cents(),
                invested_cents: parcel.invested_cents,
                owners: parcel
                    .owners
                    .iter()
                    .zip(held)
                    .map(|(o, held_twelve_months)| HouseholdParcelOwner {
                        person_id: ID(o.person_id.clone()),
                        acquired: o.acquired.clone(),
                        cost_base_cents: o.cost_cents,
                        held_twelve_months,
                    })
                    .collect(),
            })
            .collect();
        Self {
            id: ID(h.id),
            symbol: h.fields.symbol,
            name: h.fields.name,
            currency: h.fields.currency,
            owner_person_ids: into_all(h.fields.owner_person_ids),
            account_id: h.fields.account_id.map(ID),
            notes: h.fields.notes,
            units: pf::format_units(p.replay.units()),
            unit_price: p.price_micros.map(pf::format_price),
            price_date: h.price.map(|p| p.date),
            figures: p.figures.into(),
            annualised_return_bps: p.annualised_bps,
            parcels,
            gains: p.replay.gains.iter().map(Into::into).collect(),
            events: h.events.iter().map(Into::into).collect(),
            problems: p.replay.problems,
        }
    }
}

/// Holdings with the same owners, added together.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdPortfolioGroup {
    pub owner_person_ids: Vec<ID>,
    pub figures: HouseholdReturnFigures,
}

impl From<portfolio::OwnerGroup> for HouseholdPortfolioGroup {
    fn from(g: portfolio::OwnerGroup) -> Self {
        Self {
            owner_person_ids: into_all(g.owner_person_ids),
            figures: g.figures.into(),
        }
    }
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdPortfolio {
    /// By symbol.
    pub holdings: Vec<HouseholdHoldingInfo>,
    pub groups: Vec<HouseholdPortfolioGroup>,
    pub totals: HouseholdReturnFigures,
    /// Residency dates that contradict each other.
    pub problems: Vec<String>,
}

impl From<portfolio::Portfolio> for HouseholdPortfolio {
    fn from(p: portfolio::Portfolio) -> Self {
        Self {
            holdings: into_all(p.holdings),
            groups: into_all(p.groups),
            totals: p.totals.into(),
            problems: p.problems,
        }
    }
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdDividend {
    pub holding_id: ID,
    pub event_id: ID,
    pub person_id: ID,
    pub date: String,
    pub amount_cents: i64,
    pub franked_cents: i64,
    pub franking_credit_cents: i64,
    pub tax_withheld_cents: i64,
    /// `false`: paid while a foreign resident, so not counted.
    pub counted: bool,
}

impl From<pf::DividendRow> for HouseholdDividend {
    fn from(d: pf::DividendRow) -> Self {
        Self {
            holding_id: ID(d.holding_id),
            event_id: ID(d.event_id),
            person_id: ID(d.person_id),
            date: d.date,
            amount_cents: d.amount_cents,
            franked_cents: d.franked_cents,
            franking_credit_cents: d.franking_credit_cents,
            tax_withheld_cents: d.tax_withheld_cents,
            counted: d.resident,
        }
    }
}

/// One person's year. The five nullable figures are `null` from 2027–28,
/// when the 50% discount no longer applies — see the year's `problems`.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdPersonTaxYear {
    pub person_id: ID,
    pub discount_gains_cents: i64,
    pub other_gains_cents: i64,
    /// Both of the above, before losses and the discount.
    pub total_gains_cents: i64,
    /// Positive.
    pub losses_cents: i64,
    pub foreign_resident_gains_cents: i64,
    /// Only losses recorded here.
    pub losses_brought_forward_cents: Option<i64>,
    pub losses_applied_cents: Option<i64>,
    pub discount_cents: Option<i64>,
    pub net_capital_gain_cents: Option<i64>,
    pub losses_carried_forward_cents: Option<i64>,
    pub dividends_cents: i64,
    pub franked_cents: i64,
    pub unfranked_cents: i64,
    pub franking_credits_cents: i64,
    pub tax_withheld_cents: i64,
}

impl From<pf::PersonYear> for HouseholdPersonTaxYear {
    fn from(p: pf::PersonYear) -> Self {
        Self {
            total_gains_cents: p.total_gains_cents(),
            person_id: ID(p.person_id),
            discount_gains_cents: p.discount_gains_cents,
            other_gains_cents: p.other_gains_cents,
            losses_cents: p.losses_cents,
            foreign_resident_gains_cents: p.foreign_resident_gains_cents,
            losses_brought_forward_cents: p.losses_brought_forward_cents,
            losses_applied_cents: p.losses_applied_cents,
            discount_cents: p.discount_cents,
            net_capital_gain_cents: p.net_capital_gain_cents,
            losses_carried_forward_cents: p.losses_carried_forward_cents,
            dividends_cents: p.dividends_cents,
            franked_cents: p.franked_cents,
            unfranked_cents: p.unfranked_cents,
            franking_credits_cents: p.franking_credits_cents,
            tax_withheld_cents: p.tax_withheld_cents,
        }
    }
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdInvestmentTaxYear {
    /// The year it starts in.
    pub financial_year: i32,
    pub people: Vec<HouseholdPersonTaxYear>,
    pub gains: Vec<HouseholdGain>,
    pub dividends: Vec<HouseholdDividend>,
    pub problems: Vec<String>,
}

impl From<portfolio::InvestmentYear> for HouseholdInvestmentTaxYear {
    fn from(y: portfolio::InvestmentYear) -> Self {
        Self {
            financial_year: y.year,
            people: into_all(y.people),
            gains: y.gains.iter().map(Into::into).collect(),
            dividends: into_all(y.dividends),
            problems: y.problems,
        }
    }
}
