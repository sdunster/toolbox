//! GraphQL types and resolver bodies for a household's investments: holdings,
//! their history, and what `household::portfolio` derives from it. Same guards
//! as the rest of the household API (see `household::service`).

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, anyhow};
use async_graphql::{Context, Enum, ID, InputObject, SimpleObject};

use crate::app::{App, HasDb, HasStorage};
use crate::db::{self, HoldingEventDetail as Detail, HouseholdHolding, prelude::*};
use crate::error::ApiError;
use crate::finance::{self, tax_year::FinancialYear};
use crate::household::portfolio::{self as pf, EventKind, Timeline};
use crate::household::service::household_instance;
use crate::household::{fx, portfolio_workbook as workbook};
use crate::storage::Handler as _;

use super::auth::actor;
use super::household::caller_user_id;

/// Most entries one call may add.
const MAX_NEW_EVENTS: usize = 50;
/// Most holdings one call may write (one transaction).
const MAX_WRITES: usize = 100;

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

impl HouseholdHoldingEventInput {
    fn raw(&self) -> Result<pf::EventInput> {
        let whole = |n: Option<i32>, what: &str| {
            n.map(|n| u32::try_from(n).map_err(|_| anyhow!("{what} can't be negative")))
                .transpose()
        };
        Ok(pf::EventInput {
            kind: Some(self.kind.into()),
            date: self.date.clone(),
            units: self.units.clone(),
            unit_price: self.unit_price.clone(),
            amount_cents: self.amount_cents,
            fees_cents: self.fees_cents,
            parcels: self
                .parcels
                .iter()
                .flatten()
                .map(|p| (p.buy_event_id.to_string(), p.units.clone()))
                .collect(),
            new_units: whole(self.new_units, "newUnits")?,
            old_units: whole(self.old_units, "oldUnits")?,
            person_ids: self
                .person_ids
                .iter()
                .flatten()
                .map(|p| p.to_string())
                .collect(),
            franked_cents: self.franked_cents,
            franking_credit_cents: self.franking_credit_cents,
            tax_withheld_cents: self.tax_withheld_cents,
            fx_rate: self.fx_rate.clone(),
            note: self.note.clone(),
        })
    }
}

#[derive(InputObject, Clone, Debug)]
pub struct HouseholdNewHoldingEventInput {
    pub holding_id: ID,
    pub event: HouseholdHoldingEventInput,
}

#[derive(InputObject, Clone, Debug)]
pub struct HouseholdPriceInput {
    pub symbol: String,
    /// The day the price was read (`YYYY-MM-DD`).
    pub date: String,
    /// In the holding's currency.
    pub unit_price: String,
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

/// Holdings with the same owners, added together.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdPortfolioGroup {
    pub owner_person_ids: Vec<ID>,
    pub figures: HouseholdReturnFigures,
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

// ── Reading ─────────────────────────────────────────────────────────────────

/// Every AUD/USD rate of the household, oldest first. Read whole: a holding
/// can go back decades, and a decade is about 2,500 rows.
async fn load_rates<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    holdings: &[HouseholdHolding],
) -> Result<Vec<(String, u64)>> {
    if holdings.iter().all(|h| h.fields.currency != "USD") {
        return Ok(Vec::new());
    }
    Ok(app
        .db()
        .list_household_fx_rates(instance_id, fx::PAIR_AUDUSD, "1980-01-01", "9999-12-31")
        .await?
        .into_iter()
        .map(|r| (r.date, r.rate_micros))
        .collect())
}

/// Every holding of an instance, read consistently: a write's result and
/// the version it is checked against must be the rows as they are now.
async fn load_holdings<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
) -> Result<Vec<HouseholdHolding>> {
    let listed = app
        .db()
        .list_household_holdings_by_instance(instance_id)
        .await?;
    let ids: Vec<&str> = listed.iter().map(|h| h.id.as_str()).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(app
        .db()
        .get_household_holdings(&ids)
        .await?
        .into_iter()
        .flatten()
        .collect())
}

/// [`load_holdings`], with one the index may not list yet.
async fn load_holdings_with<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    id: &str,
) -> Result<(Vec<HouseholdHolding>, usize)> {
    let mut all = load_holdings(app, instance_id).await?;
    if !all.iter().any(|h| h.id == id) {
        all.extend(
            app.db()
                .get_household_holdings(&[id])
                .await?
                .into_iter()
                .flatten()
                .filter(|h| h.instance_id == instance_id),
        );
    }
    let at = all
        .iter()
        .position(|h| h.id == id)
        .ok_or_else(|| ApiError::not_found("HouseholdHolding", id))?;
    Ok((all, at))
}

fn info(
    h: &HouseholdHolding,
    timeline: &Timeline,
    rates: &[(String, u64)],
) -> Result<(HouseholdHoldingInfo, pf::Figures)> {
    let today = finance::today_utc();
    let p = pf::position(h, timeline, rates, &today)
        .map_err(|e| anyhow!("{}: {e}", h.fields.symbol))?;
    let mut events = h.events.clone();
    pf::sort_events(&mut events);
    let parcels = p
        .replay
        .parcels
        .iter()
        .map(|parcel| {
            Ok(HouseholdParcel {
                buy_event_id: ID(parcel.buy_event_id.clone()),
                bought: parcel.bought.clone(),
                units: pf::format_units(parcel.units),
                cost_base_cents: parcel.cost_cents(),
                invested_cents: parcel.invested_cents,
                owners: parcel
                    .owners
                    .iter()
                    .map(|o| {
                        Ok(HouseholdParcelOwner {
                            person_id: ID(o.person_id.clone()),
                            acquired: o.acquired.clone(),
                            cost_base_cents: o.cost_cents,
                            held_twelve_months: pf::held_twelve_months(&o.acquired, &today)
                                .map_err(|e| anyhow!(e))?,
                        })
                    })
                    .collect::<Result<_>>()?,
            })
        })
        .collect::<Result<_>>()?;
    let info = HouseholdHoldingInfo {
        id: ID(h.id.clone()),
        symbol: h.fields.symbol.clone(),
        name: h.fields.name.clone(),
        currency: h.fields.currency.clone(),
        owner_person_ids: h.fields.owner_person_ids.iter().cloned().map(ID).collect(),
        account_id: h.fields.account_id.clone().map(ID),
        notes: h.fields.notes.clone(),
        units: pf::format_units(p.replay.units()),
        unit_price: p.price_micros.map(pf::format_price),
        price_date: h.price.as_ref().map(|p| p.date.clone()),
        figures: p.figures.into(),
        annualised_return_bps: p.annualised_bps,
        parcels,
        gains: p.replay.gains.iter().map(Into::into).collect(),
        events: events.iter().map(Into::into).collect(),
        problems: p.replay.problems,
    };
    Ok((info, p.figures))
}

async fn people_names<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
) -> Result<HashMap<String, String>> {
    Ok(app
        .db()
        .list_household_people_by_instance(instance_id)
        .await?
        .into_iter()
        .map(|p| (p.id, p.fields.name))
        .collect())
}

/// `householdPortfolio`.
pub async fn portfolio<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    person_id: Option<&str>,
) -> Result<HouseholdPortfolio> {
    household_instance(app, instance_id).await?;
    let holdings = load_holdings(app, instance_id).await?;
    let rates = load_rates(app, instance_id, &holdings).await?;
    let timeline = Timeline::of(&holdings);
    let mut groups: BTreeMap<Vec<String>, pf::Figures> = BTreeMap::new();
    let mut totals = pf::Figures::zero();
    let mut infos = Vec::new();
    for h in &holdings {
        let owners = &h.fields.owner_person_ids;
        if person_id.is_some_and(|p| !owners.iter().any(|o| o == p)) {
            continue;
        }
        let (i, figures) = info(h, &timeline, &rates)?;
        totals.add(&figures);
        groups
            .entry(owners.clone())
            .or_insert_with(pf::Figures::zero)
            .add(&figures);
        infos.push(i);
    }
    infos.sort_by(|a, b| (&a.symbol, &a.owner_person_ids).cmp(&(&b.symbol, &b.owner_person_ids)));
    let problems = timeline.problems();
    let names = if problems.is_empty() {
        HashMap::new()
    } else {
        people_names(app, instance_id).await?
    };
    Ok(HouseholdPortfolio {
        holdings: infos,
        groups: groups
            .into_iter()
            .map(|(owners, f)| HouseholdPortfolioGroup {
                owner_person_ids: owners.into_iter().map(ID).collect(),
                figures: f.into(),
            })
            .collect(),
        totals: totals.into(),
        problems: problems
            .into_iter()
            .map(|(p, m)| format!("{} is {m}", names.get(&p).unwrap_or(&p)))
            .collect(),
    })
}

/// `householdHolding`: `None` for one that's missing or not the caller's.
pub async fn holding<A: App + HasDb + Sync>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
) -> Result<Option<HouseholdHoldingInfo>> {
    let user = actor(ctx).require_user()?;
    let Some(h) = app
        .db()
        .get_household_holdings(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|h| user.is_member(&h.instance_id))
    else {
        return Ok(None);
    };
    household_instance(app, &h.instance_id).await?;
    let (all, at) = load_holdings_with(app, &h.instance_id, id).await?;
    let rates = load_rates(app, &h.instance_id, &all).await?;
    Ok(Some(info(&all[at], &Timeline::of(&all), &rates)?.0))
}

async fn year_report<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    financial_year: i32,
    person_id: Option<&str>,
) -> Result<(pf::TaxYear, Vec<HouseholdHolding>, HashMap<String, String>)> {
    household_instance(app, instance_id).await?;
    let year = FinancialYear::new(financial_year).map_err(|e| anyhow!(e))?;
    let names = people_names(app, instance_id).await?;
    if let Some(p) = person_id.filter(|p| !names.contains_key(*p)) {
        return Err(ApiError::not_found("HouseholdPerson", p).into());
    }
    let holdings = load_holdings(app, instance_id).await?;
    let rates = load_rates(app, instance_id, &holdings).await?;
    let report = pf::tax_year(&holdings, &rates, year.0, person_id).map_err(|e| anyhow!(e))?;
    Ok((report, holdings, names))
}

/// `householdInvestmentTaxYear`.
pub async fn tax_year<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    financial_year: i32,
    person_id: Option<&str>,
) -> Result<HouseholdInvestmentTaxYear> {
    let (report, holdings, _) = year_report(app, instance_id, financial_year, person_id).await?;
    let symbol = |id: &str| {
        holdings
            .iter()
            .find(|h| h.id == id)
            .map_or(id, |h| h.fields.symbol.as_str())
            .to_string()
    };
    Ok(HouseholdInvestmentTaxYear {
        financial_year: report.year,
        people: report.people.into_iter().map(Into::into).collect(),
        gains: report.gains.iter().map(Into::into).collect(),
        dividends: report
            .dividends
            .into_iter()
            .map(|d| HouseholdDividend {
                holding_id: ID(d.holding_id),
                event_id: ID(d.event_id),
                person_id: ID(d.person_id),
                date: d.date,
                amount_cents: d.amount_cents,
                franked_cents: d.franked_cents,
                franking_credit_cents: d.franking_credit_cents,
                tax_withheld_cents: d.tax_withheld_cents,
                counted: d.resident,
            })
            .collect(),
        problems: report
            .problems
            .into_iter()
            .map(|(h, m)| match h {
                Some(h) => format!("{}: {m}", symbol(&h)),
                None => m,
            })
            .collect(),
    })
}

/// `downloadHouseholdInvestmentWorkbook`.
pub async fn download_workbook<A: App + HasDb + HasStorage + Sync>(
    app: &A,
    instance_id: &str,
    financial_year: i32,
    person_id: Option<&str>,
) -> Result<String> {
    let (report, holdings, names) =
        year_report(app, instance_id, financial_year, person_id).await?;
    let bytes = workbook::render(
        &report,
        &workbook::Names {
            people: names
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect(),
            holdings: holdings.iter().map(|h| (h.id.as_str(), h)).collect(),
        },
    )
    .map_err(|e| anyhow!("Failed to build the workbook: {e}"))?;
    let filename = workbook::filename(report.year);
    let key = format!("exports/{instance_id}/{}/{filename}", nanoid::nanoid!());
    app.storage()
        .put_bytes(
            &key,
            &bytes,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        )
        .await?;
    app.storage().presign_get_download(&key, &filename).await
}

// ── Writing ─────────────────────────────────────────────────────────────────

async fn validated_fields<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    input: &HouseholdHoldingInput,
    current: Option<&HouseholdHolding>,
    holdings: &[HouseholdHolding],
) -> Result<db::HouseholdHoldingFields> {
    let people: Vec<String> = people_names(app, instance_id).await?.into_keys().collect();
    let accounts: Vec<String> = app
        .db()
        .list_household_accounts_by_instance(instance_id)
        .await?
        .into_iter()
        .map(|a| a.id)
        .collect();
    let owners: Vec<String> = input
        .owner_person_ids
        .iter()
        .map(|p| p.to_string())
        .collect();
    pf::validate_holding(
        &pf::HoldingInput {
            symbol: &input.symbol,
            name: &input.name,
            currency: input.currency.as_deref(),
            owner_person_ids: &owners,
            account_id: input.account_id.as_ref().map(|a| a.as_str()),
            notes: input.notes.as_deref(),
        },
        current,
        holdings,
        &people,
        &accounts,
    )
    .map_err(|e| anyhow!(e))
}

/// Write the holdings at `changed`, refused whole unless every one's history
/// still works out, and return them as they now stand.
async fn save<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    mut all: Vec<HouseholdHolding>,
    changed: &[usize],
) -> Result<Vec<HouseholdHoldingInfo>> {
    if changed.len() > MAX_WRITES {
        return Err(anyhow!(
            "at most {MAX_WRITES} holdings can be changed at once"
        ));
    }
    let rates = load_rates(app, instance_id, &all).await?;
    let timeline = Timeline::of(&all);
    let now = crate::clock::now_sec();
    let mut infos = Vec::new();
    for &i in changed {
        let h = &mut all[i];
        h.version += 1;
        h.updated_at = now;
        infos.push(info(h, &timeline, &rates)?.0);
    }
    let rows: Vec<HouseholdHolding> = changed.iter().map(|&i| all[i].clone()).collect();
    if !rows.is_empty() && !app.db().save_household_holdings(&rows).await? {
        return Err(
            ApiError::conflict("A holding changed while you were editing it — try again").into(),
        );
    }
    Ok(infos)
}

/// The instance a holding is in, if the caller may see it.
async fn instance_of<A: App + HasDb + Sync>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
) -> Result<String> {
    let user = actor(ctx).require_user()?;
    let instance_id = app
        .db()
        .get_household_holdings(&[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .filter(|h| user.is_member(&h.instance_id))
        .ok_or_else(|| ApiError::not_found("HouseholdHolding", id))?
        .instance_id;
    household_instance(app, &instance_id).await?;
    Ok(instance_id)
}

pub async fn create_holding<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    input: &HouseholdHoldingInput,
) -> Result<HouseholdHoldingInfo> {
    household_instance(app, instance_id).await?;
    let mut all = load_holdings(app, instance_id).await?;
    let fields = validated_fields(app, instance_id, input, None, &all).await?;
    all.push(HouseholdHolding {
        id: crate::dynamodb::new_id(),
        instance_id: instance_id.to_string(),
        fields,
        events: vec![],
        price: None,
        version: 0,
        created_at: crate::clock::now_sec(),
        updated_at: 0,
    });
    let at = all.len() - 1;
    Ok(save(app, instance_id, all, &[at]).await?.remove(0))
}

pub async fn update_holding<A: App + HasDb + Sync>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
    input: &HouseholdHoldingInput,
) -> Result<HouseholdHoldingInfo> {
    let instance_id = instance_of(ctx, app, id).await?;
    let (mut all, at) = load_holdings_with(app, &instance_id, id).await?;
    let fields = validated_fields(app, &instance_id, input, Some(&all[at]), &all).await?;
    if fields.symbol != all[at].fields.symbol || fields.currency != all[at].fields.currency {
        // The price was another security's, or in another currency.
        all[at].price = None;
    }
    all[at].fields = fields;
    Ok(save(app, &instance_id, all, &[at]).await?.remove(0))
}

/// Only one with no history: entries are removed one by one, on purpose.
pub async fn delete_holding<A: App + HasDb + Sync>(
    ctx: &Context<'_>,
    app: &A,
    id: &str,
) -> Result<String> {
    let instance_id = instance_of(ctx, app, id).await?;
    let (all, at) = load_holdings_with(app, &instance_id, id).await?;
    if !all[at].events.is_empty() {
        return Err(ApiError::conflict(
            "This holding has a history, so it can't be deleted: remove its entries first",
        )
        .into());
    }
    if !app
        .db()
        .delete_household_holding(id, all[at].version)
        .await?
    {
        return Err(ApiError::conflict("The holding changed — try again").into());
    }
    Ok(id.to_string())
}

/// The latest date an entry or a price may have. A day past UTC's, because
/// an Australian morning is still yesterday there.
fn last_day() -> Result<String> {
    finance::add_days(&finance::today_utc(), 1).map_err(|e| anyhow!(e))
}

/// `addHouseholdHoldingEvents`: all of them or none.
pub async fn add_events<A: App + HasDb + Sync>(
    ctx: &Context<'_>,
    app: &A,
    instance_id: &str,
    inputs: &[HouseholdNewHoldingEventInput],
    allow_duplicates: bool,
) -> Result<Vec<HouseholdHoldingInfo>> {
    household_instance(app, instance_id).await?;
    if inputs.is_empty() || inputs.len() > MAX_NEW_EVENTS {
        return Err(anyhow!("give 1 to {MAX_NEW_EVENTS} entries"));
    }
    let mut all = load_holdings(app, instance_id).await?;
    let last_day = last_day()?;
    let now = crate::clock::now_sec();
    let mut changed: Vec<usize> = Vec::new();
    for (n, input) in inputs.iter().enumerate() {
        let id = input.holding_id.as_str();
        let at = match all.iter().position(|h| h.id == id) {
            Some(at) => at,
            // Created a moment ago: not in the index yet.
            None => {
                let (with, at) = load_holdings_with(app, instance_id, id).await?;
                let missing = with
                    .into_iter()
                    .nth(at)
                    .ok_or_else(|| ApiError::not_found("HouseholdHolding", id))?;
                all.push(missing);
                all.len() - 1
            }
        };
        let h = &mut all[at];
        let named = |e: String| anyhow!("entry {} ({}): {e}", n + 1, h.fields.symbol);
        let (date, detail, fx_rate_micros, note) =
            pf::build_event(&input.event.raw()?, &h.fields, &last_day).map_err(named)?;
        if !allow_duplicates
            && h.events
                .iter()
                .any(|e| e.date == date && e.detail == detail)
        {
            return Err(named(format!(
                "the same entry on {date} is already recorded; pass allowDuplicates if there \
                 really were two"
            )));
        }
        if h.events.len() >= pf::MAX_EVENTS {
            return Err(named(format!(
                "a holding keeps at most {} entries",
                pf::MAX_EVENTS
            )));
        }
        h.events.push(db::HoldingEvent {
            id: crate::dynamodb::new_id(),
            date,
            detail,
            fx_rate_micros,
            note,
            created_by_user_id: caller_user_id(ctx).map(str::to_string),
            created_at: now,
        });
        if !changed.contains(&at) {
            changed.push(at);
        }
    }
    save(app, instance_id, all, &changed).await
}

pub async fn update_event<A: App + HasDb + Sync>(
    ctx: &Context<'_>,
    app: &A,
    holding_id: &str,
    event_id: &str,
    input: &HouseholdHoldingEventInput,
) -> Result<HouseholdHoldingInfo> {
    let instance_id = instance_of(ctx, app, holding_id).await?;
    let (mut all, at) = load_holdings_with(app, &instance_id, holding_id).await?;
    let h = &mut all[at];
    let (date, detail, fx_rate_micros, note) =
        pf::build_event(&input.raw()?, &h.fields, &last_day()?).map_err(|e| anyhow!(e))?;
    let event = h
        .events
        .iter_mut()
        .find(|e| e.id == event_id)
        .ok_or_else(|| ApiError::not_found("HouseholdHoldingEvent", event_id))?;
    event.date = date;
    event.detail = detail;
    event.fx_rate_micros = fx_rate_micros;
    event.note = note;
    Ok(save(app, &instance_id, all, &[at]).await?.remove(0))
}

pub async fn remove_event<A: App + HasDb + Sync>(
    ctx: &Context<'_>,
    app: &A,
    holding_id: &str,
    event_id: &str,
) -> Result<HouseholdHoldingInfo> {
    let instance_id = instance_of(ctx, app, holding_id).await?;
    let (mut all, at) = load_holdings_with(app, &instance_id, holding_id).await?;
    let before = all[at].events.len();
    all[at].events.retain(|e| e.id != event_id);
    if all[at].events.len() == before {
        return Err(ApiError::not_found("HouseholdHoldingEvent", event_id).into());
    }
    Ok(save(app, &instance_id, all, &[at]).await?.remove(0))
}

/// `setHouseholdPrices`: each goes to every holding of its symbol. One older
/// than a holding's price is ignored; a symbol nobody holds is refused.
pub async fn set_prices<A: App + HasDb + Sync>(
    app: &A,
    instance_id: &str,
    prices: &[HouseholdPriceInput],
) -> Result<Vec<HouseholdHoldingInfo>> {
    household_instance(app, instance_id).await?;
    let mut all = load_holdings(app, instance_id).await?;
    let last_day = last_day()?;
    let mut changed: Vec<usize> = Vec::new();
    for p in prices {
        let symbol = pf::normalize_symbol(&p.symbol).map_err(|e| anyhow!(e))?;
        let named = |e: String| anyhow!("{symbol}: {e}");
        let date = finance::validate_item_date(&p.date).map_err(named)?;
        if date > last_day {
            return Err(named(format!("{date} is in the future")));
        }
        let unit_price_micros = pf::parse_price(&p.unit_price).map_err(named)?;
        let mut found = false;
        for (i, h) in all.iter_mut().enumerate() {
            if h.fields.symbol != symbol {
                continue;
            }
            found = true;
            let price = db::HoldingPrice {
                date: date.clone(),
                unit_price_micros,
            };
            let newer = h.price.as_ref().is_none_or(|old| old.date <= date);
            if newer && h.price.as_ref() != Some(&price) {
                h.price = Some(price);
                if !changed.contains(&i) {
                    changed.push(i);
                }
            }
        }
        if !found {
            return Err(named("nothing is held under that symbol".into()));
        }
    }
    save(app, instance_id, all, &changed).await
}
