//! A household's investments for one financial year as an `.xlsx` for its
//! accountant: a Summary with a column per person, and the itemised sheets
//! behind it. Pure, like [`crate::finance::workbook`], whose table writer and
//! formats it shares; the figures come from
//! [`portfolio::tax_year`](super::portfolio::tax_year).
//!
//! The Summary is **live formulas** over the Capital gains and Dividends
//! sheets (each with its value cached), so the accountant can trace or
//! correct a figure. They repeat `portfolio::person_year`'s arithmetic: a
//! change to one is a change to both.

use std::collections::HashMap;

use rust_xlsxwriter::{Workbook, Worksheet, XlsxError};

use super::portfolio::{self, EventKind, PersonYear, TaxYear, Treatment};
use crate::db::{HoldingEventDetail as Detail, HouseholdHolding};
use crate::finance::tax_year::FinancialYear;
use crate::finance::workbook::{Cell, Formats, Table, Written, money_formula, text, write_table};

/// What the rows' ids are called.
pub struct Names<'a> {
    pub people: HashMap<&'a str, &'a str>,
    pub holdings: HashMap<&'a str, &'a HouseholdHolding>,
}

impl Names<'_> {
    fn person(&self, id: &str) -> String {
        self.people.get(id).copied().unwrap_or(id).to_string()
    }
    fn symbol(&self, id: &str) -> String {
        self.holdings
            .get(id)
            .map_or(id, |h| h.fields.symbol.as_str())
            .to_string()
    }
    fn name(&self, id: &str) -> String {
        self.holdings
            .get(id)
            .map_or("", |h| h.fields.name.as_str())
            .to_string()
    }
    fn owners(&self, id: &str) -> String {
        let Some(h) = self.holdings.get(id) else {
            return String::new();
        };
        let mut names: Vec<String> = h
            .fields
            .owner_person_ids
            .iter()
            .map(|p| self.person(p))
            .collect();
        names.sort();
        names.join(" & ")
    }
}

pub fn filename(year: i32) -> String {
    format!("Investments-FY{year}-{:02}.xlsx", (year + 1) % 100)
}

/// An owner's equal share of a holding: `100%`, `1/2`.
fn share(owner_count: usize) -> String {
    if owner_count == 1 {
        "100%".into()
    } else {
        format!("1/{owner_count}")
    }
}

/// The Capital gains sheet's treatment column; the Summary sums by it.
fn treatment_label(t: Treatment) -> &'static str {
    match t {
        Treatment::Discount => "Gain, held 12 months",
        Treatment::NoDiscount => "Gain, held under 12 months",
        Treatment::Loss => "Loss",
        Treatment::ForeignResident => "Foreign resident, not counted",
    }
}

const ASSESSABLE: &str = "Yes";

/// Columns of the two sheets the Summary reads.
const GAIN_PERSON: usize = 0;
const GAIN_TREATMENT: usize = 10;
const GAIN_AMOUNT: usize = 11;
const DIV_PERSON: usize = 0;
const DIV_AMOUNT: usize = 4;
const DIV_FRANKED: usize = 5;
const DIV_UNFRANKED: usize = 6;
const DIV_CREDIT: usize = 7;
const DIV_WITHHELD: usize = 8;
const DIV_COUNTED: usize = 9;

/// Render the workbook. Every amount in it is AUD except where a column
/// names another currency.
pub fn render(report: &TaxYear, names: &Names<'_>) -> Result<Vec<u8>, XlsxError> {
    let f = Formats::new();
    let mut wb = Workbook::new();
    // First in tab order, written last.
    wb.add_worksheet().set_name("Summary")?;

    let gains = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Capital gains",
            columns: vec![
                ("Person", 20.0),
                ("Symbol", 11.0),
                ("Name", 28.0),
                ("Event", 26.0),
                ("Acquired", 12.0),
                ("Disposed", 12.0),
                ("Units (whole holding)", 13.0),
                ("Person's share", 9.0),
                ("Proceeds after brokerage (AUD)", 15.0),
                ("Cost base (AUD)", 14.0),
                ("Treatment", 28.0),
                ("Gain or loss (AUD)", 14.0),
            ],
            rows: report
                .gains
                .iter()
                .map(|g| {
                    vec![
                        text(names.person(&g.person_id)),
                        text(names.symbol(&g.holding_id)),
                        text(names.name(&g.holding_id)),
                        text(g.kind.label()),
                        text(&g.acquired),
                        text(&g.date),
                        Cell::Units(g.units),
                        text(share(g.owner_count)),
                        Cell::Money(g.proceeds_cents),
                        Cell::Money(g.cost_cents),
                        text(treatment_label(g.treatment)),
                        Cell::Money(g.gain_cents),
                    ]
                })
                .collect(),
            totals: vec![],
        },
    )?;

    let dividends = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Dividends",
            columns: vec![
                ("Person", 20.0),
                ("Symbol", 11.0),
                ("Name", 28.0),
                ("Paid", 12.0),
                ("Dividend (AUD)", 14.0),
                ("Franked", 13.0),
                ("Unfranked", 13.0),
                ("Franking credit", 13.0),
                ("Tax withheld", 13.0),
                ("Counted (resident)", 11.0),
                ("Paid in", 9.0),
            ],
            rows: report
                .dividends
                .iter()
                .map(|d| {
                    vec![
                        text(names.person(&d.person_id)),
                        text(names.symbol(&d.holding_id)),
                        text(names.name(&d.holding_id)),
                        text(&d.date),
                        Cell::Money(d.amount_cents),
                        Cell::Money(d.franked_cents),
                        Cell::Money(d.amount_cents - d.franked_cents),
                        Cell::Money(d.franking_credit_cents),
                        Cell::Money(d.tax_withheld_cents),
                        text(if d.resident { ASSESSABLE } else { "No" }),
                        text(
                            names
                                .holdings
                                .get(d.holding_id.as_str())
                                .map_or("", |h| h.fields.currency.as_str()),
                        ),
                    ]
                })
                .collect(),
            totals: vec![],
        },
    )?;

    write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Holdings at 30 June",
            columns: vec![
                ("Person", 20.0),
                ("Symbol", 11.0),
                ("Name", 28.0),
                ("Bought", 12.0),
                ("Acquired for CGT", 12.0),
                ("Units (whole holding)", 13.0),
                ("Person's share", 9.0),
                ("Cost base (AUD)", 14.0),
            ],
            rows: report
                .held
                .iter()
                .map(|r| {
                    vec![
                        text(names.person(&r.person_id)),
                        text(names.symbol(&r.holding_id)),
                        text(names.name(&r.holding_id)),
                        text(&r.bought),
                        text(&r.acquired),
                        Cell::Units(r.units),
                        text(share(r.owner_count)),
                        Cell::Money(r.cost_cents),
                    ]
                })
                .collect(),
            totals: vec![7],
        },
    )?;

    write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Transactions",
            columns: vec![
                ("Date", 12.0),
                ("Owners", 24.0),
                ("Symbol", 11.0),
                ("Event", 30.0),
                ("Units", 13.0),
                ("Price per unit", 13.0),
                ("Amount", 14.0),
                ("Brokerage", 11.0),
                ("Currency", 9.0),
                ("Rate given (per 1 AUD)", 12.0),
                ("Note", 40.0),
            ],
            rows: report
                .events
                .iter()
                .map(|(holding, e)| {
                    let blank = || text("");
                    let (units, price, amount, fees) = match &e.detail {
                        Detail::Buy {
                            units,
                            amount_cents,
                            fees_cents,
                        }
                        | Detail::Sell {
                            units,
                            amount_cents,
                            fees_cents,
                            ..
                        } => (
                            Cell::Units(*units),
                            blank(),
                            Cell::Money(*amount_cents),
                            Cell::Money(*fees_cents),
                        ),
                        Detail::Split {
                            new_units,
                            old_units,
                            ..
                        } => (
                            text(format!("{new_units} for {old_units}")),
                            blank(),
                            blank(),
                            blank(),
                        ),
                        Detail::BecameResident {
                            unit_price_micros, ..
                        }
                        | Detail::CeasedResident {
                            unit_price_micros, ..
                        } => (
                            blank(),
                            text(portfolio::format_price(*unit_price_micros)),
                            blank(),
                            blank(),
                        ),
                        Detail::ReturnOfCapital { amount_cents }
                        | Detail::CostBaseAdjustment { amount_cents }
                        | Detail::Dividend { amount_cents, .. } => {
                            (blank(), blank(), Cell::Money(*amount_cents), blank())
                        }
                    };
                    vec![
                        text(&e.date),
                        text(names.owners(holding)),
                        text(names.symbol(holding)),
                        text(EventKind::of(&e.detail).label()),
                        units,
                        price,
                        amount,
                        fees,
                        text(
                            names
                                .holdings
                                .get(holding.as_str())
                                .map_or("", |h| h.fields.currency.as_str()),
                        ),
                        text(
                            e.fx_rate_micros
                                .map(|r| portfolio::format_price(r as i64))
                                .unwrap_or_default(),
                        ),
                        text(e.note.clone().unwrap_or_default()),
                    ]
                })
                .collect(),
            totals: vec![],
        },
    )?;

    write_notes(&mut wb, &f, report, names)?;
    write_summary(
        wb.worksheet_from_name("Summary")?,
        &f,
        report,
        names,
        &gains,
        &dividends,
    )?;
    wb.save_to_buffer()
}

/// The row (1-based) people's names are on.
const HEADER_ROW: u32 = 4;

fn write_summary(
    ws: &mut Worksheet,
    f: &Formats,
    report: &TaxYear,
    names: &Names<'_>,
    gains: &Written,
    dividends: &Written,
) -> Result<(), XlsxError> {
    ws.set_column_width(0, 56.0)?;
    let year = FinancialYear(report.year);
    ws.write_string_with_format(0, 0, format!("Investments, FY {}", year.label()), &f.title)?;
    ws.write_string(
        1,
        0,
        format!(
            "1 July {} – 30 June {}, in AUD",
            report.year,
            report.year + 1
        ),
    )?;
    ws.write_string_with_format(HEADER_ROW - 1, 0, "", &f.header)?;

    // `SUMIFS` over `sheet` for the person named at the top of the column.
    let sum =
        |sheet: &Written, amount: usize, person: usize, by: usize, value: &str, col: &str| match (
            sheet.range(amount),
            sheet.range(person),
            sheet.range(by),
        ) {
            (Some(a), Some(p), Some(b)) => {
                format!("SUMIFS({a},{p},{col}${HEADER_ROW},{b},\"{value}\")")
            }
            _ => "0".to_string(),
        };
    let gain = |t: Treatment, col: &str| {
        sum(
            gains,
            GAIN_AMOUNT,
            GAIN_PERSON,
            GAIN_TREATMENT,
            treatment_label(t),
            col,
        )
    };
    let dividend =
        |amount: usize, col: &str| sum(dividends, amount, DIV_PERSON, DIV_COUNTED, ASSESSABLE, col);

    type FormulaFor<'a> = Box<dyn Fn(&str) -> String + 'a>;
    type ValueOf = fn(&PersonYear) -> Option<i64>;
    /// Label, formula given the column letter, cached value, bold, note.
    type Line<'a> = (&'static str, FormulaFor<'a>, ValueOf, bool);
    // Rows are 1-based; the first line lands on row 6, under its heading.
    let lines: Vec<Line> = vec![
        (
            "Gains on holdings held 12 months or more",
            Box::new(|c| gain(Treatment::Discount, c)),
            |p| Some(p.discount_gains_cents),
            false,
        ),
        (
            "Other gains",
            Box::new(|c| gain(Treatment::NoDiscount, c)),
            |p| Some(p.other_gains_cents),
            false,
        ),
        (
            "Total current year capital gains (18H)",
            Box::new(|c| format!("{c}6+{c}7")),
            |p| Some(p.total_gains_cents()),
            true,
        ),
        (
            "Losses this year",
            Box::new(|c| format!("-{}", gain(Treatment::Loss, c))),
            |p| Some(p.losses_cents),
            false,
        ),
        (
            "Losses brought forward (recorded in Toolbox)",
            Box::new(|_| String::new()),
            |p| p.losses_brought_forward_cents,
            false,
        ),
        (
            "Losses applied",
            Box::new(|c| format!("MIN({c}9+{c}10,{c}8)")),
            |p| p.losses_applied_cents,
            false,
        ),
        (
            "CGT discount (50%)",
            Box::new(|c| format!("ROUNDDOWN(ROUND({c}6-MAX(0,{c}11-{c}7),2)/2,2)")),
            |p| p.discount_cents,
            false,
        ),
        (
            "Net capital gain (18A)",
            Box::new(|c| format!("{c}8-{c}11-{c}12")),
            |p| p.net_capital_gain_cents,
            true,
        ),
        (
            "Net capital losses carried forward (18V)",
            Box::new(|c| format!("{c}9+{c}10-{c}11")),
            |p| p.losses_carried_forward_cents,
            true,
        ),
    ];
    let dividend_lines: Vec<Line> = vec![
        (
            "Dividends, before tax withheld",
            Box::new(|c| dividend(DIV_AMOUNT, c)),
            |p| Some(p.dividends_cents),
            true,
        ),
        (
            "Franked amount",
            Box::new(|c| dividend(DIV_FRANKED, c)),
            |p| Some(p.franked_cents),
            false,
        ),
        (
            "Unfranked amount",
            Box::new(|c| dividend(DIV_UNFRANKED, c)),
            |p| Some(p.unfranked_cents),
            false,
        ),
        (
            "Franking credits",
            Box::new(|c| dividend(DIV_CREDIT, c)),
            |p| Some(p.franking_credits_cents),
            false,
        ),
        (
            "Tax withheld (foreign tax, or no TFN given)",
            Box::new(|c| dividend(DIV_WITHHELD, c)),
            |p| Some(p.tax_withheld_cents),
            false,
        ),
    ];

    let mut row = HEADER_ROW;
    for (heading, lines) in [("Capital gains", lines), ("Dividends", dividend_lines)] {
        ws.write_string_with_format(row, 0, heading, &f.heading)?;
        row += 1;
        for (label, formula, value, bold) in lines {
            let (label_format, money) = if bold {
                (&f.total_label, &f.money_bold)
            } else {
                (&f.wrap, &f.money)
            };
            ws.write_string_with_format(row, 0, label, label_format)?;
            for (i, p) in report.people.iter().enumerate() {
                let col = i as u16 + 1;
                let Some(cents) = value(p) else {
                    ws.write_string_with_format(row, col, "See Notes", &f.muted)?;
                    continue;
                };
                // Households have a handful of people: one letter is plenty.
                let letter = char::from(b'A' + (col % 26) as u8).to_string();
                match formula(&letter) {
                    s if s.is_empty() => {
                        ws.write_number_with_format(row, col, cents as f64 / 100.0, money)?
                    }
                    s => ws.write_formula_with_format(
                        row,
                        col,
                        money_formula(format!("={s}"), cents),
                        money,
                    )?,
                };
            }
            row += 1;
        }
        row += 1;
    }
    for (i, p) in report.people.iter().enumerate() {
        let col = i as u16 + 1;
        ws.set_column_width(col, 20.0)?;
        ws.write_string_with_format(HEADER_ROW - 1, col, names.person(&p.person_id), &f.header)?;
    }
    ws.write_string_with_format(
        row,
        0,
        "Prepared from Toolbox records as a guide for your accountant — not tax advice. See Notes.",
        &f.muted,
    )?;
    Ok(())
}

fn write_notes(
    wb: &mut Workbook,
    f: &Formats,
    report: &TaxYear,
    names: &Names<'_>,
) -> Result<(), XlsxError> {
    let ws = wb.add_worksheet();
    ws.set_name("Notes")?;
    ws.set_column_width(0, 110.0)?;
    let problems: Vec<String> = if report.problems.is_empty() {
        vec!["Nothing found.".into()]
    } else {
        report
            .problems
            .iter()
            .map(|(h, m)| match h {
                Some(h) => format!("{} ({}): {m}", names.symbol(h), names.owners(h)),
                None => m.clone(),
            })
            .collect()
    };
    let fixed = |lines: &[&str]| lines.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    let sections = [
        ("To check in these records", problems),
        (
            "How the figures are worked out",
            fixed(&[
                "Each purchase is its own parcel. A sale uses the parcels the owner named, otherwise the oldest first.",
                "Joint holdings are owned in equal shares, and each owner's share is listed separately.",
                "Cost base and proceeds include brokerage. A foreign amount is converted at the Reserve Bank's rate for the day of that trade, or the last one before it, unless a rate was given.",
                "The 12 months for the discount count neither the day of acquisition nor the day of sale.",
                "Losses are taken first from gains that get no discount, then from the others before they are halved.",
                "On becoming an Australian tax resident, a person is taken to have acquired each holding that day at its market value.",
                "On stopping being one, a person is taken to have sold each holding that day at its market value. If they chose to disregard that gain instead, these figures don't apply.",
                "Gains made and dividends paid while a foreign resident are listed but not counted: the shares are assumed not to be taxable Australian property.",
            ]),
        ),
        (
            "Not covered — check separately",
            fixed(&[
                "Gains, losses and carried-forward losses from anything not recorded in Toolbox (property, managed funds, earlier years).",
                "Trust and ETF distributions: use the fund's annual tax (AMMA) statement for their components and cost base changes.",
                "Employee share scheme income: the discount taxed when shares vest isn't shown; a vested parcel's cost should be its market value then.",
                "Temporary residents, and the indexation method for holdings bought before 21 September 1999.",
            ]),
        ),
    ];
    let mut r: u32 = 0;
    ws.write_string_with_format(r, 0, "Notes", &f.title)?;
    r += 2;
    for (heading, lines) in sections {
        ws.write_string_with_format(r, 0, heading, &f.heading)?;
        r += 1;
        for line in lines {
            ws.write_string_with_format(r, 0, format!("• {line}"), &f.wrap)?;
            r += 1;
        }
        r += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{HoldingEvent, HouseholdHoldingFields};

    fn event(id: &str, date: &str, detail: Detail) -> HoldingEvent {
        HoldingEvent {
            id: id.into(),
            date: date.into(),
            detail,
            fx_rate_micros: None,
            note: Some("=1+1".into()),
            created_by_user_id: None,
            created_at: 0,
        }
    }

    fn holding(events: Vec<HoldingEvent>) -> HouseholdHolding {
        HouseholdHolding {
            id: "h".into(),
            instance_id: "i".into(),
            fields: HouseholdHoldingFields {
                symbol: "VAS.AX".into(),
                name: "Vanguard".into(),
                currency: "AUD".into(),
                owner_person_ids: vec!["p1".into(), "p2".into()],
                account_id: None,
                notes: None,
            },
            events,
            price: None,
            version: 1,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn trade(sale: bool, units: i64, amount_cents: i64) -> Detail {
        let units = units * portfolio::UNIT_SCALE;
        if sale {
            Detail::Sell {
                units,
                amount_cents,
                fees_cents: 0,
                parcels: vec![],
            }
        } else {
            Detail::Buy {
                units,
                amount_cents,
                fees_cents: 0,
            }
        }
    }

    #[test]
    fn renders_busy_empty_and_post_reform_years() {
        let h = holding(vec![
            event("b1", "2020-01-01", trade(false, 100, 1_000_000)),
            event("s0", "2024-08-01", trade(true, 10, 60_000)),
            event("b2", "2025-06-01", trade(false, 100, 2_000_000)),
            event("s1", "2025-09-01", trade(true, 100, 3_000_005)),
            event("s2", "2025-10-01", trade(true, 10, 150_000)),
            event(
                "d",
                "2025-10-02",
                Detail::Dividend {
                    amount_cents: 14_001,
                    franked_cents: 7_000,
                    franking_credit_cents: 3_000,
                    tax_withheld_cents: 100,
                },
            ),
        ]);
        let names = Names {
            people: HashMap::from([("p1", "Sam"), ("p2", "Rae")]),
            holdings: HashMap::from([("h", &h)]),
        };
        for year in [2010, 2025, 2030] {
            let report = portfolio::tax_year(std::slice::from_ref(&h), &[], year, None).unwrap();
            let bytes = render(&report, &names).unwrap();
            assert_eq!(&bytes[..2], b"PK");
            if let Ok(dir) = std::env::var("WORKBOOK_DUMP_DIR") {
                std::fs::write(format!("{dir}/{}", filename(year)), bytes).unwrap();
            }
        }
    }
}
