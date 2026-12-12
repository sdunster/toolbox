//! The tax-year workbook: a [`TaxYearReport`] as an `.xlsx` file for a sole
//! trader's accountant — a Summary sheet laid out by the lines of the ATO's
//! Business and professional items schedule, the itemised sheets behind it,
//! and notes on what Toolbox doesn't hold. Pure: bytes out, no I/O, like
//! [`crate::finance::pdf`].
//!
//! The Summary's figures are **live formulas** over the itemised sheets
//! (`SUMIFS` on the Expenses sheet's tax-label column, `SUM` over a column
//! range), so the accountant can trace every total to its rows, each with
//! its value cached so a viewer that doesn't recalculate still shows it.
//! Ranges are explicit (`$L$2:$L$9`), never whole columns, so a sheet's own
//! total row is never counted twice.

use rust_xlsxwriter::{Format, FormatBorder, Formula, Workbook, Worksheet, XlsxError};

use crate::db;
use crate::finance::report::Basis;
use crate::finance::tax_year::TaxYearReport;
use crate::finance::vehicle;

/// The download's filename: `Tax-Workbook-FY2025-26.xlsx`.
pub fn filename(report: &TaxYearReport) -> String {
    let y = report.year.0;
    format!("Tax-Workbook-FY{y}-{:02}.xlsx", (y + 1) % 100)
}

pub(crate) enum Cell {
    Text(String),
    Money(i64),
    Int(i64),
    Km(i64),
    /// Hundred-millionths of a share (`household::portfolio::UNIT_SCALE`).
    Units(i64),
}

pub(crate) fn text(s: impl Into<String>) -> Cell {
    Cell::Text(s.into())
}

pub(crate) struct Formats {
    pub(crate) title: Format,
    pub(crate) heading: Format,
    pub(crate) header: Format,
    pub(crate) money: Format,
    pub(crate) money_bold: Format,
    pub(crate) total_label: Format,
    pub(crate) km: Format,
    pub(crate) wrap: Format,
    pub(crate) muted: Format,
}

impl Formats {
    pub(crate) fn new() -> Self {
        let money = "#,##0.00;-#,##0.00";
        Self {
            title: Format::new().set_bold().set_font_size(14),
            heading: Format::new().set_bold().set_font_size(12),
            header: Format::new()
                .set_bold()
                .set_background_color(0xE8EEF4)
                .set_text_wrap(),
            money: Format::new().set_num_format(money),
            money_bold: Format::new()
                .set_num_format(money)
                .set_bold()
                .set_border_top(FormatBorder::Thin),
            total_label: Format::new().set_bold().set_border_top(FormatBorder::Thin),
            km: Format::new().set_num_format("#,##0.0"),
            wrap: Format::new().set_text_wrap(),
            muted: Format::new().set_italic().set_font_color(0x666666),
        }
    }
}

/// `0` → `A`, `25` → `Z`, `26` → `AA`.
fn col_name(mut col: u16) -> String {
    let mut out = Vec::new();
    loop {
        out.push(b'A' + (col % 26) as u8);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn dollars(cents: i64) -> f64 {
    cents as f64 / 100.0
}

/// A formula with its value cached as `cents`.
pub(crate) fn money_formula(formula: String, cents: i64) -> Formula {
    Formula::new(formula).set_result(format!("{:.2}", dollars(cents)))
}

/// An itemised sheet: a header row, one row per item, and a total row under
/// each money column named in `totals`.
pub(crate) struct Table {
    pub(crate) sheet: &'static str,
    pub(crate) columns: Vec<(&'static str, f64)>,
    pub(crate) rows: Vec<Vec<Cell>>,
    pub(crate) totals: Vec<usize>,
}

/// Where a written table's data lives, for formulas on other sheets.
pub(crate) struct Written {
    sheet: &'static str,
    rows: usize,
}

impl Written {
    /// `'Sheet'!$C$2:$C$9`, or `None` for a table with no rows.
    pub(crate) fn range(&self, col: usize) -> Option<String> {
        (self.rows > 0).then(|| {
            let c = col_name(col as u16);
            format!("'{}'!${c}$2:${c}${}", self.sheet, self.rows + 1)
        })
    }
    /// `SUM(range)`, or a plain `0` for an empty table.
    fn sum(&self, col: usize) -> String {
        self.range(col)
            .map(|r| format!("SUM({r})"))
            .unwrap_or_else(|| "0".to_string())
    }
}

pub(crate) fn write_table(
    wb: &mut Workbook,
    f: &Formats,
    table: Table,
) -> Result<Written, XlsxError> {
    let ws = wb.add_worksheet();
    ws.set_name(table.sheet)?;
    for (c, (name, width)) in table.columns.iter().enumerate() {
        let c = c as u16;
        ws.set_column_width(c, *width)?;
        ws.write_string_with_format(0, c, *name, &f.header)?;
    }
    ws.set_freeze_panes(1, 0)?;
    for (r, row) in table.rows.iter().enumerate() {
        let r = r as u32 + 1;
        for (c, cell) in row.iter().enumerate() {
            let c = c as u16;
            match cell {
                Cell::Text(s) if !s.is_empty() => {
                    ws.write_string(r, c, s)?;
                }
                Cell::Text(_) => {}
                Cell::Money(cents) => {
                    ws.write_number_with_format(r, c, dollars(*cents), &f.money)?;
                }
                Cell::Int(n) => {
                    ws.write_number(r, c, *n as f64)?;
                }
                Cell::Km(tenths) => {
                    ws.write_number_with_format(r, c, *tenths as f64 / 10.0, &f.km)?;
                }
                Cell::Units(n) => {
                    ws.write_number(r, c, *n as f64 / 1e8)?;
                }
            }
        }
    }
    let n = table.rows.len();
    if n == 0 {
        ws.write_string_with_format(1, 0, "None in this financial year.", &f.muted)?;
    } else if !table.totals.is_empty() {
        let r = n as u32 + 1;
        ws.write_string_with_format(r, 0, "Total", &f.total_label)?;
        for &c in &table.totals {
            let total: i64 = table
                .rows
                .iter()
                .map(|row| match row.get(c) {
                    Some(Cell::Money(v)) => *v,
                    _ => 0,
                })
                .sum();
            let col = col_name(c as u16);
            ws.write_formula_with_format(
                r,
                c as u16,
                money_formula(format!("=SUM({col}2:{col}{})", n + 1), total),
                &f.money_bold,
            )?;
        }
    }
    if n > 0 {
        ws.autofilter(0, 0, n as u32, table.columns.len() as u16 - 1)?;
    }
    Ok(Written {
        sheet: table.sheet,
        rows: n,
    })
}

/// Render the workbook.
pub fn render(report: &TaxYearReport) -> Result<Vec<u8>, XlsxError> {
    let f = Formats::new();
    let mut wb = Workbook::new();
    // The Summary goes first but is written last, once the sheets it
    // refers to exist — `add_worksheet` order is tab order, so reserve it.
    wb.add_worksheet().set_name("Summary")?;

    let brand_col = |b: &Option<String>| text(b.clone().unwrap_or_default());
    let with_brand = |mut cols: Vec<(&'static str, f64)>, at: usize| {
        if report.has_brands {
            cols.insert(at, ("Brand", 18.0));
        }
        cols
    };
    let brand_cells = |mut cells: Vec<Cell>, at: usize, brand: &Option<String>| {
        if report.has_brands {
            cells.insert(at, brand_col(brand));
        }
        cells
    };
    // Column indexes after an optional brand column at `at`.
    let shift = |col: usize, at: usize| {
        if report.has_brands && col >= at {
            col + 1
        } else {
            col
        }
    };

    // ── Sales ────────────────────────────────────────────────────────────
    let sales = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Sales",
            columns: with_brand(
                vec![
                    ("Invoice", 10.0),
                    ("Issue date", 12.0),
                    ("Client", 28.0),
                    ("Project", 28.0),
                    ("Amount excl. GST", 14.0),
                    ("GST", 11.0),
                    ("Total", 13.0),
                    ("Credited by 30 June", 13.0),
                    ("Paid by 30 June", 13.0),
                    ("Owed at 30 June", 13.0),
                ],
                4,
            ),
            rows: report
                .sales
                .iter()
                .map(|s| {
                    brand_cells(
                        vec![
                            text(&s.number),
                            text(&s.issue_date),
                            text(&s.client),
                            text(&s.project),
                            Cell::Money(s.ex_gst_cents),
                            Cell::Money(s.gst_cents),
                            Cell::Money(s.total_cents),
                            Cell::Money(s.credited_cents),
                            Cell::Money(s.paid_cents),
                            Cell::Money(s.balance_cents),
                        ],
                        4,
                        &s.brand,
                    )
                })
                .collect(),
            totals: [4, 5, 6, 7, 8, 9].map(|c| shift(c, 4)).to_vec(),
        },
    )?;
    let sales_ex_gst = shift(4, 4);

    // ── Payments received ────────────────────────────────────────────────
    let payments = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Payments received",
            columns: vec![
                ("Date received", 12.0),
                ("Invoice", 10.0),
                ("Client", 28.0),
                ("Project", 28.0),
                ("Amount received", 14.0),
                ("GST share", 11.0),
                ("Amount excl. GST", 14.0),
            ],
            rows: report
                .payments
                .iter()
                .map(|p| {
                    vec![
                        text(&p.date),
                        text(&p.invoice),
                        text(&p.client),
                        text(&p.project),
                        Cell::Money(p.amount_cents),
                        Cell::Money(p.gst_cents),
                        Cell::Money(p.ex_gst_cents),
                    ]
                })
                .collect(),
            totals: vec![4, 5, 6],
        },
    )?;

    // ── Credit notes ─────────────────────────────────────────────────────
    let notes = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Credit notes",
            columns: vec![
                ("Credit note", 11.0),
                ("Issue date", 12.0),
                ("Invoice", 10.0),
                ("Client", 28.0),
                ("Reason", 36.0),
                ("Amount excl. GST", 14.0),
                ("GST", 11.0),
                ("Total", 13.0),
            ],
            rows: report
                .credit_notes
                .iter()
                .map(|n| {
                    vec![
                        text(&n.number),
                        text(&n.issue_date),
                        text(&n.invoice),
                        text(&n.client),
                        text(&n.reason),
                        Cell::Money(n.ex_gst_cents),
                        Cell::Money(n.gst_cents),
                        Cell::Money(n.total_cents),
                    ]
                })
                .collect(),
            totals: vec![5, 6, 7],
        },
    )?;

    // ── Debtors at 30 June ───────────────────────────────────────────────
    let debtors = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Debtors at 30 June",
            columns: vec![
                ("Invoice", 10.0),
                ("Issue date", 12.0),
                ("Due date", 12.0),
                ("Client", 28.0),
                ("Invoice total", 13.0),
                ("Owed at 30 June", 14.0),
            ],
            rows: report
                .debtors
                .iter()
                .map(|d| {
                    vec![
                        text(&d.invoice),
                        text(&d.issue_date),
                        text(&d.due_date),
                        text(&d.client),
                        Cell::Money(d.total_cents),
                        Cell::Money(d.balance_cents),
                    ]
                })
                .collect(),
            totals: vec![4, 5],
        },
    )?;

    // ── Expenses ─────────────────────────────────────────────────────────
    let expenses = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Expenses",
            columns: with_brand(
                vec![
                    ("Date", 12.0),
                    ("Tax return label", 30.0),
                    ("Category", 24.0),
                    ("Supplier", 24.0),
                    ("Description", 36.0),
                    ("Project", 22.0),
                    ("Amount paid", 13.0),
                    ("GST in it", 11.0),
                    ("Business use %", 10.0),
                    ("GST claimed back", 12.0),
                    ("Deductible", 13.0),
                    ("Receipts", 9.0),
                    ("Re-billed", 9.0),
                ],
                6,
            ),
            rows: report
                .expenses
                .iter()
                .map(|e| {
                    brand_cells(
                        vec![
                            text(&e.date),
                            text(e.tax_label.label()),
                            text(e.category),
                            text(&e.supplier),
                            text(&e.description),
                            text(&e.project),
                            Cell::Money(e.amount_cents),
                            Cell::Money(e.gst_cents),
                            Cell::Int(i64::from(e.business_use_percent)),
                            Cell::Money(e.gst_claimed_cents),
                            Cell::Money(e.deductible_cents),
                            Cell::Int(e.receipts as i64),
                            text(if e.rebilled { "Yes" } else { "" }),
                        ],
                        6,
                        &e.brand,
                    )
                })
                .collect(),
            totals: [6, 7, 9, 10].map(|c| shift(c, 6)).to_vec(),
        },
    )?;
    let (expense_label_col, expense_deductible_col) = (1, shift(10, 6));

    // ── Assets ───────────────────────────────────────────────────────────
    let assets = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Assets",
            columns: with_brand(
                vec![
                    ("Date bought", 12.0),
                    ("Category", 24.0),
                    ("Supplier", 24.0),
                    ("Description", 36.0),
                    ("Project", 22.0),
                    ("Amount paid", 13.0),
                    ("GST in it", 11.0),
                    ("Business use %", 10.0),
                    ("GST claimed back", 12.0),
                    ("Business cost", 13.0),
                    ("Receipts", 9.0),
                ],
                5,
            ),
            rows: report
                .assets
                .iter()
                .map(|a| {
                    brand_cells(
                        vec![
                            text(&a.date),
                            text(a.category),
                            text(&a.supplier),
                            text(&a.description),
                            text(&a.project),
                            Cell::Money(a.amount_cents),
                            Cell::Money(a.gst_cents),
                            Cell::Int(i64::from(a.business_use_percent)),
                            Cell::Money(a.gst_claimed_cents),
                            Cell::Money(a.cost_cents),
                            Cell::Int(a.receipts as i64),
                        ],
                        5,
                        &a.brand,
                    )
                })
                .collect(),
            totals: [5, 6, 8, 9].map(|c| shift(c, 5)).to_vec(),
        },
    )?;
    let asset_cost_col = shift(9, 5);

    // ── Vehicle km ───────────────────────────────────────────────────────
    let trips = write_table(
        &mut wb,
        &f,
        Table {
            sheet: "Vehicle km",
            columns: vec![
                ("Date", 12.0),
                ("Business purpose", 40.0),
                ("Project", 22.0),
                ("Distance (km)", 12.0),
                ("Rate (c/km)", 10.0),
                ("Claim", 12.0),
            ],
            rows: report
                .trips
                .iter()
                .map(|t| {
                    vec![
                        text(&t.date),
                        text(&t.purpose),
                        text(&t.project),
                        Cell::Km(t.distance_tenths_km),
                        Cell::Int(t.rate_cents_per_km),
                        Cell::Money(t.amount_cents),
                    ]
                })
                .collect(),
            totals: vec![5],
        },
    )?;
    if trips.rows > 0 {
        // The km total isn't money, so `write_table` leaves it out.
        let ws = wb.worksheet_from_name("Vehicle km")?;
        let r = trips.rows as u32 + 1;
        ws.write_formula_with_format(
            r,
            3,
            Formula::new(format!("=SUM(D2:D{r})"))
                .set_result(vehicle::format_distance_km(report.total_trip_tenths_km)),
            &f.total_label,
        )?;
    }

    write_notes(&mut wb, &f, report)?;

    // ── Summary ──────────────────────────────────────────────────────────
    let ws = wb.worksheet_from_name("Summary")?;
    write_summary(
        ws,
        &f,
        report,
        &SummaryRefs {
            income: match report.basis {
                Basis::Cash => format!("={}", payments.sum(6)),
                Basis::Accrual => {
                    format!("={}-{}", sales.sum(sales_ex_gst), notes.sum(5))
                }
            },
            label_range: expenses.range(expense_label_col),
            deductible_range: expenses.range(expense_deductible_col),
            assets: format!("={}", assets.sum(asset_cost_col)),
            debtors: format!("={}", debtors.sum(5)),
        },
    )?;
    wb.save_to_buffer()
}

struct SummaryRefs {
    income: String,
    label_range: Option<String>,
    deductible_range: Option<String>,
    assets: String,
    debtors: String,
}

fn write_summary(
    ws: &mut Worksheet,
    f: &Formats,
    report: &TaxYearReport,
    refs: &SummaryRefs,
) -> Result<(), XlsxError> {
    ws.set_column_width(0, 58.0)?;
    ws.set_column_width(1, 18.0)?;
    ws.set_column_width(2, 60.0)?;
    let b = &report.business;
    let y = report.year;
    let mut r: u32 = 0;
    ws.write_string_with_format(
        r,
        0,
        format!(
            "{} — business income and expenses, FY {}",
            b.name,
            y.label()
        ),
        &f.title,
    )?;
    r += 1;
    ws.write_string(r, 0, format!("1 July {} – 30 June {}", y.0, y.0 + 1))?;
    r += 2;
    let detail = |ws: &mut Worksheet, r: &mut u32, k: &str, v: String| -> Result<(), XlsxError> {
        ws.write_string(*r, 0, k)?;
        ws.write_string(*r, 1, v)?;
        *r += 1;
        Ok(())
    };
    detail(
        ws,
        &mut r,
        "ABN",
        b.abn.clone().unwrap_or_else(|| "Not set".into()),
    )?;
    detail(
        ws,
        &mut r,
        "Registered for GST",
        if b.gst_registered { "Yes" } else { "No" }.into(),
    )?;
    detail(
        ws,
        &mut r,
        "Income counted",
        match report.basis {
            Basis::Cash => "Cash basis — when payments were received",
            Basis::Accrual => "Accrual basis — when invoices were issued",
        }
        .into(),
    )?;
    detail(ws, &mut r, "Currency", b.currency.clone())?;
    r += 1;

    let money_row = |ws: &mut Worksheet,
                     r: &mut u32,
                     label: &str,
                     formula: String,
                     cents: i64,
                     note: &str,
                     bold: bool|
     -> Result<(), XlsxError> {
        if bold {
            ws.write_string_with_format(*r, 0, label, &f.total_label)?;
            ws.write_formula_with_format(*r, 1, money_formula(formula, cents), &f.money_bold)?;
        } else {
            ws.write_string(*r, 0, label)?;
            ws.write_formula_with_format(*r, 1, money_formula(formula, cents), &f.money)?;
        }
        if !note.is_empty() {
            ws.write_string_with_format(*r, 2, note, &f.muted)?;
        }
        *r += 1;
        Ok(())
    };

    ws.write_string_with_format(r, 0, "Income", &f.heading)?;
    r += 1;
    let income_row = r + 1;
    money_row(
        ws,
        &mut r,
        "Gross business income (excl. GST)",
        refs.income.clone(),
        report.income_cents,
        match report.basis {
            Basis::Cash => "Payments received in the year — see Payments received",
            Basis::Accrual => "Invoices issued less credit notes — see Sales, Credit notes",
        },
        false,
    )?;
    r += 1;

    ws.write_string_with_format(
        r,
        0,
        "Expenses, by the Business and professional items schedule",
        &f.heading,
    )?;
    r += 1;
    let first_expense_row = r + 1;
    for (label, cents) in &report.expenses_by_label {
        let formula = match (&refs.deductible_range, &refs.label_range) {
            (Some(sum), Some(crit)) => {
                format!("=SUMIFS({sum},{crit},\"{}\")", label.label())
            }
            _ => "=0".to_string(),
        };
        let note = if *label == db::TaxLabel::CostOfSales {
            "Stock and materials for what you sell"
        } else {
            ""
        };
        money_row(ws, &mut r, label.label(), formula, *cents, note, false)?;
    }
    let last_expense_row = r;
    let total_row = r + 1;
    money_row(
        ws,
        &mut r,
        "Total expenses",
        format!("=SUM(B{first_expense_row}:B{last_expense_row})"),
        report.total_expenses_cents,
        "Deductible amounts — see Expenses",
        true,
    )?;
    r += 1;
    money_row(
        ws,
        &mut r,
        "Net business income, before any asset deductions",
        format!("=B{income_row}-B{total_row}"),
        report.net_income_cents,
        "",
        true,
    )?;
    r += 1;

    ws.write_string_with_format(
        r,
        0,
        "For your accountant — not in the totals above",
        &f.heading,
    )?;
    r += 1;
    money_row(
        ws,
        &mut r,
        "Assets bought (business share of cost)",
        refs.assets.clone(),
        report.total_assets_cents,
        "To write off or depreciate — see Assets",
        false,
    )?;
    money_row(
        ws,
        &mut r,
        "Owed to you at 30 June (debtors)",
        refs.debtors.clone(),
        report.total_debtors_cents,
        "See Debtors at 30 June",
        false,
    )?;
    ws.write_string(r, 0, "Vehicle business km (cents per km method)")?;
    ws.write_number_with_format(r, 1, report.total_trip_tenths_km as f64 / 10.0, &f.km)?;
    ws.write_string_with_format(r, 2, "Capped at 5,000 km — see Vehicle km", &f.muted)?;
    r += 1;
    if let Some((client, percent)) = largest_client(report) {
        ws.write_string(r, 0, "Largest client's share of income")?;
        ws.write_string(r, 1, format!("{percent}%"))?;
        ws.write_string_with_format(
            r,
            2,
            format!("{client} — relevant to the personal services income rules"),
            &f.muted,
        )?;
        r += 1;
    }
    ws.write_string(r, 0, "Opening and closing stock")?;
    ws.write_string(r, 1, "Not recorded")?;
    ws.write_string_with_format(r, 2, "Nil unless you hold stock for sale", &f.muted)?;
    r += 2;
    ws.write_string_with_format(
        r,
        0,
        "Prepared from Toolbox records as a guide for your accountant — not tax advice. See Notes.",
        &f.muted,
    )?;
    Ok(())
}

/// The client who paid (cash) or was invoiced (accrual) the most, and their
/// share of the year's income as a whole percentage — what the personal
/// services income rules ask about.
fn largest_client(report: &TaxYearReport) -> Option<(String, i64)> {
    let mut by: Vec<(String, i64)> = Vec::new();
    let mut add = |client: &str, cents: i64| match by.iter_mut().find(|(c, _)| c == client) {
        Some((_, total)) => *total += cents,
        None => by.push((client.to_string(), cents)),
    };
    match report.basis {
        Basis::Cash => report
            .payments
            .iter()
            .for_each(|p| add(&p.client, p.ex_gst_cents)),
        Basis::Accrual => report
            .sales
            .iter()
            .for_each(|s| add(&s.client, s.ex_gst_cents)),
    }
    let total: i64 = by.iter().map(|(_, c)| c).sum();
    if total <= 0 {
        return None;
    }
    by.into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|(client, cents)| (client, (cents * 100 + total / 2) / total))
}

fn write_notes(wb: &mut Workbook, f: &Formats, report: &TaxYearReport) -> Result<(), XlsxError> {
    let ws = wb.add_worksheet();
    ws.set_name("Notes")?;
    ws.set_column_width(0, 110.0)?;
    let basis = match report.basis {
        Basis::Cash => {
            "Income is counted on the cash basis: the payments received between 1 July and 30 June, less the GST in them."
        }
        Basis::Accrual => {
            "Income is counted on the accrual basis: the invoices issued between 1 July and 30 June, less GST and credit notes."
        }
    };
    let gst = if report.business.gst_registered {
        "The business is registered for GST: GST claimed back on the BAS is left out of each expense's deductible amount."
    } else {
        "The business is not registered for GST: no GST is claimed back, so each expense's deductible amount includes its GST."
    };
    let sections: [(&str, Vec<&str>); 3] = [
        (
            "How this workbook is put together",
            vec![
                basis,
                gst,
                "Every Summary figure is a formula over the itemised sheets, so each total can be traced to its rows.",
                "Deductible = the business share of what was paid, less any GST claimed back. Mixed-use items carry a business-use percentage.",
                "Expenses are listed under the line of the ATO's Business and professional items schedule they belong to (Tax return label).",
                "Assets (durable items such as computers, tools and furniture) are not in the expense totals: they're listed on Assets for you to write off or depreciate.",
                "Vehicle km are claimed at the ATO's cents-per-km rate for the year, which covers all running costs of that car (at most 5,000 km).",
                "Receipts for every expense are kept in Toolbox; the Receipts column counts the files on record.",
            ],
        ),
        (
            "Not recorded in Toolbox — supplied separately",
            vec![
                "Working from home: the method used and a record of hours worked from home (or actual running costs).",
                "Business income that wasn't invoiced through Toolbox (bank interest, grants, other platforms).",
                "Personal super contributions intended to be claimed as a deduction.",
                "Personal services income questions (see the largest client's share on the Summary).",
                "BAS statements lodged for the year, if registered for GST, and business bank statements.",
            ],
        ),
        (
            "Disclaimer",
            vec![
                "Prepared from the business's own records in Toolbox as a guide for its accountant. It is not tax advice.",
            ],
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

    #[test]
    fn column_names() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(11), "L");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
    }

    #[test]
    fn ranges_skip_an_empty_sheet() {
        let w = Written {
            sheet: "Expenses",
            rows: 3,
        };
        assert_eq!(w.range(11).as_deref(), Some("'Expenses'!$L$2:$L$4"));
        assert_eq!(w.sum(11), "SUM('Expenses'!$L$2:$L$4)");
        let empty = Written {
            sheet: "Expenses",
            rows: 0,
        };
        assert_eq!(empty.sum(11), "0");
    }

    #[test]
    fn renders_every_sheet() {
        use crate::finance::csv::Directory;
        use crate::finance::tax_year::tests::{instance, invoice, purchase};
        use crate::finance::tax_year::{self, FinancialYear, Inputs};

        let mut laptop = purchase("2025-08-01", db::ExpenseCategory::ToolsEquipment, 220_000);
        if let db::ExpenseDetail::Purchase { asset, .. } = &mut laptop.fields.detail {
            *asset = true;
        }
        let instance = instance(false);
        let report = tax_year::build(Inputs {
            year: FinancialYear(2025),
            basis: Basis::Cash,
            instance: &instance,
            invoices: &[invoice(
                "a",
                "2025-07-01",
                110_000,
                0,
                &[("2025-07-20", 110_000)],
            )],
            credit_notes: &[],
            expenses: &[
                purchase(
                    "2025-07-10",
                    db::ExpenseCategory::SoftwareSubscriptions,
                    1_100,
                ),
                laptop,
            ],
            directory: &Directory::default(),
        });
        assert_eq!(filename(&report), "Tax-Workbook-FY2025-26.xlsx");
        let bytes = render(&report).unwrap();
        assert!(bytes.starts_with(b"PK"), "an xlsx is a zip");
        let names = |needle: &str| bytes.windows(needle.len()).any(|w| w == needle.as_bytes());
        // Summary, Sales, Payments, Credit notes, Debtors, Expenses, Assets,
        // Vehicle km, Notes.
        assert!(names("xl/worksheets/sheet9.xml"));
        assert!(!names("xl/worksheets/sheet10.xml"));
    }

    #[test]
    fn the_largest_clients_share_is_rounded() {
        use crate::finance::tax_year::tests::{instance, invoice};
        use crate::finance::tax_year::{self, FinancialYear, Inputs};
        let instance = instance(false);
        let invoices = [
            invoice("a", "2025-07-01", 2_000, 0, &[("2025-07-02", 2_000)]),
            invoice("b", "2025-07-01", 1_000, 0, &[("2025-07-03", 1_000)]),
        ];
        let mut report = tax_year::build(Inputs {
            year: FinancialYear(2025),
            basis: Basis::Cash,
            instance: &instance,
            invoices: &invoices,
            credit_notes: &[],
            expenses: &[],
            directory: &crate::finance::csv::Directory::default(),
        });
        report.payments[0].client = "Big Co".into();
        report.payments[1].client = "Small Co".into();
        assert_eq!(largest_client(&report), Some(("Big Co".into(), 67)));
    }
}
