//! A household's investments: what each holding's recorded history means for
//! its units, its Australian cost base and its return.
//!
//! A [`db::HouseholdHolding`] stores only what happened — buys, sales, splits,
//! residency changes, returns of capital, dividends. Everything else is
//! derived here on every read by replaying those events in date order
//! ([`replay`]), so correcting an old entry corrects every later figure.
//! Pure: no I/O, integer money only.
//!
//! - **Parcels.** Each buy makes one parcel. A sale takes the parcels it
//!   names, or the oldest first (FIFO).
//! - **The cost base is kept per owner.** Joint owners hold equal shares, and
//!   a residency change is one person's: it can reset one owner's cost base
//!   and acquisition date and leave the other's alone.
//! - **Two costs.** A parcel's *cost base* is the tax figure; its *invested*
//!   cost is the money actually paid. A residency reset or an AMIT adjustment
//!   changes only the first, so returns stay about real money.
//! - **AUD throughout.** A buy converts at its own day's rate and a sale at
//!   its own, as the CGT rules require; the currency movement is part of the
//!   gain.
//! - **Residency is read from the events themselves**: a person's changes,
//!   across every holding, are their timeline ([`Timeline`]). A gain made
//!   while a foreign resident is listed but not taxable — right for ordinary
//!   listed shares, which are not taxable Australian property.
//!
//! **From 1 July 2027 the 50% discount is replaced by indexation** for gains
//! accruing after that day. [`person_year`] works out a net capital gain only
//! for years up to 2026–27; later ones list the gross gains and say so.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, Days, NaiveDate};

use super::fx;
use super::summary::Rates;
use crate::db::{
    HoldingEvent, HoldingEventDetail as Detail, HouseholdHolding, HouseholdHoldingFields,
    ParcelPick,
};

/// Units are stored in hundred-millionths.
pub const UNIT_SCALE: i64 = 100_000_000;
const UNIT_DECIMALS: usize = 8;
/// Unit prices are stored in millionths.
const PRICE_DECIMALS: usize = 6;
/// Most units one entry can name.
const MAX_UNITS: i64 = 1_000_000_000 * UNIT_SCALE;
/// Largest unit price (millionths): 10,000,000.
const MAX_PRICE_MICROS: i64 = 10_000_000 * 1_000_000;
/// Largest amount on one entry, in cents: a billion.
const MAX_AMOUNT_CENTS: i64 = 100_000_000_000;
/// Most entries one holding keeps: its history is one attribute of a row
/// that can't pass 400 KB.
pub const MAX_EVENTS: usize = 600;
pub const MAX_SYMBOL_LEN: usize = 20;
pub const MAX_EVENT_NOTE_LEN: usize = 300;
/// Capital gains tax starts here; anything bought earlier is exempt.
const CGT_START: &str = "1985-09-20";
/// A loaded rate older than this is called out rather than used silently.
const STALE_RATE_DAYS: i64 = 7;

/// A rate this much older than today values a holding, with a warning. Longer
/// than for a trade: it is an estimate, and rates are loaded by hand.
const STALE_VALUATION_DAYS: i64 = 31;
/// The last financial year (by starting year) the 50% discount covers.
pub const LAST_DISCOUNT_YEAR: i32 = 2026;

pub const REFORM_NOTE: &str = "From 1 July 2027 indexation replaces the 50% CGT discount for \
    gains accruing after that day. Toolbox doesn't calculate that yet, so this year shows gross \
    gains only: get the market value of each holding at 1 July 2027 and ask the accountant.";

// ── Parsing ─────────────────────────────────────────────────────────────────

/// A plain non-negative decimal (`"12.5"`, commas ignored) as an integer
/// scaled by `10^decimals`. Never a float.
fn parse_decimal(raw: &str, decimals: usize, what: &str, max: i64) -> Result<i64, String> {
    let s: String = raw.trim().chars().filter(|c| *c != ',').collect();
    let bad = || format!("{what} {:?} is not a number", raw.trim());
    let (whole, frac) = s.split_once('.').unwrap_or((s.as_str(), ""));
    if (whole.is_empty() && frac.is_empty())
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let frac = frac.trim_end_matches('0');
    if frac.len() > decimals {
        return Err(format!("{what} can have at most {decimals} decimal places"));
    }
    let value: i128 = format!("{whole}{frac:0<decimals$}")
        .parse()
        .map_err(|_| bad())?;
    if value > i128::from(max) {
        return Err(format!("{what} {:?} is too large", raw.trim()));
    }
    Ok(value as i64)
}

/// `"12.5"` → units. Must be more than zero.
pub fn parse_units(raw: &str) -> Result<i64, String> {
    match parse_decimal(raw, UNIT_DECIMALS, "units", MAX_UNITS)? {
        0 => Err("units must be more than zero".into()),
        n => Ok(n),
    }
}

/// `"101.25"` → millionths. Zero is allowed: a worthless holding.
pub fn parse_price(raw: &str) -> Result<i64, String> {
    parse_decimal(
        raw.trim().trim_start_matches('$'),
        PRICE_DECIMALS,
        "unit price",
        MAX_PRICE_MICROS,
    )
}

fn format_scaled(value: i64, decimals: u32, min_decimals: usize) -> String {
    let scale = 10u64.pow(decimals);
    let abs = value.unsigned_abs();
    let frac = format!("{:0width$}", abs % scale, width = decimals as usize);
    let keep = frac.trim_end_matches('0').len().max(min_decimals);
    let sign = if value < 0 { "-" } else { "" };
    let dot = if keep > 0 { "." } else { "" };
    format!("{sign}{}{dot}{}", abs / scale, &frac[..keep])
}

/// The shortest exact decimal: `1250000000` → `"12.5"`.
pub fn format_units(units: i64) -> String {
    format_scaled(units, UNIT_DECIMALS as u32, 0)
}

/// At least two decimals: `"101.25"`, `"0.0375"`.
pub fn format_price(micros: i64) -> String {
    format_scaled(micros, PRICE_DECIMALS as u32, 2)
}

/// `n / d`, half away from zero; `d > 0`.
fn div_round(n: i128, d: i128) -> i64 {
    let half = if n < 0 { -d / 2 } else { d / 2 };
    ((n + half) / d) as i64
}

/// Cents of `units` at `price_micros` each.
pub fn value_cents(units: i64, price_micros: i64) -> i64 {
    div_round(
        i128::from(units) * i128::from(price_micros),
        i128::from(UNIT_SCALE) * 10_000,
    )
}

/// `total` shared over `weights` as differences of a cumulative figure, so
/// the shares add up to it exactly.
fn shares(total: i64, weights: &[i64]) -> Vec<i64> {
    let sum: i128 = weights.iter().map(|w| i128::from(*w)).sum();
    if sum == 0 {
        return vec![0; weights.len()];
    }
    let (mut cumulative, mut given) = (0i128, 0i64);
    weights
        .iter()
        .map(|w| {
            cumulative += i128::from(*w);
            let upto = div_round(i128::from(total) * cumulative, sum);
            let share = upto - given;
            given = upto;
            share
        })
        .collect()
}

fn parse_date(date: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| format!("{date:?} is not a date"))
}

/// Whether something acquired on one day and disposed of on another was held
/// for the 12 months the CGT discount needs, counting neither day: acquired
/// 2 February, it qualifies from 3 February the next year.
pub fn held_twelve_months(acquired: &str, disposed: &str) -> Result<bool, String> {
    let next = parse_date(acquired)? + Days::new(1);
    // The same day a year on; 29 February becomes 1 March.
    let from = NaiveDate::from_ymd_opt(next.year() + 1, next.month(), next.day())
        .or_else(|| NaiveDate::from_ymd_opt(next.year() + 1, 3, 1))
        .ok_or("date out of range")?;
    Ok(parse_date(disposed)? >= from)
}

/// The Australian financial year a date is in, by its starting year.
pub fn financial_year_of(date: &str) -> Result<i32, String> {
    let d = parse_date(date)?;
    Ok(if d.month() >= 7 {
        d.year()
    } else {
        d.year() - 1
    })
}

// ── Building what is stored ─────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct HoldingInput<'a> {
    pub symbol: &'a str,
    pub name: &'a str,
    /// Absent or blank means `AUD`.
    pub currency: Option<&'a str>,
    pub owner_person_ids: &'a [String],
    pub account_id: Option<&'a str>,
    pub notes: Option<&'a str>,
}

/// A ticker as stored: uppercase letters, digits, `.`, `-`, `:`, `^`.
pub fn normalize_symbol(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_uppercase();
    if s.is_empty()
        || s.len() > MAX_SYMBOL_LEN
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:^".contains(&b))
    {
        return Err(format!(
            "{:?} is not a valid symbol (e.g. \"VAS.AX\", \"AAPL\")",
            raw.trim()
        ));
    }
    Ok(s)
}

/// Check a holding against the household. `current` is the one being changed:
/// once it has a history its owners and currency are fixed, because every
/// figure in that history is in that currency and a change of owner is a
/// sale, not an edit.
pub fn validate_holding(
    input: &HoldingInput<'_>,
    current: Option<&HouseholdHolding>,
    holdings: &[HouseholdHolding],
    person_ids: &[String],
    account_ids: &[String],
) -> Result<HouseholdHoldingFields, String> {
    let symbol = normalize_symbol(input.symbol)?;
    let name = super::require_name(input.name)?;
    let currency = match input.currency.map(str::trim).filter(|c| !c.is_empty()) {
        None => "AUD".to_string(),
        Some(c) => {
            let c = c.to_ascii_uppercase();
            crate::db::validate_currency_code(&c)?;
            c
        }
    };
    let mut owners: Vec<String> = Vec::new();
    for id in input.owner_person_ids {
        if !person_ids.contains(id) {
            return Err(format!("owner {id:?} is not a person of this household"));
        }
        if !owners.contains(id) {
            owners.push(id.clone());
        }
    }
    if owners.is_empty() {
        return Err("a holding needs at least one owner (two or more for a joint one)".into());
    }
    owners.sort();
    let account_id = super::optional_text(input.account_id, "accountId", 100)?;
    if let Some(a) = &account_id
        && !account_ids.contains(a)
    {
        return Err(format!(
            "accountId {a:?} is not an account of this household"
        ));
    }
    if let Some(c) = current.filter(|c| !c.events.is_empty()) {
        if c.fields.currency != currency {
            return Err("the currency can't change once the holding has a history".into());
        }
        if c.fields.owner_person_ids != owners {
            return Err(
                "the owners can't change once the holding has a history: passing shares to \
                 someone else is a sale here and a buy in a holding of theirs"
                    .into(),
            );
        }
    }
    if let Some(other) = holdings.iter().find(|h| {
        Some(h.id.as_str()) != current.map(|c| c.id.as_str())
            && h.fields.symbol == symbol
            && h.fields.currency == currency
            && h.fields.owner_person_ids == owners
            && h.fields.account_id == account_id
    }) {
        return Err(format!(
            "there is already a holding of {symbol} for the same owners ({})",
            other.id
        ));
    }
    Ok(HouseholdHoldingFields {
        symbol,
        name,
        currency,
        owner_person_ids: owners,
        account_id,
        notes: super::optional_text(input.notes, "notes", super::MAX_NOTES_LEN)?,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Buy,
    Sell,
    Split,
    BecameResident,
    CeasedResident,
    ReturnOfCapital,
    CostBaseAdjustment,
    Dividend,
}

impl EventKind {
    pub fn of(d: &Detail) -> Self {
        match d {
            Detail::Buy { .. } => Self::Buy,
            Detail::Sell { .. } => Self::Sell,
            Detail::Split { .. } => Self::Split,
            Detail::BecameResident { .. } => Self::BecameResident,
            Detail::CeasedResident { .. } => Self::CeasedResident,
            Detail::ReturnOfCapital { .. } => Self::ReturnOfCapital,
            Detail::CostBaseAdjustment { .. } => Self::CostBaseAdjustment,
            Detail::Dividend { .. } => Self::Dividend,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Buy => "Buy",
            Self::Sell => "Sale",
            Self::Split => "Split",
            Self::BecameResident => "Became an Australian tax resident",
            Self::CeasedResident => "Stopped being an Australian tax resident",
            Self::ReturnOfCapital => "Return of capital",
            Self::CostBaseAdjustment => "Cost base adjustment",
            Self::Dividend => "Dividend",
        }
    }
}

/// One entry as given, before it is checked.
#[derive(Clone, Debug, Default)]
pub struct EventInput {
    pub kind: Option<EventKind>,
    pub date: String,
    pub units: Option<String>,
    pub unit_price: Option<String>,
    pub amount_cents: Option<i64>,
    pub fees_cents: Option<i64>,
    /// `(buy event id, units)`.
    pub parcels: Vec<(String, String)>,
    pub new_units: Option<u32>,
    pub old_units: Option<u32>,
    pub person_ids: Vec<String>,
    pub franked_cents: Option<i64>,
    pub franking_credit_cents: Option<i64>,
    pub tax_withheld_cents: Option<i64>,
    pub fx_rate: Option<String>,
    pub note: Option<String>,
}

fn money(v: i64, what: &str) -> Result<i64, String> {
    if (0..=MAX_AMOUNT_CENTS).contains(&v) {
        Ok(v)
    } else {
        Err(format!(
            "{what} must be between 0 and {MAX_AMOUNT_CENTS} cents"
        ))
    }
}

/// Check one entry's shape: what its kind needs is there, what it has no use
/// for is refused rather than dropped. Whether it makes sense in the
/// holding's history is [`replay`]'s job. `last_day` is the latest date
/// accepted.
pub fn build_event(
    i: &EventInput,
    holding: &HouseholdHoldingFields,
    last_day: &str,
) -> Result<(String, Detail, Option<u64>, Option<String>), String> {
    let kind = i.kind.ok_or("kind is required")?;
    let date = crate::finance::validate_item_date(&i.date)?;
    if date.as_str() < CGT_START {
        return Err(format!(
            "{date} is before {CGT_START}, when capital gains tax began: Toolbox can't track a \
             pre-CGT holding"
        ));
    }
    if date.as_str() > last_day {
        return Err(format!("{date} is in the future"));
    }

    use EventKind as K;
    let trade = matches!(kind, K::Buy | K::Sell);
    let residency = matches!(kind, K::BecameResident | K::CeasedResident);
    let given = [
        ("units", i.units.is_some(), trade || kind == K::Split),
        ("unitPrice", i.unit_price.is_some(), trade || residency),
        (
            "amountCents",
            i.amount_cents.is_some(),
            !residency && kind != K::Split,
        ),
        ("feesCents", i.fees_cents.is_some(), trade),
        ("parcels", !i.parcels.is_empty(), kind == K::Sell),
        ("newUnits", i.new_units.is_some(), kind == K::Split),
        ("oldUnits", i.old_units.is_some(), kind == K::Split),
        ("personIds", !i.person_ids.is_empty(), residency),
        (
            "frankedCents",
            i.franked_cents.is_some(),
            kind == K::Dividend,
        ),
        (
            "frankingCreditCents",
            i.franking_credit_cents.is_some(),
            kind == K::Dividend,
        ),
        (
            "taxWithheldCents",
            i.tax_withheld_cents.is_some(),
            kind == K::Dividend,
        ),
        ("fxRate", i.fx_rate.is_some(), kind != K::Split),
    ];
    if let Some((field, ..)) = given.iter().find(|(_, set, used)| *set && !*used) {
        return Err(format!("{field} doesn't apply to: {}", kind.label()));
    }

    let units = || parse_units(i.units.as_deref().ok_or("units is required")?);
    let price = || parse_price(i.unit_price.as_deref().ok_or("unitPrice is required")?);
    let amount = || {
        let v = i.amount_cents.ok_or("amountCents is required")?;
        match money(v, "amountCents")? {
            0 => Err("amountCents must be more than zero".to_string()),
            v => Ok(v),
        }
    };
    let trade_amount = |units: i64| match (&i.unit_price, i.amount_cents) {
        (Some(_), Some(_)) => Err("give unitPrice or amountCents, not both".to_string()),
        (None, None) => Err("unitPrice or amountCents is required".into()),
        (Some(p), None) => money(value_cents(units, parse_price(p)?), "the amount"),
        (None, Some(a)) => money(a, "amountCents"),
    };
    let person_ids = || -> Result<Vec<String>, String> {
        let mut ids = i.person_ids.clone();
        ids.sort();
        ids.dedup();
        if let Some(p) = ids.iter().find(|p| !holding.owner_person_ids.contains(p)) {
            return Err(format!("person {p:?} doesn't own this holding"));
        }
        Ok(ids)
    };

    let detail = match kind {
        K::Buy => {
            let units = units()?;
            Detail::Buy {
                units,
                amount_cents: trade_amount(units)?,
                fees_cents: money(i.fees_cents.unwrap_or(0), "feesCents")?,
            }
        }
        K::Sell => {
            let units = units()?;
            let mut parcels: Vec<ParcelPick> = Vec::new();
            for (id, u) in &i.parcels {
                if parcels.iter().any(|p| &p.buy_event_id == id) {
                    return Err(format!("parcel {id:?} is listed twice"));
                }
                parcels.push(ParcelPick {
                    buy_event_id: id.clone(),
                    units: parse_units(u)?,
                });
            }
            let picked: i128 = parcels.iter().map(|p| i128::from(p.units)).sum();
            if !parcels.is_empty() && picked != i128::from(units) {
                return Err("the parcels' units don't add up to the units sold".into());
            }
            Detail::Sell {
                units,
                amount_cents: trade_amount(units)?,
                fees_cents: money(i.fees_cents.unwrap_or(0), "feesCents")?,
                parcels,
            }
        }
        K::Split => {
            let new_units = i.new_units.ok_or("newUnits is required")?;
            let old_units = i.old_units.ok_or("oldUnits is required")?;
            if new_units == old_units
                || !(1..=100_000).contains(&new_units)
                || !(1..=100_000).contains(&old_units)
            {
                return Err(
                    "a split needs two different whole numbers, e.g. newUnits 4, oldUnits 1 for a \
                     4-for-1"
                        .into(),
                );
            }
            Detail::Split {
                new_units,
                old_units,
                total_after: i.units.as_deref().map(parse_units).transpose()?,
            }
        }
        K::BecameResident => Detail::BecameResident {
            unit_price_micros: price()?,
            person_ids: person_ids()?,
        },
        K::CeasedResident => Detail::CeasedResident {
            unit_price_micros: price()?,
            person_ids: person_ids()?,
        },
        K::ReturnOfCapital => Detail::ReturnOfCapital {
            amount_cents: amount()?,
        },
        K::CostBaseAdjustment => {
            let v = i.amount_cents.ok_or("amountCents is required")?;
            if v == 0 || v.unsigned_abs() > MAX_AMOUNT_CENTS as u64 {
                return Err("amountCents must be a non-zero amount (negative to lower it)".into());
            }
            Detail::CostBaseAdjustment { amount_cents: v }
        }
        K::Dividend => {
            let amount_cents = amount()?;
            let franked_cents = money(i.franked_cents.unwrap_or(0), "frankedCents")?;
            let franking_credit_cents =
                money(i.franking_credit_cents.unwrap_or(0), "frankingCreditCents")?;
            let tax_withheld_cents = money(i.tax_withheld_cents.unwrap_or(0), "taxWithheldCents")?;
            if franked_cents > amount_cents || tax_withheld_cents > amount_cents {
                return Err(
                    "frankedCents and taxWithheldCents are parts of amountCents, so can't be more \
                     than it"
                        .into(),
                );
            }
            // 30% company tax: at most 30/70 of the franked part.
            if i128::from(franking_credit_cents) * 70 > i128::from(franked_cents) * 30 + 70 {
                return Err(
                    "frankingCreditCents is more than 30/70 of frankedCents, the most a company \
                     can attach"
                        .into(),
                );
            }
            Detail::Dividend {
                amount_cents,
                franked_cents,
                franking_credit_cents,
                tax_withheld_cents,
            }
        }
    };
    let fx_rate_micros = match i
        .fx_rate
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        Some(_) if holding.currency == "AUD" => {
            return Err("fxRate doesn't apply to a holding in AUD".into());
        }
        Some(r) => Some(fx::parse_rate_micros(r)?),
        None => None,
    };
    let note = super::optional_text(i.note.as_deref(), "note", MAX_EVENT_NOTE_LEN)?;
    Ok((date, detail, fx_rate_micros, note))
}

/// The order events apply in. Within a day a split comes first (that day's
/// trades are in new units), then buys, so shares bought and sold the same
/// day work whichever was entered first.
pub fn sort_events(events: &mut [HoldingEvent]) {
    let rank = |d: &Detail| match EventKind::of(d) {
        EventKind::Split => 0,
        EventKind::Buy => 1,
        EventKind::BecameResident | EventKind::CeasedResident => 2,
        EventKind::ReturnOfCapital | EventKind::CostBaseAdjustment => 3,
        EventKind::Sell => 4,
        EventKind::Dividend => 5,
    };
    events.sort_by(|a, b| {
        (&a.date, rank(&a.detail), a.created_at, &a.id).cmp(&(
            &b.date,
            rank(&b.detail),
            b.created_at,
            &b.id,
        ))
    });
}

// ── Residency ───────────────────────────────────────────────────────────────

/// Each person's changes of Australian tax residency, oldest first, gathered
/// from every holding: `(date, became a resident)`. Nothing recorded means a
/// resident throughout; before the first change, the opposite of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timeline(BTreeMap<String, Vec<(String, bool)>>);

/// The owners a residency event is about: all of them when it names none.
fn affected<'a>(h: &'a HouseholdHolding, person_ids: &'a [String]) -> &'a [String] {
    if person_ids.is_empty() {
        &h.fields.owner_person_ids
    } else {
        person_ids
    }
}

/// `(date, people, became)` of a residency event.
fn residency_of<'a>(
    h: &'a HouseholdHolding,
    e: &'a HoldingEvent,
) -> Option<(&'a str, &'a [String], bool)> {
    match &e.detail {
        Detail::BecameResident { person_ids, .. } => Some((&e.date, affected(h, person_ids), true)),
        Detail::CeasedResident { person_ids, .. } => {
            Some((&e.date, affected(h, person_ids), false))
        }
        _ => None,
    }
}

impl Timeline {
    pub fn of(holdings: &[HouseholdHolding]) -> Self {
        let mut sets: BTreeMap<String, BTreeSet<(String, bool)>> = BTreeMap::new();
        for h in holdings {
            for (date, people, became) in h.events.iter().filter_map(|e| residency_of(h, e)) {
                for p in people {
                    sets.entry(p.clone())
                        .or_default()
                        .insert((date.to_string(), became));
                }
            }
        }
        Self(
            sets.into_iter()
                .map(|(p, s)| (p, s.into_iter().collect()))
                .collect(),
        )
    }

    fn changes(&self, person: &str) -> &[(String, bool)] {
        self.0.get(person).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether `person` was an Australian tax resident on `date` (the day of
    /// a change counts as after it).
    pub fn resident_on(&self, person: &str, date: &str) -> bool {
        let changes = self.changes(person);
        match changes.iter().rev().find(|(d, _)| d.as_str() <= date) {
            Some((_, became)) => *became,
            None => changes.first().is_none_or(|(_, became)| !became),
        }
    }

    /// Changes that can't both be right: the same one twice running, on
    /// different days. `(person, message)`.
    pub fn problems(&self) -> Vec<(String, String)> {
        self.0
            .iter()
            .flat_map(|(person, changes)| {
                changes.windows(2).filter(|w| w[0].1 == w[1].1).map(|w| {
                    let what = if w[0].1 { "becoming" } else { "stopping being" };
                    (
                        person.clone(),
                        format!(
                            "recorded as {what} an Australian tax resident on both {} and {}: \
                             use one date on every holding",
                            w[0].0, w[1].0
                        ),
                    )
                })
            })
            .collect()
    }
}

// ── Replay ──────────────────────────────────────────────────────────────────

/// One owner's share of a parcel for tax.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerBasis {
    pub person_id: String,
    /// The day it counts as acquired: the purchase, or the last reset.
    pub acquired: String,
    /// AUD.
    pub cost_cents: i64,
}

/// What is left of one buy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parcel {
    pub buy_event_id: String,
    pub bought: String,
    pub units: i64,
    /// AUD actually paid for what is left.
    pub invested_cents: i64,
    pub owners: Vec<OwnerBasis>,
}

impl Parcel {
    pub fn cost_cents(&self) -> i64 {
        self.owners.iter().map(|o| o.cost_cents).sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Treatment {
    /// Held 12 months: the 50% discount applies (before 1 July 2027).
    Discount,
    /// A gain on something held for less.
    NoDiscount,
    Loss,
    /// Made while a foreign resident: not taxable in Australia.
    ForeignResident,
}

/// One owner's gain or loss on one parcel at one event. All AUD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GainRow {
    pub holding_id: String,
    pub event_id: String,
    /// `Sell`, `CeasedResident`, `ReturnOfCapital` or `CostBaseAdjustment`.
    pub kind: EventKind,
    pub person_id: String,
    pub date: String,
    pub acquired: String,
    /// The whole holding's units, of which this owner has an equal share.
    pub units: i64,
    pub owner_count: usize,
    /// After brokerage.
    pub proceeds_cents: i64,
    pub cost_cents: i64,
    pub gain_cents: i64,
    pub treatment: Treatment,
}

/// One owner's share of one dividend. All AUD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DividendRow {
    pub holding_id: String,
    pub event_id: String,
    pub person_id: String,
    pub date: String,
    pub amount_cents: i64,
    pub franked_cents: i64,
    pub franking_credit_cents: i64,
    pub tax_withheld_cents: i64,
    /// Paid while its owner was an Australian tax resident.
    pub resident: bool,
}

/// Where a holding's history leaves it. All AUD.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replay {
    pub parcels: Vec<Parcel>,
    pub gains: Vec<GainRow>,
    pub dividends: Vec<DividendRow>,
    /// Everything ever paid for units, fees included.
    pub bought_cents: i64,
    /// Sale proceeds less what the units sold had cost, in real money.
    pub realised_cents: i64,
    /// Dividends (less tax withheld) and capital returned.
    pub income_cents: i64,
    /// Money in (+) and out (−) by day.
    pub flows: Vec<(String, i64)>,
    pub problems: Vec<String>,
}

impl Replay {
    pub fn units(&self) -> i64 {
        self.parcels.iter().map(|p| p.units).sum()
    }
    pub fn cost_base_cents(&self) -> i64 {
        self.parcels.iter().map(Parcel::cost_cents).sum()
    }
    pub fn invested_cents(&self) -> i64 {
        self.parcels.iter().map(|p| p.invested_cents).sum()
    }
}

/// The rate on or before `date`, with its own date.
fn rate_on<'a>(rates: &'a Rates, date: &str) -> Option<&'a (String, u64)> {
    let after = rates.partition_point(|(d, _)| d.as_str() <= date);
    rates.get(after.checked_sub(1)?)
}

fn days_between(from: &str, to: &str) -> i64 {
    match (parse_date(from), parse_date(to)) {
        (Ok(a), Ok(b)) => (b - a).num_days(),
        _ => 0,
    }
}

/// Converts one event's amounts to AUD.
struct Converter(Option<u64>);

impl Converter {
    fn for_event(
        currency: &str,
        e: &HoldingEvent,
        rates: &Rates,
        problems: &mut Vec<String>,
    ) -> Result<Self, String> {
        if currency == "AUD" || matches!(e.detail, Detail::Split { .. }) {
            return Ok(Self(None));
        }
        if let Some(r) = e.fx_rate_micros {
            return Ok(Self(Some(r)));
        }
        if currency != "USD" {
            return Err(format!(
                "{}: give fxRate, the {currency} per 1 AUD that day — Toolbox only loads USD rates",
                e.date
            ));
        }
        let (day, rate) = rate_on(rates, &e.date).ok_or_else(|| {
            format!(
                "{}: there is no AUD/USD rate loaded for that day or before it; import the RBA's \
                 rates for it, or give fxRate (USD per 1 AUD)",
                e.date
            )
        })?;
        if days_between(day, &e.date) > STALE_RATE_DAYS {
            problems.push(format!(
                "the entry on {} uses the exchange rate from {day}, the last one loaded before \
                 it: import newer rates or give its fxRate",
                e.date
            ));
        }
        Ok(Self(Some(*rate)))
    }
    fn aud(&self, cents: i64) -> i64 {
        match self.0 {
            None => cents,
            Some(r) => fx::usd_cents_to_aud_cents(cents, r),
        }
    }
}

/// Work through a holding's history up to and including `until` (all of it
/// when `None`). `Err` says which entry doesn't fit: more sold than held, a
/// parcel that isn't there, no exchange rate.
pub fn replay(
    h: &HouseholdHolding,
    timeline: &Timeline,
    rates: &Rates,
    until: Option<&str>,
) -> Result<Replay, String> {
    let mut events = h.events.clone();
    sort_events(&mut events);
    let owners = &h.fields.owner_person_ids;
    let equal = vec![1i64; owners.len()];
    let mut r = Replay::default();

    // Residency changes of the owners this holding has no entry for: the
    // value on that day is missing if any of it was held then.
    let mut unrecorded: Vec<(&str, &str, bool)> = owners
        .iter()
        .flat_map(|p| {
            timeline
                .changes(p)
                .iter()
                .map(move |(d, became)| (d.as_str(), p.as_str(), *became))
        })
        .filter(|(date, person, _)| {
            !events
                .iter()
                .filter_map(|e| residency_of(h, e))
                .any(|(d, people, _)| d == *date && people.iter().any(|p| p == person))
        })
        .collect();
    unrecorded.sort();
    let mut unrecorded = unrecorded.into_iter().peekable();

    let wanted = events
        .iter()
        .filter(|e| until.is_none_or(|u| e.date.as_str() <= u));
    for e in wanted.map(Some).chain([None]) {
        while let Some((date, _, became)) = unrecorded
            .next_if(|(d, ..)| e.map_or(until.is_none_or(|u| *d <= u), |e| *d <= e.date.as_str()))
        {
            if r.parcels.iter().any(|p| p.bought.as_str() < date) {
                let what = if became { "became" } else { "stopped being" };
                r.problems.push(format!(
                    "an owner {what} an Australian tax resident on {date} while this was held, \
                     but its market value that day isn't recorded, so its cost base is wrong"
                ));
            }
        }
        let Some(e) = e else { break };
        apply(h, e, &equal, timeline, rates, &mut r)?;
    }
    Ok(r)
}

fn apply(
    h: &HouseholdHolding,
    e: &HoldingEvent,
    equal: &[i64],
    timeline: &Timeline,
    rates: &Rates,
    r: &mut Replay,
) -> Result<(), String> {
    let owners = &h.fields.owner_person_ids;
    let fx = Converter::for_event(&h.fields.currency, e, rates, &mut r.problems)?;
    let gain = |kind, o: &OwnerBasis, units, proceeds: i64, cost: i64| -> Result<GainRow, String> {
        let gain_cents = proceeds - cost;
        // Stopping being a resident is itself taxed as a resident.
        let taxable =
            kind == EventKind::CeasedResident || timeline.resident_on(&o.person_id, &e.date);
        Ok(GainRow {
            holding_id: h.id.clone(),
            event_id: e.id.clone(),
            kind,
            person_id: o.person_id.clone(),
            date: e.date.clone(),
            acquired: o.acquired.clone(),
            units,
            owner_count: owners.len(),
            proceeds_cents: proceeds,
            cost_cents: cost,
            gain_cents,
            treatment: if !taxable {
                Treatment::ForeignResident
            } else if gain_cents < 0 {
                Treatment::Loss
            } else if held_twelve_months(&o.acquired, &e.date)? {
                Treatment::Discount
            } else {
                Treatment::NoDiscount
            },
        })
    };
    let held = r.units();
    if held == 0 && !matches!(e.detail, Detail::Buy { .. } | Detail::Dividend { .. }) {
        return Err(format!(
            "{}: {} — nothing is held on that day",
            e.date,
            EventKind::of(&e.detail).label()
        ));
    }

    match &e.detail {
        Detail::Buy {
            units,
            amount_cents,
            fees_cents,
        } => {
            let cost = fx.aud(amount_cents + fees_cents);
            r.parcels.push(Parcel {
                buy_event_id: e.id.clone(),
                bought: e.date.clone(),
                units: *units,
                invested_cents: cost,
                owners: owners
                    .iter()
                    .zip(shares(cost, equal))
                    .map(|(p, cost_cents)| OwnerBasis {
                        person_id: p.clone(),
                        acquired: e.date.clone(),
                        cost_cents,
                    })
                    .collect(),
            });
            r.bought_cents += cost;
            r.flows.push((e.date.clone(), -cost));
        }
        Detail::Sell {
            units,
            amount_cents,
            fees_cents,
            parcels,
        } => {
            if *units > held {
                return Err(format!(
                    "{}: {} units sold, but only {} held",
                    e.date,
                    format_units(*units),
                    format_units(held)
                ));
            }
            // Which parcels, by position.
            let mut picks: Vec<(usize, i64)> = Vec::new();
            if parcels.is_empty() {
                let mut left = *units;
                for (i, p) in r.parcels.iter().enumerate() {
                    let take = left.min(p.units);
                    if take > 0 {
                        picks.push((i, take));
                        left -= take;
                    }
                }
            } else {
                for pick in parcels {
                    let i = r
                        .parcels
                        .iter()
                        .position(|p| p.buy_event_id == pick.buy_event_id)
                        .filter(|i| r.parcels[*i].units >= pick.units)
                        .ok_or_else(|| {
                            format!(
                                "{}: the parcel {} doesn't have {} units left to sell",
                                e.date,
                                pick.buy_event_id,
                                format_units(pick.units)
                            )
                        })?;
                    picks.push((i, pick.units));
                }
            }
            let proceeds = fx.aud(amount_cents - fees_cents);
            let weights: Vec<i64> = picks.iter().map(|(_, u)| *u).collect();
            let mut sold_cost = 0;
            for ((i, take), proceeds) in picks.iter().zip(shares(proceeds, &weights)) {
                let p = &mut r.parcels[*i];
                let part = |total: i64| {
                    div_round(i128::from(total) * i128::from(*take), i128::from(p.units))
                };
                let invested = part(p.invested_cents);
                let costs: Vec<i64> = p.owners.iter().map(|o| part(o.cost_cents)).collect();
                for ((o, cost), proceeds) in
                    p.owners.iter_mut().zip(costs).zip(shares(proceeds, equal))
                {
                    r.gains
                        .push(gain(EventKind::Sell, o, *take, proceeds, cost)?);
                    o.cost_cents -= cost;
                }
                p.invested_cents -= invested;
                p.units -= take;
                sold_cost += invested;
            }
            r.parcels.retain(|p| p.units > 0);
            r.realised_cents += proceeds - sold_cost;
            r.flows.push((e.date.clone(), proceeds));
        }
        Detail::Split {
            new_units,
            old_units,
            total_after,
        } => {
            let exact = i128::from(held) * i128::from(*new_units);
            let computed = div_round(exact, i128::from(*old_units));
            let total = total_after.unwrap_or(computed);
            if (total - computed).abs() > UNIT_SCALE {
                return Err(format!(
                    "{}: a {new_units}-for-{old_units} split of {} units makes {}, not {}",
                    e.date,
                    format_units(held),
                    format_units(computed),
                    format_units(total)
                ));
            }
            let weights: Vec<i64> = r.parcels.iter().map(|p| p.units).collect();
            let after = shares(total, &weights);
            if after.contains(&0) {
                return Err(format!("{}: the split would leave a parcel empty", e.date));
            }
            for (p, units) in r.parcels.iter_mut().zip(after) {
                p.units = units;
            }
        }
        Detail::BecameResident {
            unit_price_micros,
            person_ids,
        }
        | Detail::CeasedResident {
            unit_price_micros,
            person_ids,
        } => {
            let ceased = matches!(e.detail, Detail::CeasedResident { .. });
            let people = affected(h, person_ids);
            for p in &mut r.parcels {
                let value = fx.aud(value_cents(p.units, *unit_price_micros));
                for (o, value) in p.owners.iter_mut().zip(shares(value, equal)) {
                    if !people.contains(&o.person_id) {
                        continue;
                    }
                    if ceased {
                        let kind = EventKind::CeasedResident;
                        r.gains.push(gain(kind, o, p.units, value, o.cost_cents)?);
                    }
                    o.cost_cents = value;
                    o.acquired = e.date.clone();
                }
            }
        }
        Detail::ReturnOfCapital { amount_cents } | Detail::CostBaseAdjustment { amount_cents } => {
            let cash = matches!(e.detail, Detail::ReturnOfCapital { .. });
            let aud = fx.aud(*amount_cents);
            let change = if cash { -aud } else { aud };
            let weights: Vec<i64> = r.parcels.iter().map(|p| p.units).collect();
            for (p, change) in r.parcels.iter_mut().zip(shares(change, &weights)) {
                for (o, change) in p.owners.iter_mut().zip(shares(change, equal)) {
                    let cost = o.cost_cents + change;
                    if cost < 0 {
                        // More than the whole cost base: the rest is a gain.
                        let kind = EventKind::of(&e.detail);
                        r.gains.push(gain(kind, o, p.units, -change, o.cost_cents)?);
                    }
                    o.cost_cents = cost.max(0);
                }
            }
            if cash {
                r.income_cents += aud;
                r.flows.push((e.date.clone(), aud));
            }
        }
        Detail::Dividend {
            amount_cents,
            franked_cents,
            franking_credit_cents,
            tax_withheld_cents,
        } => {
            let amount = fx.aud(*amount_cents);
            let withheld = fx.aud(*tax_withheld_cents);
            let split = [
                amount,
                fx.aud(*franked_cents),
                fx.aud(*franking_credit_cents),
                withheld,
            ]
            .map(|v| shares(v, equal));
            for (i, person) in owners.iter().enumerate() {
                r.dividends.push(DividendRow {
                    holding_id: h.id.clone(),
                    event_id: e.id.clone(),
                    person_id: person.clone(),
                    date: e.date.clone(),
                    amount_cents: split[0][i],
                    franked_cents: split[1][i],
                    franking_credit_cents: split[2][i],
                    tax_withheld_cents: split[3][i],
                    resident: timeline.resident_on(person, &e.date),
                });
            }
            r.income_cents += amount - withheld;
            r.flows.push((e.date.clone(), amount - withheld));
        }
    }
    Ok(())
}

// ── Return ──────────────────────────────────────────────────────────────────

/// What a holding (or several added together) is worth and has returned, in
/// AUD cents. The market figures are `None` when a price is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Figures {
    /// The tax cost base of what is held.
    pub cost_base_cents: i64,
    /// What was actually paid for what is held.
    pub invested_cents: i64,
    /// Everything ever paid, for units since sold too.
    pub bought_cents: i64,
    pub realised_cents: i64,
    pub income_cents: i64,
    pub market_value_cents: Option<i64>,
}

impl Figures {
    pub fn unrealised_cents(&self) -> Option<i64> {
        self.market_value_cents.map(|v| v - self.invested_cents)
    }
    /// The gain a sale today would make against the tax cost base.
    pub fn unrealised_taxable_cents(&self) -> Option<i64> {
        self.market_value_cents.map(|v| v - self.cost_base_cents)
    }
    /// Unrealised, realised and income together, franking credits not
    /// included.
    pub fn total_return_cents(&self) -> Option<i64> {
        self.unrealised_cents()
            .map(|u| u + self.realised_cents + self.income_cents)
    }
    /// The total return as basis points of everything ever paid.
    pub fn total_return_bps(&self) -> Option<i64> {
        let total = self.total_return_cents()?;
        (self.bought_cents > 0)
            .then(|| div_round(i128::from(total) * 10_000, i128::from(self.bought_cents)))
    }
    pub fn add(&mut self, o: &Self) {
        self.cost_base_cents += o.cost_base_cents;
        self.invested_cents += o.invested_cents;
        self.bought_cents += o.bought_cents;
        self.realised_cents += o.realised_cents;
        self.income_cents += o.income_cents;
        self.market_value_cents = self
            .market_value_cents
            .zip(o.market_value_cents)
            .map(|(a, b)| a + b);
    }
    /// What adding starts from.
    pub fn zero() -> Self {
        Self {
            market_value_cents: Some(0),
            ..Default::default()
        }
    }
}

/// A holding as it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub replay: Replay,
    pub figures: Figures,
    /// Money-weighted yearly return (basis points); `None` in the first
    /// year, when it would be misleading, or without a price.
    pub annualised_bps: Option<i64>,
    /// The price in today's units: one recorded before a split is adjusted.
    pub price_micros: Option<i64>,
}

pub fn position(
    h: &HouseholdHolding,
    timeline: &Timeline,
    rates: &Rates,
    today: &str,
) -> Result<Position, String> {
    let mut replay = replay(h, timeline, rates, None)?;
    let units = replay.units();
    let price_micros = h.price.as_ref().map(|p| {
        let mut micros = p.unit_price_micros;
        for e in h.events.iter().filter(|e| e.date > p.date) {
            if let Detail::Split {
                new_units,
                old_units,
                ..
            } = e.detail
            {
                micros = div_round(
                    i128::from(micros) * i128::from(old_units),
                    i128::from(new_units),
                );
            }
        }
        micros
    });
    // The newest rate known: the household's, or one given on an entry.
    let given = h
        .events
        .iter()
        .filter_map(|e| e.fx_rate_micros.map(|r| (e.date.as_str(), r)))
        .max_by_key(|(date, _)| *date);
    let currency = h.fields.currency.as_str();
    let newest = match currency {
        "AUD" => Some((today, 1_000_000)),
        "USD" => rate_on(rates, today)
            .map(|(date, r)| (date.as_str(), *r))
            .max(given),
        _ => given,
    };
    let rate = newest.map(|(_, r)| r);
    if units > 0 && h.price.is_some() {
        match newest {
            None => replay.problems.push(format!(
                "no {currency} exchange rate to value it in AUD: load the rates, or give one on \
                 an entry"
            )),
            Some((date, _)) if days_between(date, today) > STALE_VALUATION_DAYS => {
                replay.problems.push(format!(
                    "its market value uses the {currency} exchange rate of {date}, the newest \
                     known: load newer rates"
                ))
            }
            Some(_) => {}
        }
    }
    let market_value_cents = if units == 0 {
        Some(0)
    } else {
        price_micros
            .zip(rate)
            .map(|(p, r)| fx::usd_cents_to_aud_cents(value_cents(units, p), r))
    };
    let figures = Figures {
        cost_base_cents: replay.cost_base_cents(),
        invested_cents: replay.invested_cents(),
        bought_cents: replay.bought_cents,
        realised_cents: replay.realised_cents,
        income_cents: replay.income_cents,
        market_value_cents,
    };
    let annualised_bps = market_value_cents.and_then(|v| annualised_bps(&replay.flows, v, today));
    Ok(Position {
        replay,
        figures,
        annualised_bps,
        price_micros,
    })
}

/// The yearly rate at which `flows` grow to `value_now` (XIRR), by bisection.
/// A rate for display, so the one place a float is used.
pub fn annualised_bps(flows: &[(String, i64)], value_now: i64, today: &str) -> Option<i64> {
    let first = flows.iter().map(|(d, _)| d.as_str()).min()?;
    if days_between(first, today) < 365 {
        return None;
    }
    let all: Vec<(f64, f64)> = flows
        .iter()
        .map(|(d, c)| (days_between(first, d) as f64 / 365.0, *c as f64))
        .chain([(days_between(first, today) as f64 / 365.0, value_now as f64)])
        .collect();
    let npv = |rate: f64| -> f64 { all.iter().map(|(t, c)| c / (1.0 + rate).powf(*t)).sum() };
    let (mut lo, mut hi) = (-0.9999, 100.0);
    if npv(lo) <= 0.0 || npv(hi) >= 0.0 {
        return None;
    }
    for _ in 0..200 {
        let mid = (lo + hi) / 2.0;
        if npv(mid) > 0.0 { lo = mid } else { hi = mid }
    }
    Some((lo * 10_000.0).round() as i64)
}

// ── A tax year ──────────────────────────────────────────────────────────────

/// One person's investment income for one financial year, in AUD cents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersonYear {
    pub person_id: String,
    pub discount_gains_cents: i64,
    pub other_gains_cents: i64,
    /// Positive.
    pub losses_cents: i64,
    /// Gains and losses made while a foreign resident, left out of the rest.
    pub foreign_resident_gains_cents: i64,
    /// Unused losses from earlier years recorded here. `None`, with the
    /// figures after it, once the discount rules no longer apply.
    pub losses_brought_forward_cents: Option<i64>,
    pub losses_applied_cents: Option<i64>,
    pub discount_cents: Option<i64>,
    pub net_capital_gain_cents: Option<i64>,
    pub losses_carried_forward_cents: Option<i64>,
    /// Dividends received as a resident.
    pub dividends_cents: i64,
    pub franked_cents: i64,
    pub unfranked_cents: i64,
    pub franking_credits_cents: i64,
    pub tax_withheld_cents: i64,
}

impl PersonYear {
    /// All the year's taxable gains before losses and the discount.
    pub fn total_gains_cents(&self) -> i64 {
        self.discount_gains_cents + self.other_gains_cents
    }
}

/// Losses come off gains that get no discount first, then off the others
/// before they are halved — the order that leaves the least to tax. Losses
/// of earlier years recorded in Toolbox carry forward into this one.
pub fn person_year(
    person_id: &str,
    year: i32,
    gains: &[&GainRow],
    dividends: &[&DividendRow],
) -> Result<PersonYear, String> {
    let mut by_year: BTreeMap<i32, PersonYear> = BTreeMap::new();
    by_year.entry(year).or_default();
    for g in gains.iter().filter(|g| g.person_id == person_id) {
        let y = financial_year_of(&g.date)?;
        if y > year {
            continue;
        }
        let e = by_year.entry(y).or_default();
        match g.treatment {
            Treatment::Discount => e.discount_gains_cents += g.gain_cents,
            Treatment::NoDiscount => e.other_gains_cents += g.gain_cents,
            Treatment::Loss => e.losses_cents -= g.gain_cents,
            Treatment::ForeignResident => e.foreign_resident_gains_cents += g.gain_cents,
        }
    }
    let mut brought = 0;
    for (y, e) in by_year.iter_mut() {
        if *y > LAST_DISCOUNT_YEAR {
            break;
        }
        let pool = e.losses_cents + brought;
        let off_other = pool.min(e.other_gains_cents);
        let off_discount = (pool - off_other).min(e.discount_gains_cents);
        let discountable = e.discount_gains_cents - off_discount;
        let discount = discountable / 2;
        e.losses_brought_forward_cents = Some(brought);
        e.losses_applied_cents = Some(off_other + off_discount);
        e.discount_cents = Some(discount);
        e.net_capital_gain_cents = Some(e.other_gains_cents - off_other + discountable - discount);
        brought = pool - off_other - off_discount;
        e.losses_carried_forward_cents = Some(brought);
    }
    let mut result = by_year.remove(&year).unwrap_or_default();
    result.person_id = person_id.to_string();
    for d in dividends.iter().filter(|d| d.person_id == person_id) {
        if !d.resident || financial_year_of(&d.date)? != year {
            continue;
        }
        result.dividends_cents += d.amount_cents;
        result.franked_cents += d.franked_cents;
        result.unfranked_cents += d.amount_cents - d.franked_cents;
        result.franking_credits_cents += d.franking_credit_cents;
        result.tax_withheld_cents += d.tax_withheld_cents;
    }
    Ok(result)
}

/// What one owner held of one parcel at 30 June.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldRow {
    pub holding_id: String,
    pub person_id: String,
    pub bought: String,
    pub acquired: String,
    pub units: i64,
    pub owner_count: usize,
    pub cost_cents: i64,
}

/// One financial year of the household's investments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaxYear {
    pub year: i32,
    pub people: Vec<PersonYear>,
    pub gains: Vec<GainRow>,
    pub dividends: Vec<DividendRow>,
    pub held: Vec<HeldRow>,
    /// `(holding id, event)`, in date order.
    pub events: Vec<(String, HoldingEvent)>,
    /// `(holding id, message)`; no holding when it is about the whole year.
    pub problems: Vec<(Option<String>, String)>,
}

/// `person_id` narrows everything to one owner.
pub fn tax_year(
    holdings: &[HouseholdHolding],
    rates: &Rates,
    year: i32,
    person_id: Option<&str>,
) -> Result<TaxYear, String> {
    let timeline = Timeline::of(holdings);
    let (from, to) = (format!("{year}-07-01"), format!("{}-06-30", year + 1));
    let in_year = |d: &str| d >= from.as_str() && d <= to.as_str();
    let wanted = |p: &str| person_id.is_none_or(|w| w == p);
    let (mut gains, mut dividends, mut held, mut events, mut problems) =
        (vec![], vec![], vec![], vec![], vec![]);
    let mut people: BTreeSet<&str> = BTreeSet::new();

    for h in holdings {
        let owners = &h.fields.owner_person_ids;
        if !owners.iter().any(|p| wanted(p)) {
            continue;
        }
        people.extend(owners.iter().map(String::as_str).filter(|p| wanted(p)));
        let r = replay(h, &timeline, rates, Some(&to))
            .map_err(|e| format!("{}: {e}", h.fields.symbol))?;
        problems.extend(r.problems.into_iter().map(|p| (Some(h.id.clone()), p)));
        for p in &r.parcels {
            held.extend(
                p.owners
                    .iter()
                    .filter(|o| wanted(&o.person_id))
                    .map(|o| HeldRow {
                        holding_id: h.id.clone(),
                        person_id: o.person_id.clone(),
                        bought: p.bought.clone(),
                        acquired: o.acquired.clone(),
                        units: p.units,
                        owner_count: p.owners.len(),
                        cost_cents: o.cost_cents,
                    }),
            );
        }
        gains.extend(r.gains);
        dividends.extend(r.dividends);
        let mut entries = h.events.clone();
        sort_events(&mut entries);
        events.extend(
            entries
                .into_iter()
                .filter(|e| in_year(&e.date))
                .map(|e| (h.id.clone(), e)),
        );
    }
    problems.extend(
        timeline
            .problems()
            .into_iter()
            .filter(|(p, _)| wanted(p))
            .map(|(_, m)| (None, format!("A person is {m}"))),
    );
    let all_gains: Vec<&GainRow> = gains.iter().collect();
    let all_dividends: Vec<&DividendRow> = dividends.iter().collect();
    let people = people
        .into_iter()
        .map(|p| person_year(p, year, &all_gains, &all_dividends))
        .collect::<Result<Vec<_>, _>>()?;
    gains.retain(|g| wanted(&g.person_id) && in_year(&g.date));
    gains.sort_by(|a, b| a.date.cmp(&b.date));
    dividends.retain(|d| wanted(&d.person_id) && in_year(&d.date));
    dividends.sort_by(|a, b| a.date.cmp(&b.date));
    events.sort_by(|a, b| a.1.date.cmp(&b.1.date));
    if year > LAST_DISCOUNT_YEAR {
        problems.push((None, REFORM_NOTE.to_string()));
    }
    Ok(TaxYear {
        year,
        people,
        gains,
        dividends,
        held,
        events,
        problems,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::HoldingPrice;

    const U: i64 = UNIT_SCALE;

    fn holding(id: &str, currency: &str, owners: &[&str]) -> HouseholdHolding {
        HouseholdHolding {
            id: id.into(),
            instance_id: "inst".into(),
            fields: HouseholdHoldingFields {
                symbol: id.to_uppercase(),
                name: id.into(),
                currency: currency.into(),
                owner_person_ids: owners.iter().map(|o| o.to_string()).collect(),
                account_id: None,
                notes: None,
            },
            events: vec![],
            price: None,
            version: 1,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn ev(id: &str, date: &str, detail: Detail) -> HoldingEvent {
        HoldingEvent {
            id: id.into(),
            date: date.into(),
            detail,
            fx_rate_micros: None,
            note: None,
            created_by_user_id: None,
            created_at: 0,
        }
    }

    fn buy(units: i64, amount_cents: i64, fees_cents: i64) -> Detail {
        Detail::Buy {
            units: units * U,
            amount_cents,
            fees_cents,
        }
    }

    fn sell(units: i64, amount_cents: i64, fees_cents: i64) -> Detail {
        Detail::Sell {
            units: units * U,
            amount_cents,
            fees_cents,
            parcels: vec![],
        }
    }

    fn run(h: &HouseholdHolding) -> Replay {
        replay(h, &Timeline::of(std::slice::from_ref(h)), &[], None).unwrap()
    }

    #[test]
    fn decimals_are_exact_and_round_trip() {
        assert_eq!(parse_units("12.5").unwrap(), 1_250_000_000);
        assert_eq!(parse_units("1,000").unwrap(), 1000 * U);
        assert_eq!(parse_units("0.00000001").unwrap(), 1);
        for bad in [
            "",
            ".",
            "0",
            "-1",
            "1e3",
            "1.000000001",
            "1.2.3",
            "99999999999",
        ] {
            assert!(parse_units(bad).is_err(), "{bad}");
        }
        assert_eq!(format_units(1_250_000_000), "12.5");
        assert_eq!(format_units(3 * U), "3");
        assert_eq!(parse_price("$101.25").unwrap(), 101_250_000);
        assert_eq!(format_price(101_000_000), "101.00");
        assert_eq!(format_price(37_500), "0.0375");
        assert_eq!(value_cents(parse_units("3").unwrap(), 33_333_333), 10_000);
    }

    #[test]
    fn shares_always_add_up() {
        assert_eq!(shares(100, &[1, 1, 1]), vec![33, 34, 33]);
        assert_eq!(shares(-101, &[1, 1]).iter().sum::<i64>(), -101);
    }

    #[test]
    fn twelve_months_counts_neither_end() {
        // The ATO's own example.
        assert!(!held_twelve_months("2002-02-02", "2003-02-02").unwrap());
        assert!(held_twelve_months("2002-02-02", "2003-02-03").unwrap());
        assert!(!held_twelve_months("2024-02-28", "2025-02-28").unwrap());
        assert!(held_twelve_months("2024-02-28", "2025-03-01").unwrap());
        assert!(held_twelve_months("2024-12-31", "2026-01-01").unwrap());
    }

    #[test]
    fn a_sale_takes_the_oldest_first_and_costs_add_up() {
        let mut h = holding("vas", "AUD", &["sam"]);
        h.events = vec![
            ev("s", "2025-08-01", sell(150, 180_000, 1_000)),
            ev("b2", "2025-03-01", buy(100, 110_000, 1_000)),
            ev("b1", "2024-01-01", buy(100, 99_000, 1_000)),
        ];
        let r = run(&h);
        assert_eq!(r.units(), 50 * U);
        // 100 at $1,000, then half of $1,110.
        assert_eq!(r.gains.len(), 2);
        assert_eq!(r.gains[0].cost_cents, 100_000);
        assert_eq!(r.gains[0].treatment, Treatment::Discount);
        assert_eq!(r.gains[1].cost_cents, 55_500);
        assert_eq!(r.gains[1].treatment, Treatment::NoDiscount);
        let proceeds: i64 = r.gains.iter().map(|g| g.proceeds_cents).sum();
        assert_eq!(proceeds, 179_000);
        assert_eq!(r.cost_base_cents(), 55_500);
        assert_eq!(r.realised_cents, 179_000 - 155_500);
    }

    #[test]
    fn named_parcels_are_sold_and_overselling_is_refused() {
        let mut h = holding("vas", "AUD", &["sam"]);
        h.events = vec![
            ev("b1", "2024-01-01", buy(100, 100_000, 0)),
            ev("b2", "2024-02-01", buy(100, 150_000, 0)),
            ev(
                "s",
                "2024-03-01",
                Detail::Sell {
                    units: 10 * U,
                    amount_cents: 12_000,
                    fees_cents: 0,
                    parcels: vec![ParcelPick {
                        buy_event_id: "b2".into(),
                        units: 10 * U,
                    }],
                },
            ),
        ];
        let r = run(&h);
        assert_eq!(r.gains[0].cost_cents, 15_000);
        assert_eq!(r.gains[0].treatment, Treatment::Loss);
        assert_eq!(r.parcels[0].units, 100 * U);

        h.events.push(ev("s2", "2024-04-01", sell(191, 1, 0)));
        let t = Timeline::default();
        assert!(
            replay(&h, &t, &[], None)
                .unwrap_err()
                .contains("only 190 held")
        );
        // Dated before the shares were bought.
        h.events.pop();
        h.events.push(ev("s3", "2023-01-01", sell(1, 1, 0)));
        assert!(replay(&h, &t, &[], None).is_err());
    }

    #[test]
    fn a_split_changes_units_not_cost_or_dates() {
        let mut h = holding("aapl", "AUD", &["sam"]);
        h.events = vec![
            ev("b1", "2020-01-01", buy(10, 400_000, 0)),
            ev(
                "x",
                "2020-08-31",
                Detail::Split {
                    new_units: 4,
                    old_units: 1,
                    total_after: None,
                },
            ),
            ev("s", "2021-06-01", sell(20, 250_000, 0)),
        ];
        // Priced before the split: adjusted to today's units.
        h.price = Some(HoldingPrice {
            date: "2020-08-01".into(),
            unit_price_micros: 400_000_000,
        });
        let t = Timeline::default();
        let p = position(&h, &t, &[], "2021-06-02").unwrap();
        assert_eq!(p.replay.units(), 20 * U);
        assert_eq!(p.replay.cost_base_cents(), 200_000);
        assert_eq!(p.replay.gains[0].acquired, "2020-01-01");
        assert_eq!(p.price_micros, Some(100_000_000));
        assert_eq!(p.figures.market_value_cents, Some(200_000));

        // A consolidation that rounded to whole units, then one that can't be right.
        h.events = vec![
            ev("b1", "2020-01-01", buy(15, 1_500, 0)),
            ev(
                "x",
                "2020-08-31",
                Detail::Split {
                    new_units: 1,
                    old_units: 10,
                    total_after: Some(2 * U),
                },
            ),
        ];
        assert_eq!(run(&h).units(), 2 * U);
        h.events[1].detail = Detail::Split {
            new_units: 1,
            old_units: 10,
            total_after: Some(5 * U),
        };
        assert!(replay(&h, &t, &[], None).is_err());
    }

    #[test]
    fn becoming_a_resident_resets_cost_and_the_discount_clock_but_not_the_return() {
        let mut h = holding("msft", "AUD", &["sam"]);
        h.events = vec![
            ev("b1", "2018-01-01", buy(10, 100_000, 0)),
            ev("s0", "2019-01-01", sell(1, 20_000, 0)),
            ev(
                "r",
                "2021-07-01",
                Detail::BecameResident {
                    unit_price_micros: 300_000_000,
                    person_ids: vec![],
                },
            ),
            ev("s1", "2022-07-01", sell(1, 35_000, 0)),
            ev("s2", "2022-07-02", sell(1, 35_000, 0)),
        ];
        let r = run(&h);
        assert_eq!(r.gains[0].treatment, Treatment::ForeignResident);
        assert_eq!(r.gains[1].cost_cents, 30_000);
        assert_eq!(r.gains[1].acquired, "2021-07-01");
        assert_eq!(r.gains[1].treatment, Treatment::NoDiscount);
        assert_eq!(r.gains[2].treatment, Treatment::Discount);
        assert_eq!(r.cost_base_cents(), 7 * 30_000);
        assert_eq!(r.invested_cents(), 70_000);
    }

    #[test]
    fn stopping_being_a_resident_is_a_taxable_deemed_sale() {
        let mut h = holding("msft", "AUD", &["sam"]);
        h.events = vec![
            ev("b1", "2018-01-01", buy(10, 100_000, 0)),
            ev(
                "c",
                "2020-01-01",
                Detail::CeasedResident {
                    unit_price_micros: 150_000_000,
                    person_ids: vec![],
                },
            ),
            ev("s", "2021-01-01", sell(10, 500_000, 0)),
        ];
        let r = run(&h);
        assert_eq!(r.gains[0].kind, EventKind::CeasedResident);
        assert_eq!(r.gains[0].gain_cents, 50_000);
        assert_eq!(r.gains[0].treatment, Treatment::Discount);
        assert_eq!(r.gains[1].treatment, Treatment::ForeignResident);
        assert_eq!(r.realised_cents, 400_000);
    }

    #[test]
    fn one_joint_owner_can_change_residency_alone() {
        let mut h = holding("msft", "AUD", &["rae", "sam"]);
        h.events = vec![
            ev("b1", "2018-01-01", buy(10, 100_001, 0)),
            ev(
                "r",
                "2021-07-01",
                Detail::BecameResident {
                    unit_price_micros: 300_000_000,
                    person_ids: vec!["sam".into()],
                },
            ),
            ev("s", "2022-01-01", sell(10, 400_000, 0)),
        ];
        let r = run(&h);
        let by = |p: &str| r.gains.iter().find(|g| g.person_id == p).unwrap();
        assert_eq!(by("rae").gain_cents, 200_000 - 50_001);
        assert_eq!(by("rae").treatment, Treatment::Discount);
        assert_eq!(by("sam").gain_cents, 50_000);
        assert_eq!(by("sam").treatment, Treatment::NoDiscount);
    }

    #[test]
    fn a_holding_with_no_value_on_a_residency_date_is_called_out() {
        let mut a = holding("a", "AUD", &["sam"]);
        a.events = vec![
            ev("b", "2018-01-01", buy(1, 100, 0)),
            ev(
                "r",
                "2021-07-01",
                Detail::BecameResident {
                    unit_price_micros: 5_000_000,
                    person_ids: vec![],
                },
            ),
        ];
        let mut b = holding("b", "AUD", &["sam"]);
        b.events = vec![ev("b", "2019-01-01", buy(1, 100, 0))];
        let mut sold = holding("c", "AUD", &["sam"]);
        sold.events = vec![
            ev("b", "2019-01-01", buy(1, 100, 0)),
            ev("s", "2020-01-02", sell(1, 900, 0)),
        ];
        let all = [a, b, sold];
        let t = Timeline::of(&all);
        let run = |h| replay(h, &t, &[], None).unwrap();
        assert!(run(&all[0]).problems.is_empty());
        assert_eq!(run(&all[1]).problems.len(), 1);
        // Sold before: nothing missing, and not taxable either.
        assert!(run(&all[2]).problems.is_empty());
        assert_eq!(run(&all[2]).gains[0].treatment, Treatment::ForeignResident);
        // As at a day before the change there is nothing to report yet.
        let before = replay(&all[1], &t, &[], Some("2021-06-30")).unwrap();
        assert!(before.problems.is_empty());
    }

    #[test]
    fn foreign_trades_convert_at_their_own_days() {
        let rates = [
            ("2024-01-02".to_string(), 500_000),
            ("2025-06-02".to_string(), 800_000),
        ];
        let mut h = holding("aapl", "USD", &["sam"]);
        h.events = vec![
            ev("b", "2024-01-03", buy(10, 100_000, 0)),
            ev("s", "2025-06-03", sell(10, 120_000, 0)),
        ];
        let t = Timeline::default();
        let r = replay(&h, &t, &rates, None).unwrap();
        // US$1,000 cost A$2,000; US$1,200 fetched A$1,500: a loss in AUD.
        assert_eq!(r.gains[0].gain_cents, 150_000 - 200_000);
        assert!(r.problems.is_empty());

        h.events[1].date = "2025-07-03".into();
        assert_eq!(replay(&h, &t, &rates, None).unwrap().problems.len(), 1);
        h.events[1].fx_rate_micros = Some(600_000);
        let r = replay(&h, &t, &rates, None).unwrap();
        assert_eq!(r.gains[0].proceeds_cents, 200_000);
        assert!(r.problems.is_empty());
        h.events[0].date = "2023-01-01".into();
        assert!(replay(&h, &t, &rates, None).unwrap_err().contains("fxRate"));
    }

    #[test]
    fn an_old_or_missing_rate_is_said_when_it_values_a_holding() {
        let mut h = holding("aapl", "USD", &["sam"]);
        let mut bought = ev("b", "2020-01-03", buy(10, 100_000, 0));
        bought.fx_rate_micros = Some(700_000);
        h.events = vec![bought];
        h.price = Some(crate::db::HoldingPrice {
            date: "2025-06-03".into(),
            unit_price_micros: 140_000_000,
        });
        let at = |rates: &[(String, u64)]| {
            position(&h, &Timeline::default(), rates, "2025-06-04").unwrap()
        };
        // Only the purchase's own rate is known: used, and said.
        let p = at(&[]);
        assert_eq!(p.figures.market_value_cents, Some(200_000));
        assert!(p.replay.problems[0].contains("2020-01-03"));
        // An older loaded rate doesn't displace it; a newer one does.
        assert_eq!(
            at(&[("2019-12-30".into(), 500_000)])
                .figures
                .market_value_cents,
            Some(200_000)
        );
        let p = at(&[("2025-05-30".into(), 560_000)]);
        assert_eq!(p.figures.market_value_cents, Some(250_000));
        assert!(p.replay.problems.is_empty());
    }

    #[test]
    fn returned_capital_past_the_cost_base_is_a_gain() {
        let mut h = holding("vgs", "AUD", &["sam"]);
        h.events = vec![
            ev("b", "2020-01-01", buy(10, 10_000, 0)),
            ev(
                "a",
                "2021-06-30",
                Detail::CostBaseAdjustment {
                    amount_cents: 2_000,
                },
            ),
            ev(
                "c",
                "2022-01-01",
                Detail::ReturnOfCapital {
                    amount_cents: 15_000,
                },
            ),
        ];
        let r = run(&h);
        assert_eq!(r.cost_base_cents(), 0);
        assert_eq!(r.gains[0].gain_cents, 3_000);
        assert_eq!(r.gains[0].treatment, Treatment::Discount);
        assert_eq!(r.invested_cents(), 10_000);
        assert_eq!(r.income_cents, 15_000);
    }

    fn gain_row(date: &str, gain: i64, treatment: Treatment) -> GainRow {
        GainRow {
            holding_id: "h".into(),
            event_id: "e".into(),
            kind: EventKind::Sell,
            person_id: "sam".into(),
            date: date.into(),
            acquired: "2000-01-01".into(),
            units: U,
            owner_count: 1,
            proceeds_cents: gain,
            cost_cents: 0,
            gain_cents: gain,
            treatment,
        }
    }

    #[test]
    fn losses_come_off_undiscounted_gains_first_and_carry_forward() {
        let rows = [
            gain_row("2024-08-01", -5_000, Treatment::Loss),
            gain_row("2025-08-01", 1_000, Treatment::NoDiscount),
            gain_row("2025-09-01", 10_000, Treatment::Discount),
            gain_row("2025-10-01", -2_000, Treatment::Loss),
            gain_row("2025-10-01", 99_999, Treatment::ForeignResident),
            gain_row("2027-07-01", 10_000, Treatment::Discount),
        ];
        let rows: Vec<&GainRow> = rows.iter().collect();
        let y = person_year("sam", 2024, &rows, &[]).unwrap();
        assert_eq!(y.net_capital_gain_cents, Some(0));
        assert_eq!(y.losses_carried_forward_cents, Some(5_000));

        // 7,000 of losses: 1,000 off the undiscounted, 6,000 off the rest.
        let y = person_year("sam", 2025, &rows, &[]).unwrap();
        assert_eq!(y.total_gains_cents(), 11_000);
        assert_eq!(y.losses_brought_forward_cents, Some(5_000));
        assert_eq!(y.losses_applied_cents, Some(7_000));
        assert_eq!(y.discount_cents, Some(2_000));
        assert_eq!(y.net_capital_gain_cents, Some(2_000));
        assert_eq!(y.foreign_resident_gains_cents, 99_999);

        // Past the discount: gross gains only, never a guess.
        let y = person_year("sam", 2027, &rows, &[]).unwrap();
        assert_eq!(y.discount_gains_cents, 10_000);
        assert_eq!(y.net_capital_gain_cents, None);
    }

    #[test]
    fn a_joint_tax_year_is_shared_and_can_be_one_persons() {
        let mut h = holding("cba", "AUD", &["rae", "sam"]);
        h.events = vec![
            ev("b", "2023-01-01", buy(10, 100_000, 0)),
            ev(
                "d",
                "2025-09-01",
                Detail::Dividend {
                    amount_cents: 7_000,
                    franked_cents: 7_000,
                    franking_credit_cents: 3_000,
                    tax_withheld_cents: 0,
                },
            ),
            ev("s", "2026-06-30", sell(5, 80_000, 0)),
            ev("s2", "2026-07-01", sell(5, 80_000, 0)),
        ];
        let y = tax_year(std::slice::from_ref(&h), &[], 2025, None).unwrap();
        assert_eq!(y.people.len(), 2);
        for p in &y.people {
            assert_eq!(p.dividends_cents, 3_500);
            assert_eq!(p.franking_credits_cents, 1_500);
            assert_eq!(p.net_capital_gain_cents, Some(7_500));
        }
        assert_eq!(y.gains.len(), 2);
        assert_eq!(y.held.iter().map(|r| r.cost_cents).sum::<i64>(), 50_000);
        let one = tax_year(&[h], &[], 2025, Some("sam")).unwrap();
        assert_eq!(one.people.len(), 1);
        assert_eq!((one.gains.len(), one.held.len()), (1, 1));
    }

    #[test]
    fn annualised_return_waits_a_year() {
        let flows = vec![("2023-01-01".to_string(), -100_000)];
        assert_eq!(annualised_bps(&flows, 121_000, "2023-06-01"), None);
        let a = annualised_bps(&flows, 121_000, "2024-12-31").unwrap();
        assert!((998..=1_002).contains(&a), "{a}");
    }

    #[test]
    fn an_entry_takes_only_what_its_kind_uses() {
        let f = holding("a", "AUD", &["sam"]).fields;
        let base = EventInput {
            kind: Some(EventKind::Buy),
            date: "2025-01-01".into(),
            units: Some("10".into()),
            unit_price: Some("12.345".into()),
            fees_cents: Some(995),
            ..Default::default()
        };
        let build = |i: &EventInput| build_event(i, &f, "2026-01-01");
        assert_eq!(build(&base).unwrap().1, buy(10, 12_345, 995));
        let refused = |change: &dyn Fn(&mut EventInput)| {
            let mut i = base.clone();
            change(&mut i);
            assert!(build(&i).is_err(), "{i:?}");
        };
        refused(&|i| i.amount_cents = Some(1));
        refused(&|i| i.unit_price = None);
        refused(&|i| i.new_units = Some(2));
        refused(&|i| i.fx_rate = Some("0.65".into()));
        refused(&|i| i.date = "2026-01-02".into());
        refused(&|i| i.date = "1985-09-19".into());
        refused(&|i| i.kind = Some(EventKind::Dividend));
        refused(&|i| {
            i.kind = Some(EventKind::Sell);
            i.parcels = vec![("b".into(), "9".into())];
        });
        let mut r = EventInput {
            kind: Some(EventKind::BecameResident),
            date: "2025-01-01".into(),
            unit_price: Some("5".into()),
            person_ids: vec!["stranger".into()],
            ..Default::default()
        };
        assert!(build(&r).is_err());
        r.person_ids = vec!["sam".into()];
        assert!(build(&r).is_ok());
    }

    #[test]
    fn events_round_trip_as_json() {
        let mut e = ev("s", "2025-01-01", sell(1, 2, 3));
        e.fx_rate_micros = Some(650_000);
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            !json.contains("null") && !json.contains("parcels"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<HoldingEvent>(&json).unwrap(), e);
    }
}
