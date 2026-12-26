//! MCP tools for a household's investments: holdings, their history, prices
//! and the tax-year export.
//!
//! A write answers with a holding's summary (units, figures, problems) and
//! its entries' ids, not its whole history — `get_household_holding` is for
//! that, or `verbose: true`.

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db::{self, HoldingEventDetail as Detail};
use crate::household::portfolio as pf;
use crate::household::service::portfolio::{
    self, EventInput, HoldingInput, InvestmentYear, NewEvent, Portfolio, PriceInput, ValuedHolding,
};
use crate::mcp::args::{Arg, Choice, Every, Flat, Id, OrOne, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

const FIGURES_HELP: &str = "`figures` are AUD cents for the WHOLE holding: costBaseCents is the \
    tax cost base of what is held now; investedCents what was really paid for it (they differ \
    after a residency reset or a cost base adjustment); marketValueCents and everything built on \
    it is null until a price is recorded (set_household_prices); totalReturnBps is the total \
    return (unrealised + realised + dividends) as basis points of everything ever paid (1234 = \
    12.34%); annualisedReturnBps is money-weighted per year, null in the first year. `problems` \
    says what makes the figures doubtful: pass them on to the user.";

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    let holding = || wrap("holding", json!({ "type": "object" }));
    let holdings = || {
        wrap(
            "holdings",
            json!({ "type": "array", "items": { "type": "object" } }),
        )
    };
    vec![
        Tool::read(
            "list_household_portfolio",
            "List a household's investments",
            format!(
                "Shares and funds a HOUSEHOLD instance holds, with units, cost base, value and \
                 return for each, totals per set of owners (`groups`: one person, or several for \
                 joint holdings) and overall. {FIGURES_HELP} For one holding's history and \
                 parcels use get_household_holding."
            ),
            list,
        )
        .returns(|| wrap("portfolio", json!({ "type": "object" })))
        .idempotence_unstated(),
        Tool::read(
            "get_household_holding",
            "Get one holding",
            format!(
                "One holding with its whole history (`events`, whose ids the other tools take), \
                 the parcels still held with each owner's cost base and acquisition date, and \
                 every gain so far. {FIGURES_HELP}"
            ),
            get,
        )
        .returns(|| wrap("holding", json!({ "type": ["object", "null"] })))
        .idempotence_unstated(),
        Tool::write(
            "create_household_holding",
            "Add a holding",
            "Add a holding to a HOUSEHOLD instance: one security owned by one person, or jointly. \
             The same security owned by different people (or by one person alone and also \
             jointly) is a separate holding each. It starts empty: record what was bought with \
             add_household_holding_events. Ask the user who owns it if they haven't said; owners \
             can't change once there is a history. Any member. Sends no email.",
            create,
        )
        .returns(holding)
        .idempotence_unstated(),
        Tool::write(
            "update_household_holding",
            "Change a holding's details",
            "Replace a holding's details: every field is written, so pass the ones that stay the \
             same too (an omitted optional one is cleared). Use it for a ticker change. Owners \
             and currency are fixed once it has a history.",
            update,
        )
        .returns(holding)
        .idempotent(true),
        Tool::write(
            "delete_household_holding",
            "Delete an empty holding",
            "Delete a holding that has no history, added by mistake. One that was sold is kept: \
             its gains are part of a tax year.",
            delete,
        )
        .returns(|| wrap("id", json!({ "type": "string" })))
        .destructive(true)
        .idempotence_unstated(),
        Tool::write(
            "add_household_holding_events",
            "Record trades and other events",
            "Record what happened to a household's holdings: buys, sales, splits, changes of tax \
             residency, returns of capital, dividends. Up to 50 entries on any of its holdings, \
             ALL OR NOTHING; order doesn't matter, as each applies on its date. A split or a \
             residency change happens to EVERY holding it concerns: give one entry per holding \
             (for a residency change, every holding the person held that day, each with its own \
             market value, and the same date). Refused when the history wouldn't add up (selling \
             more than was held that day) or when an identical entry exists, so a repeated call \
             can't double anything. Use figures from a contract note or statement, or the user's \
             own; never estimate one. Any member. Sends no email.",
            add_events,
        )
        .returns(holdings)
        .idempotence_unstated(),
        Tool::write(
            "update_household_holding_event",
            "Correct an entry",
            "Replace one entry in a holding's history (id from get_household_holding). Pass the \
             whole entry as it should be, not just what changed. Every later figure is worked out \
             again.",
            update_event,
        )
        .returns(holding)
        .idempotent(true),
        Tool::write(
            "remove_household_holding_event",
            "Remove an entry",
            "Remove an entry recorded by mistake; it can't be brought back. To fix one, use \
             update_household_holding_event. Never use it to record a sale.",
            remove_event,
        )
        .returns(holding)
        .destructive(true)
        .idempotence_unstated(),
        Tool::write(
            "set_household_prices",
            "Record current prices",
            "Record current prices for a household's holdings, by symbol (each applies to \
             everybody's holding of it). Toolbox fetches no prices itself. Give a price you \
             looked up or were told, in the holding's own currency, with the day it is for. One \
             older than the price already recorded is ignored.",
            set_prices,
        )
        .returns(holdings)
        .idempotent(true),
        Tool::read(
            "get_household_investment_tax_year",
            "Capital gains and dividends for a tax year",
            "One Australian financial year of a household's investments, per person (a joint \
             holding's figures are shared equally): gains before and after losses and the 50% \
             discount, net capital gain, losses carried forward, dividends and franking credits, \
             and every gain and dividend behind them, in AUD cents. Only what is recorded in \
             Toolbox: it knows no other gains or earlier losses. The net figures are null from \
             2027-28, when indexation replaces the discount. It is a guide for an accountant, not \
             tax advice: say so, and pass on `problems`.",
            tax_year,
        )
        .returns(|| wrap("taxYear", json!({ "type": "object" })))
        .idempotence_unstated(),
        Tool::read(
            "get_household_investment_workbook_url",
            "Get the investment workbook for an accountant",
            "A short-lived link to an .xlsx of one financial year of a household's investments \
             for an accountant: a summary per person, every capital gain and dividend, the \
             parcels held at 30 June with their cost bases, the year's transactions, and notes. \
             Give the link to the user. Sends no email.",
            workbook_url,
        )
        .returns(|| wrap("url", json!({ "type": "string" })))
        .idempotence_unstated(),
    ]
}

// ── Arguments ───────────────────────────────────────────────────────────────

choices! {
    pf::EventKind {
        Buy => "BUY",
        Sell => "SELL",
        Split => "SPLIT",
        BecameResident => "BECAME_RESIDENT",
        CeasedResident => "CEASED_RESIDENT",
        ReturnOfCapital => "RETURN_OF_CAPITAL",
        CostBaseAdjustment => "COST_BASE_ADJUSTMENT",
        Dividend => "DIVIDEND",
    }
    pf::Treatment {
        Discount => "DISCOUNT",
        NoDiscount => "NO_DISCOUNT",
        Loss => "LOSS",
        ForeignResident => "FOREIGN_RESIDENT",
    }
}

const VERBOSE: &str = "Return each holding's whole history, parcels and gains, not just its \
    summary.";
const PERSON: &str = "Only holdings this person owns or part-owns.";
const FINANCIAL_YEAR: &str = "The calendar year it STARTS in: 2025 is 1 July 2025 - 30 June \
    2026.";

tool_args! {
    struct ListPortfolio {
        instance_id: String,
        person_id: Option<String> = PERSON,
    }

    struct ByHolding {
        holding_id: String,
    }

    /// Written whole, so one that isn't understood is refused: leaving it out
    /// would clear it.
    struct HoldingFields, reading: Typed {
        symbol: String = "e.g. `VAS.AX`, `AAPL`. Stored uppercase; use the same one for \
            everybody's holding of it.",
        name: String,
        currency: Option<String> = "ISO code it trades in. Default AUD.",
        owner_person_ids: OrOne<Id> = "From list_household_people: one person, or two or more who \
            own it JOINTLY in equal shares." => { "minItems": 1 },
        account_id: Option<Id> = "The household brokerage account it is held in. Optional.",
        notes: Option<String>,
    }

    struct CreateHolding, missing: ["instanceId", "symbol", "name", "ownerPersonIds"] {
        instance_id: String,
        holding: Flat<HoldingFields>,
    }

    struct UpdateHolding, missing: ["holdingId", "symbol", "name", "ownerPersonIds"] {
        holding_id: String,
        holding: Flat<HoldingFields>,
    }

    /// Which fields apply depends on `kind`; the service refuses one that
    /// doesn't.
    struct EventFields, reading: Typed {
        kind: pf::EventKind = "BUY also covers shares from a dividend reinvestment (record the \
            DIVIDEND too) and vested employee shares (at market value on the vesting day). \
            BECAME_RESIDENT: the owner became an Australian tax resident, so cost base and \
            acquisition date reset to market value that day. CEASED_RESIDENT: a deemed sale at \
            market value that day, unless the owner chose to disregard that gain (then don't \
            record it, and tell the user to ask their accountant). COST_BASE_ADJUSTMENT: the AMIT \
            amount on a fund's annual tax statement.",
        date: String = "YYYY-MM-DD. For a trade the CONTRACT date, not settlement.",
        units: Option<String> = "BUY/SELL: how many, as a decimal string. SPLIT: optional, the \
            whole holding afterwards if rounding changed it.",
        unit_price: Option<String> = "BUY/SELL: this or amountCents. Residency changes \
            (required): market value of one unit that day.",
        amount_cents: Option<i64> = "In the holding's currency. BUY/SELL: total before fees. \
            RETURN_OF_CAPITAL: cash paid. COST_BASE_ADJUSTMENT: signed, negative lowers it. \
            DIVIDEND: before tax withheld, franking credits not included.",
        fees_cents: Option<i64> = "BUY/SELL: brokerage, GST included.",
        parcels: Option<OrOne<ParcelSold>> = "SELL: which purchases were sold, adding up to \
            `units`. Left out, the oldest are sold first.",
        new_units: Option<i32> = "SPLIT: 4 for a 4-for-1.",
        old_units: Option<i32> = "SPLIT: 1 for a 4-for-1.",
        person_ids: Option<OrOne<Id>> = "Residency changes on a joint holding: whose it was. Left \
            out, every owner's.",
        franked_cents: Option<i64> = "DIVIDEND: the franked part of amountCents.",
        franking_credit_cents: Option<i64> = "DIVIDEND.",
        tax_withheld_cents: Option<i64> = "DIVIDEND: e.g. US withholding tax, part of \
            amountCents.",
        fx_rate: Option<String> = "Units of the holding's currency per 1 AUD that day. Left out, \
            the loaded RBA rate is used (USD only); needed for other currencies and for days \
            before the first rate loaded.",
        note: Option<String> = "At most 300 characters.",
    }

    struct ParcelSold, reading: Exact {
        buy_event_id: Id,
        units: String,
    }

    struct NewEntryFields, missing: ["holdingId", "kind", "date"] {
        holding_id: String,
        event: Flat<EventFields>,
    }

    struct AddEvents, missing: ["events", "instanceId"] {
        instance_id: String,
        events: Every<NewEntry> => { "minItems": 1, "maxItems": 50 },
        allow_duplicates: bool = "Only when there really were two identical trades that day.",
        verbose: bool = VERBOSE,
    }

    struct UpdateEvent, missing: ["holdingId", "eventId", "kind", "date"] {
        #[allow(dead_code)] // offered, not needed
        instance_id: NotNeeded,
        holding_id: String,
        event_id: String,
        event: Flat<EventFields>,
        verbose: bool = VERBOSE,
    }

    struct RemoveEvent, missing: ["holdingId", "eventId"] {
        holding_id: String,
        event_id: String,
        verbose: bool = VERBOSE,
    }

    struct Price, reading: Exact {
        symbol: String,
        date: String = "YYYY-MM-DD",
        unit_price: String,
    }

    struct SetPrices, missing: ["prices", "instanceId"] {
        instance_id: String,
        prices: Every<Price> => { "minItems": 1 },
        verbose: bool = VERBOSE,
    }

    struct TaxYear, missing: ["financialYear", "instanceId"] {
        instance_id: String,
        financial_year: i32 = FINANCIAL_YEAR,
        person_id: Option<String> = PERSON,
    }
}

/// An entry for [`add_events`].
#[derive(Clone, Debug)]
struct NewEntry(NewEntryFields);

impl Arg for NewEntry {
    fn schema() -> Value {
        NewEntryFields::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        if !value["holdingId"].is_string() {
            return Err("Every entry needs a holdingId".into());
        }
        Ok(NewEntryFields::parse(path, value)?.map(Self))
    }
}

/// A string the schema offers and the tool has no use for, whatever it is.
#[derive(Clone, Copy, Debug)]
struct NotNeeded;

impl Arg for NotNeeded {
    fn schema() -> Value {
        String::schema()
    }
    fn parse(_: &str, _: &Value) -> Result<Option<Self>, String> {
        Ok(Some(Self))
    }
    fn absent() -> Option<Self> {
        Some(Self)
    }
}

fn ids(ids: Vec<Id>) -> Vec<String> {
    ids.into_iter().map(|id| id.0).collect()
}

impl From<HoldingFields> for HoldingInput {
    fn from(h: HoldingFields) -> Self {
        Self {
            symbol: h.symbol,
            name: h.name,
            currency: h.currency,
            owner_person_ids: ids(h.owner_person_ids.0),
            account_id: h.account_id.map(|id| id.0),
            notes: h.notes,
        }
    }
}

impl From<EventFields> for EventInput {
    fn from(e: EventFields) -> Self {
        let parcel = |p: ParcelSold| (p.buy_event_id.0, p.units);
        Self {
            kind: e.kind,
            date: e.date,
            units: e.units,
            unit_price: e.unit_price,
            amount_cents: e.amount_cents,
            fees_cents: e.fees_cents,
            parcels: e
                .parcels
                .map(|sold| sold.0.into_iter().map(parcel).collect())
                .unwrap_or_default(),
            new_units: e.new_units,
            old_units: e.old_units,
            person_ids: e.person_ids.map(|p| ids(p.0)).unwrap_or_default(),
            franked_cents: e.franked_cents,
            franking_credit_cents: e.franking_credit_cents,
            tax_withheld_cents: e.tax_withheld_cents,
            fx_rate: e.fx_rate,
            note: e.note,
        }
    }
}

// ── Tools ───────────────────────────────────────────────────────────────────

async fn list(app: &impl ToolApp, who: Actor<'_>, args: ListPortfolio) -> Result<Value> {
    let person = args.person_id.as_deref();
    let all = portfolio::overview(app, who, &args.instance_id, person).await?;
    Ok(json!({ "portfolio": overview(&all) }))
}

async fn get(app: &impl ToolApp, who: Actor<'_>, args: ByHolding) -> Result<Value> {
    let found = portfolio::get(app, who, &args.holding_id).await?;
    Ok(json!({ "holding": found.as_ref().map(FullHolding::from) }))
}

async fn create(app: &impl ToolApp, who: Writer<'_>, args: CreateHolding) -> Result<Value> {
    let input = args.holding.0.into();
    let h = portfolio::create(app, who, &args.instance_id, &input).await?;
    Ok(json!({ "holding": Summary::from(&h) }))
}

async fn update(app: &impl ToolApp, who: Writer<'_>, args: UpdateHolding) -> Result<Value> {
    let input = args.holding.0.into();
    let h = portfolio::update(app, who, &args.holding_id, &input).await?;
    Ok(json!({ "holding": Summary::from(&h) }))
}

async fn delete(app: &impl ToolApp, who: Writer<'_>, args: ByHolding) -> Result<Value> {
    Ok(json!({ "id": portfolio::delete(app, who, &args.holding_id).await? }))
}

async fn add_events(app: &impl ToolApp, who: Writer<'_>, args: AddEvents) -> Result<Value> {
    let entry = |NewEntry(e): NewEntry| NewEvent {
        holding_id: e.holding_id,
        event: e.event.0.into(),
    };
    let entries: Vec<NewEvent> = args.events.0.into_iter().map(entry).collect();
    let duplicates = args.allow_duplicates;
    let changed = portfolio::add_events(app, who, &args.instance_id, &entries, duplicates).await?;
    Ok(json!({ "holdings": written_all(&changed, args.verbose) }))
}

async fn update_event(app: &impl ToolApp, who: Writer<'_>, args: UpdateEvent) -> Result<Value> {
    let input = args.event.0.into();
    let h = portfolio::update_event(app, who, &args.holding_id, &args.event_id, &input).await?;
    Ok(json!({ "holding": written(&h, args.verbose) }))
}

async fn remove_event(app: &impl ToolApp, who: Writer<'_>, args: RemoveEvent) -> Result<Value> {
    let h = portfolio::remove_event(app, who, &args.holding_id, &args.event_id).await?;
    Ok(json!({ "holding": written(&h, args.verbose) }))
}

async fn set_prices(app: &impl ToolApp, who: Writer<'_>, args: SetPrices) -> Result<Value> {
    let price = |p: Price| PriceInput {
        symbol: p.symbol,
        date: p.date,
        unit_price: p.unit_price,
    };
    let prices: Vec<PriceInput> = args.prices.0.into_iter().map(price).collect();
    let changed = portfolio::set_prices(app, who, &args.instance_id, &prices).await?;
    Ok(json!({ "holdings": written_all(&changed, args.verbose) }))
}

async fn tax_year(app: &impl ToolApp, who: Actor<'_>, args: TaxYear) -> Result<Value> {
    let (year, person) = (args.financial_year, args.person_id.as_deref());
    let report = portfolio::tax_year(app, who, &args.instance_id, year, person).await?;
    Ok(json!({ "taxYear": investment_year(&report) }))
}

async fn workbook_url(app: &impl ToolApp, who: Actor<'_>, args: TaxYear) -> Result<Value> {
    let (year, person) = (args.financial_year, args.person_id.as_deref());
    let url = portfolio::workbook(app, who, &args.instance_id, year, person).await?;
    Ok(json!({ "url": url }))
}

// ── Results ─────────────────────────────────────────────────────────────────

/// What a write answers with: the summary and the entries' ids, unless the
/// caller asked for it all.
fn written(h: &ValuedHolding, verbose: bool) -> Value {
    if verbose {
        return json!(FullHolding::from(h));
    }
    let entry = |e: &db::HoldingEvent| json!({ "id": e.id, "kind": pf::EventKind::of(&e.detail).name(), "date": e.date });
    let mut summary = json!(Summary::from(h));
    summary["events"] = h.holding.events.iter().map(entry).collect();
    summary
}

fn written_all(holdings: &[ValuedHolding], verbose: bool) -> Vec<Value> {
    holdings.iter().map(|h| written(h, verbose)).collect()
}

fn overview(p: &Portfolio) -> Value {
    let group = |g: &portfolio::OwnerGroup| json!({ "ownerPersonIds": g.owner_person_ids, "figures": Figures::from(&g.figures) });
    json!({
        "holdings": p.holdings.iter().map(Summary::from).collect::<Vec<_>>(),
        "groups": p.groups.iter().map(group).collect::<Vec<_>>(),
        "totals": Figures::from(&p.totals),
        "problems": p.problems,
    })
}

fn investment_year(y: &InvestmentYear) -> Value {
    json!({
        "financialYear": y.year,
        "people": y.people.iter().map(person_year).collect::<Vec<_>>(),
        "gains": y.gains.iter().map(gain).collect::<Vec<_>>(),
        "dividends": y.dividends.iter().map(dividend).collect::<Vec<_>>(),
        "problems": y.problems,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Figures {
    cost_base_cents: i64,
    invested_cents: i64,
    bought_cents: i64,
    market_value_cents: Option<i64>,
    unrealised_cents: Option<i64>,
    unrealised_taxable_cents: Option<i64>,
    realised_cents: i64,
    income_cents: i64,
    total_return_cents: Option<i64>,
    total_return_bps: Option<i64>,
}

impl From<&pf::Figures> for Figures {
    fn from(f: &pf::Figures) -> Self {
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary<'a> {
    id: &'a str,
    symbol: &'a str,
    name: &'a str,
    currency: &'a str,
    owner_person_ids: &'a [String],
    account_id: Option<&'a str>,
    units: String,
    unit_price: Option<String>,
    price_date: Option<&'a str>,
    figures: Figures,
    annualised_return_bps: Option<i64>,
    problems: &'a [String],
}

impl<'a> From<&'a ValuedHolding> for Summary<'a> {
    fn from(h: &'a ValuedHolding) -> Self {
        let (fields, position) = (&h.holding.fields, &h.position);
        Self {
            id: &h.holding.id,
            symbol: &fields.symbol,
            name: &fields.name,
            currency: &fields.currency,
            owner_person_ids: &fields.owner_person_ids,
            account_id: fields.account_id.as_deref(),
            units: pf::format_units(position.replay.units()),
            unit_price: position.price_micros.map(pf::format_price),
            price_date: h.holding.price.as_ref().map(|p| p.date.as_str()),
            figures: (&position.figures).into(),
            annualised_return_bps: position.annualised_bps,
            problems: &position.replay.problems,
        }
    }
}

#[derive(Serialize)]
struct FullHolding<'a> {
    #[serde(flatten)]
    summary: Summary<'a>,
    notes: Option<&'a str>,
    parcels: Vec<Value>,
    gains: Vec<Value>,
    events: Vec<Entry<'a>>,
}

impl<'a> From<&'a ValuedHolding> for FullHolding<'a> {
    fn from(h: &'a ValuedHolding) -> Self {
        let replay = &h.position.replay;
        let held = h.held_twelve_months.iter();
        Self {
            summary: h.into(),
            notes: h.holding.fields.notes.as_deref(),
            parcels: replay.parcels.iter().zip(held).map(parcel).collect(),
            gains: replay.gains.iter().map(gain).collect(),
            events: h.holding.events.iter().map(Entry::from).collect(),
        }
    }
}

/// `held` says of each owner whether they have had it twelve months.
fn parcel((p, held): (&pf::Parcel, &Vec<bool>)) -> Value {
    let owner = |(o, held): (&pf::OwnerBasis, &bool)| {
        json!({
            "personId": o.person_id,
            "acquired": o.acquired,
            "costBaseCents": o.cost_cents,
            "heldTwelveMonths": held,
        })
    };
    json!({
        "buyEventId": p.buy_event_id,
        "bought": p.bought,
        "units": pf::format_units(p.units),
        "costBaseCents": p.cost_cents(),
        "investedCents": p.invested_cents,
        "owners": p.owners.iter().zip(held).map(owner).collect::<Vec<_>>(),
    })
}

fn gain(g: &pf::GainRow) -> Value {
    json!({
        "holdingId": g.holding_id,
        "eventId": g.event_id,
        "kind": g.kind.name(),
        "personId": g.person_id,
        "date": g.date,
        "acquired": g.acquired,
        "units": pf::format_units(g.units),
        "ownerCount": g.owner_count,
        "proceedsCents": g.proceeds_cents,
        "costBaseCents": g.cost_cents,
        "gainCents": g.gain_cents,
        "treatment": g.treatment.name(),
    })
}

fn dividend(d: &pf::DividendRow) -> Value {
    json!({
        "holdingId": d.holding_id,
        "eventId": d.event_id,
        "personId": d.person_id,
        "date": d.date,
        "amountCents": d.amount_cents,
        "frankedCents": d.franked_cents,
        "frankingCreditCents": d.franking_credit_cents,
        "taxWithheldCents": d.tax_withheld_cents,
        "counted": d.resident,
    })
}

fn person_year(p: &pf::PersonYear) -> Value {
    json!({
        "personId": p.person_id,
        "discountGainsCents": p.discount_gains_cents,
        "otherGainsCents": p.other_gains_cents,
        "totalGainsCents": p.total_gains_cents(),
        "lossesCents": p.losses_cents,
        "foreignResidentGainsCents": p.foreign_resident_gains_cents,
        "lossesBroughtForwardCents": p.losses_brought_forward_cents,
        "lossesAppliedCents": p.losses_applied_cents,
        "discountCents": p.discount_cents,
        "netCapitalGainCents": p.net_capital_gain_cents,
        "lossesCarriedForwardCents": p.losses_carried_forward_cents,
        "dividendsCents": p.dividends_cents,
        "frankedCents": p.franked_cents,
        "unfrankedCents": p.unfranked_cents,
        "frankingCreditsCents": p.franking_credits_cents,
        "taxWithheldCents": p.tax_withheld_cents,
    })
}

/// An entry as it was recorded. What doesn't apply to its kind is `null`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    id: &'a str,
    kind: String,
    date: &'a str,
    units: Option<String>,
    unit_price: Option<String>,
    amount_cents: Option<i64>,
    fees_cents: Option<i64>,
    parcels: Vec<Value>,
    new_units: Option<u32>,
    old_units: Option<u32>,
    person_ids: &'a [String],
    franked_cents: Option<i64>,
    franking_credit_cents: Option<i64>,
    tax_withheld_cents: Option<i64>,
    fx_rate: Option<String>,
    note: Option<&'a str>,
}

impl<'a> From<&'a db::HoldingEvent> for Entry<'a> {
    fn from(e: &'a db::HoldingEvent) -> Self {
        let mut v = Self {
            id: &e.id,
            kind: pf::EventKind::of(&e.detail).name(),
            date: &e.date,
            units: None,
            unit_price: None,
            amount_cents: None,
            fees_cents: None,
            parcels: vec![],
            new_units: None,
            old_units: None,
            person_ids: &[],
            franked_cents: None,
            franking_credit_cents: None,
            tax_withheld_cents: None,
            fx_rate: e.fx_rate_micros.map(|r| pf::format_price(r as i64)),
            note: e.note.as_deref(),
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
                    .map(|p| {
                        json!({
                            "buyEventId": p.buy_event_id,
                            "units": pf::format_units(p.units),
                        })
                    })
                    .collect();
            }
            Detail::Split {
                new_units,
                old_units,
                total_after,
            } => {
                v.new_units = Some(*new_units);
                v.old_units = Some(*old_units);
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
                v.person_ids = person_ids;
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
