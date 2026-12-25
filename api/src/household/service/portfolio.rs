//! Investments: what each person holds, recorded as a history of entries, and
//! what follows from it.
//!
//! Only the entries are stored. Units, parcels, gains and returns are replayed
//! from them on every read (`household::portfolio`), and every write replays
//! first and is refused whole when a history no longer works out.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, anyhow};

use super::{household_instance, one};
use crate::access::{Actor, Writer};
use crate::app::{HasDb, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance::{self, tax_year::FinancialYear};
use crate::household::portfolio::{self as pf, Timeline};
use crate::household::{fx, portfolio_workbook};
use crate::storage::Handler as _;

/// A holding as a caller gives it, whole.
#[derive(Clone, Debug)]
pub struct HoldingInput {
    pub symbol: String,
    pub name: String,
    /// The currency it trades in; `None` or blank means `AUD`.
    pub currency: Option<String>,
    /// One person, or several who own it jointly in equal shares.
    pub owner_person_ids: Vec<String>,
    /// The brokerage account it is held in.
    pub account_id: Option<String>,
    pub notes: Option<String>,
}

/// An entry as a caller gives it, whole. Which fields apply depends on `kind`;
/// one that doesn't is refused. Amounts are in the holding's currency.
#[derive(Clone, Debug)]
pub struct EventInput {
    pub kind: pf::EventKind,
    pub date: String,
    pub units: Option<String>,
    pub unit_price: Option<String>,
    pub amount_cents: Option<i64>,
    pub fees_cents: Option<i64>,
    /// The parcels sold, each the id of the buy that made it and how many
    /// units. None means first in, first out.
    pub parcels: Vec<(String, String)>,
    pub new_units: Option<i32>,
    pub old_units: Option<i32>,
    /// Whose residency changed. None means every owner's.
    pub person_ids: Vec<String>,
    pub franked_cents: Option<i64>,
    pub franking_credit_cents: Option<i64>,
    pub tax_withheld_cents: Option<i64>,
    /// Units of the holding's currency per 1 AUD that day.
    pub fx_rate: Option<String>,
    pub note: Option<String>,
}

/// An entry to add to a holding.
#[derive(Clone, Debug)]
pub struct NewEvent {
    pub holding_id: String,
    pub event: EventInput,
}

/// What one unit of a security was worth on a day.
#[derive(Clone, Debug)]
pub struct PriceInput {
    pub symbol: String,
    pub date: String,
    /// In the holding's currency.
    pub unit_price: String,
}

/// A holding and what its history comes to today.
#[derive(Clone, Debug)]
pub struct ValuedHolding {
    /// Its entries are in the order they apply.
    pub holding: db::HouseholdHolding,
    pub position: pf::Position,
    /// For each of the position's parcels, whether each of its owners would
    /// get the 12-month discount on a sale today.
    pub held_twelve_months: Vec<Vec<bool>>,
}

/// Holdings with the same owners, added together.
#[derive(Clone, Debug)]
pub struct OwnerGroup {
    pub owner_person_ids: Vec<String>,
    pub figures: pf::Figures,
}

/// A household's investments.
#[derive(Clone, Debug)]
pub struct Portfolio {
    pub holdings: Vec<ValuedHolding>,
    pub groups: Vec<OwnerGroup>,
    pub totals: pf::Figures,
    /// Residency dates that contradict each other.
    pub problems: Vec<String>,
}

/// One financial year's gains and dividends.
#[derive(Clone, Debug)]
pub struct InvestmentYear {
    /// The year it starts in.
    pub year: i32,
    pub people: Vec<pf::PersonYear>,
    pub gains: Vec<pf::GainRow>,
    pub dividends: Vec<pf::DividendRow>,
    /// Each names the holding it is about, if it is about one.
    pub problems: Vec<String>,
}

/// Most entries one call may add.
const MAX_NEW_EVENTS: usize = 50;
/// Most holdings one call may write (one transaction).
const MAX_WRITES: usize = 100;

/// Every holding as it stands (or one person's, shared ones included), by
/// symbol, with totals per set of owners.
pub async fn overview(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    person_id: Option<&str>,
) -> Result<Portfolio> {
    who.require_member(instance_id)?;
    household_instance(app, instance_id).await?;
    let holdings = load_holdings(app, instance_id).await?;
    let rates = load_rates(app, instance_id, &holdings).await?;
    let timeline = Timeline::of(&holdings);
    let mut groups: BTreeMap<Vec<String>, pf::Figures> = BTreeMap::new();
    let mut totals = pf::Figures::zero();
    let mut out = Vec::new();
    for h in &holdings {
        let owners = &h.fields.owner_person_ids;
        if person_id.is_some_and(|p| !owners.iter().any(|o| o == p)) {
            continue;
        }
        let v = valued(h, &timeline, &rates)?;
        totals.add(&v.position.figures);
        groups
            .entry(owners.clone())
            .or_insert_with(pf::Figures::zero)
            .add(&v.position.figures);
        out.push(v);
    }
    out.sort_by(|a, b| {
        let (a, b) = (&a.holding.fields, &b.holding.fields);
        (&a.symbol, &a.owner_person_ids).cmp(&(&b.symbol, &b.owner_person_ids))
    });
    let problems = timeline.problems();
    let names = if problems.is_empty() {
        HashMap::new()
    } else {
        people_names(app, instance_id).await?
    };
    Ok(Portfolio {
        holdings: out,
        groups: groups
            .into_iter()
            .map(|(owner_person_ids, figures)| OwnerGroup {
                owner_person_ids,
                figures,
            })
            .collect(),
        totals,
        problems: problems
            .into_iter()
            .map(|(p, m)| format!("{} is {m}", names.get(&p).unwrap_or(&p)))
            .collect(),
    })
}

/// One holding by id: `None` for one that's missing and one in an instance the
/// caller isn't a member of, alike.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<ValuedHolding>> {
    let user = who.require_user()?;
    let Some(h) = one(app.db().get_household_holdings(&[id]).await?)
        .filter(|h| user.is_member(&h.instance_id))
    else {
        return Ok(None);
    };
    household_instance(app, &h.instance_id).await?;
    let (all, at) = load_holdings_with(app, &h.instance_id, id).await?;
    let rates = load_rates(app, &h.instance_id, &all).await?;
    Ok(Some(valued(&all[at], &Timeline::of(&all), &rates)?))
}

/// Capital gains and dividends for the Australian financial year starting in
/// `financial_year`: everyone's, or one person's.
pub async fn tax_year(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    financial_year: i32,
    person_id: Option<&str>,
) -> Result<InvestmentYear> {
    who.require_member(instance_id)?;
    let (report, holdings, _) = year_report(app, instance_id, financial_year, person_id).await?;
    let symbol = |id: &str| {
        holdings
            .iter()
            .find(|h| h.id == id)
            .map_or(id, |h| h.fields.symbol.as_str())
            .to_string()
    };
    Ok(InvestmentYear {
        year: report.year,
        people: report.people,
        gains: report.gains,
        dividends: report.dividends,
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

/// [`tax_year`] as an `.xlsx`, by a short-lived download link. Rendered afresh
/// every time and stored under `exports/`, which expires after a day. That is
/// all it writes, so it takes an [`Actor`].
pub async fn workbook(
    app: &(impl HasDb + HasStorage + Sync),
    who: Actor<'_>,
    instance_id: &str,
    financial_year: i32,
    person_id: Option<&str>,
) -> Result<String> {
    who.require_member(instance_id)?;
    let (report, holdings, names) =
        year_report(app, instance_id, financial_year, person_id).await?;
    let bytes = portfolio_workbook::render(
        &report,
        &portfolio_workbook::Names {
            people: names
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect(),
            holdings: holdings.iter().map(|h| (h.id.as_str(), h)).collect(),
        },
    )
    .map_err(|e| anyhow!("Failed to build the workbook: {e}"))?;
    let filename = portfolio_workbook::filename(report.year);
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

/// Add a holding, with no history yet. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: &HoldingInput,
) -> Result<ValuedHolding> {
    who.require_member(instance_id)?;
    household_instance(app, instance_id).await?;
    let mut all = load_holdings(app, instance_id).await?;
    let fields = validated_fields(app, instance_id, input, None, &all).await?;
    all.push(db::HouseholdHolding {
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

/// Replace a holding's details. Its owners and currency are fixed once it has a
/// history. `NOT_FOUND` for one that's missing or not the caller's.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: &HoldingInput,
) -> Result<ValuedHolding> {
    let instance_id = instance_of(app, *who, id).await?;
    let (mut all, at) = load_holdings_with(app, &instance_id, id).await?;
    let fields = validated_fields(app, &instance_id, input, Some(&all[at]), &all).await?;
    if fields.symbol != all[at].fields.symbol || fields.currency != all[at].fields.currency {
        // The price was another security's, or in another currency.
        all[at].price = None;
    }
    all[at].fields = fields;
    Ok(save(app, &instance_id, all, &[at]).await?.remove(0))
}

/// Delete a holding and return its id. Only one with no history: entries are
/// removed one by one, on purpose.
pub async fn delete(app: &(impl HasDb + Sync), who: Writer<'_>, id: &str) -> Result<String> {
    let instance_id = instance_of(app, *who, id).await?;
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

/// Add entries to holdings' histories, all of them or none, and return the
/// holdings changed. Refused when a history wouldn't work out, or when the same
/// entry is already there unless `allow_duplicates`. Any member.
pub async fn add_events(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    inputs: &[NewEvent],
    allow_duplicates: bool,
) -> Result<Vec<ValuedHolding>> {
    let user_id = who.require_member(instance_id)?;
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
            pf::build_event(&raw_event(&input.event)?, &h.fields, &last_day).map_err(named)?;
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
            created_by_user_id: Some(user_id.to_string()),
            created_at: now,
        });
        if !changed.contains(&at) {
            changed.push(at);
        }
    }
    save(app, instance_id, all, &changed).await
}

/// Replace an entry. Everything after it is worked out again; refused when that
/// no longer adds up.
pub async fn update_event(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    holding_id: &str,
    event_id: &str,
    input: &EventInput,
) -> Result<ValuedHolding> {
    let instance_id = instance_of(app, *who, holding_id).await?;
    let (mut all, at) = load_holdings_with(app, &instance_id, holding_id).await?;
    let h = &mut all[at];
    let (date, detail, fx_rate_micros, note) =
        pf::build_event(&raw_event(input)?, &h.fields, &last_day()?).map_err(|e| anyhow!(e))?;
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

/// Remove an entry; refused when what follows needs it.
pub async fn remove_event(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    holding_id: &str,
    event_id: &str,
) -> Result<ValuedHolding> {
    let instance_id = instance_of(app, *who, holding_id).await?;
    let (mut all, at) = load_holdings_with(app, &instance_id, holding_id).await?;
    let before = all[at].events.len();
    all[at].events.retain(|e| e.id != event_id);
    if all[at].events.len() == before {
        return Err(ApiError::not_found("HouseholdHoldingEvent", event_id).into());
    }
    Ok(save(app, &instance_id, all, &[at]).await?.remove(0))
}

/// Record prices, and return the holdings changed. Each goes to every
/// holding of its symbol. One older than a holding's price is ignored; a symbol
/// nobody holds is refused. Any member.
pub async fn set_prices(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    prices: &[PriceInput],
) -> Result<Vec<ValuedHolding>> {
    who.require_member(instance_id)?;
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

/// Every AUD/USD rate of the household, oldest first. Read whole: a holding
/// can go back decades, and a decade is about 2,500 rows.
async fn load_rates(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    holdings: &[db::HouseholdHolding],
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
async fn load_holdings(
    app: &(impl HasDb + Sync),
    instance_id: &str,
) -> Result<Vec<db::HouseholdHolding>> {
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
async fn load_holdings_with(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    id: &str,
) -> Result<(Vec<db::HouseholdHolding>, usize)> {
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

/// A holding as it stands today. An error means its history doesn't work out.
fn valued(
    h: &db::HouseholdHolding,
    timeline: &Timeline,
    rates: &[(String, u64)],
) -> Result<ValuedHolding> {
    let today = finance::today_utc();
    let position = pf::position(h, timeline, rates, &today)
        .map_err(|e| anyhow!("{}: {e}", h.fields.symbol))?;
    let mut holding = h.clone();
    pf::sort_events(&mut holding.events);
    let held_twelve_months = position
        .replay
        .parcels
        .iter()
        .map(|parcel| {
            parcel
                .owners
                .iter()
                .map(|o| pf::held_twelve_months(&o.acquired, &today).map_err(|e| anyhow!(e)))
                .collect::<Result<_>>()
        })
        .collect::<Result<_>>()?;
    Ok(ValuedHolding {
        holding,
        position,
        held_twelve_months,
    })
}

async fn people_names(
    app: &(impl HasDb + Sync),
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

async fn year_report(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    financial_year: i32,
    person_id: Option<&str>,
) -> Result<(
    pf::TaxYear,
    Vec<db::HouseholdHolding>,
    HashMap<String, String>,
)> {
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

async fn validated_fields(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    input: &HoldingInput,
    current: Option<&db::HouseholdHolding>,
    holdings: &[db::HouseholdHolding],
) -> Result<db::HouseholdHoldingFields> {
    let people: Vec<String> = people_names(app, instance_id).await?.into_keys().collect();
    let accounts: Vec<String> = app
        .db()
        .list_household_accounts_by_instance(instance_id)
        .await?
        .into_iter()
        .map(|a| a.id)
        .collect();
    pf::validate_holding(
        &pf::HoldingInput {
            symbol: &input.symbol,
            name: &input.name,
            currency: input.currency.as_deref(),
            owner_person_ids: &input.owner_person_ids,
            account_id: input.account_id.as_deref(),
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
async fn save(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    mut all: Vec<db::HouseholdHolding>,
    changed: &[usize],
) -> Result<Vec<ValuedHolding>> {
    if changed.len() > MAX_WRITES {
        return Err(anyhow!(
            "at most {MAX_WRITES} holdings can be changed at once"
        ));
    }
    let rates = load_rates(app, instance_id, &all).await?;
    let timeline = Timeline::of(&all);
    let now = crate::clock::now_sec();
    let mut out = Vec::new();
    for &i in changed {
        let h = &mut all[i];
        h.version += 1;
        h.updated_at = now;
        out.push(valued(h, &timeline, &rates)?);
    }
    let rows: Vec<db::HouseholdHolding> = changed.iter().map(|&i| all[i].clone()).collect();
    if !rows.is_empty() && !app.db().save_household_holdings(&rows).await? {
        return Err(
            ApiError::conflict("A holding changed while you were editing it — try again").into(),
        );
    }
    Ok(out)
}

/// The instance a holding is in, if the caller may see it.
async fn instance_of(app: &(impl HasDb + Sync), who: Actor<'_>, id: &str) -> Result<String> {
    let user = who.require_user()?;
    let instance_id = one(app.db().get_household_holdings(&[id]).await?)
        .filter(|h| user.is_member(&h.instance_id))
        .ok_or_else(|| ApiError::not_found("HouseholdHolding", id))?
        .instance_id;
    household_instance(app, &instance_id).await?;
    Ok(instance_id)
}

/// The latest date an entry or a price may have. A day past UTC's, because
/// an Australian morning is still yesterday there.
fn last_day() -> Result<String> {
    finance::add_days(&finance::today_utc(), 1).map_err(|e| anyhow!(e))
}

/// The input as `household::portfolio` takes it.
fn raw_event(e: &EventInput) -> Result<pf::EventInput> {
    let whole = |n: Option<i32>, what: &str| {
        n.map(|n| u32::try_from(n).map_err(|_| anyhow!("{what} can't be negative")))
            .transpose()
    };
    Ok(pf::EventInput {
        kind: Some(e.kind),
        date: e.date.clone(),
        units: e.units.clone(),
        unit_price: e.unit_price.clone(),
        amount_cents: e.amount_cents,
        fees_cents: e.fees_cents,
        parcels: e.parcels.clone(),
        new_units: whole(e.new_units, "newUnits")?,
        old_units: whole(e.old_units, "oldUnits")?,
        person_ids: e.person_ids.clone(),
        franked_cents: e.franked_cents,
        franking_credit_cents: e.franking_credit_cents,
        tax_withheld_cents: e.tax_withheld_cents,
        fx_rate: e.fx_rate.clone(),
        note: e.note.clone(),
    })
}
