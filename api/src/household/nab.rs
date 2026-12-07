//! National Australia Bank CSV exports (internet banking → Transactions →
//! Export, CSV). NAB also offers PDF and QIF, but only CSV reaches back the
//! full seven years, so CSV is the only format parsed.
//!
//! What the export looks like (checked against real files, December 2026):
//!
//! - Header `Date,Amount,Account Number,,Transaction Type,Transaction
//!   Details,Balance,Category,Merchant Name,Processed On` — note the empty
//!   fourth column. One account per file, **newest row first**.
//! - `Date`/`Processed On` are `DD Mon YY` with NAB's own month spellings:
//!   `June`, `July` and `Sept`, three letters for the rest. Two-digit years.
//! - `Amount` is signed from the account's perspective and often has no
//!   leading zero (`.04`); `Balance` has as many decimals as it needs (`0`,
//!   `-395`, `1340483.9`). Every row has a balance, and they chain exactly.
//! - **A blank `Processed On` marks a row NAB hasn't processed yet** — it may
//!   still change. Such a row, and every row dated on or after the earliest
//!   one, is left out; the file then only vouches for the days before it
//!   ([`ParsedStatement::range_end_cap`]) and the next export picks them up.
//! - Zero-amount rows are NAB's notices ("YOUR DEBIT INT RATE IS 6.64%") and
//!   are kept like any other row.

use chrono::NaiveDate;

use super::fx::split_csv_line;
use super::statement::{ExcludedRow, ParsedRow, ParsedStatement, parse_cents};

pub const PARSER_NAME: &str = "nab_csv";
pub const PARSER_VERSION: u32 = 1;
/// The `institution` an account must have to take this parser's files.
pub const INSTITUTION: &str = "nab";

const HEADER: [&str; 10] = [
    "Date",
    "Amount",
    "Account Number",
    "",
    "Transaction Type",
    "Transaction Details",
    "Balance",
    "Category",
    "Merchant Name",
    "Processed On",
];
const DATE: usize = 0;
const AMOUNT: usize = 1;
const ACCOUNT_NUMBER: usize = 2;
const TXN_TYPE: usize = 4;
const DETAILS: usize = 5;
const BALANCE: usize = 6;
const CATEGORY: usize = 7;
const MERCHANT: usize = 8;
const PROCESSED_ON: usize = 9;

/// Whether `header` is a NAB transactions export's.
pub fn detect(header: &[String]) -> bool {
    header.len() == HEADER.len()
        && header
            .iter()
            .zip(HEADER)
            .all(|(h, expected)| h.trim().eq_ignore_ascii_case(expected))
}

/// `05 Dec 26`, `13 Sept 23`, `03 July 26` → `YYYY-MM-DD`.
pub fn parse_date(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let bad = || format!("{s:?} is not a NAB date (expected e.g. 05 Dec 26)");
    let mut parts = s.split_whitespace();
    let (Some(day), Some(month), Some(year), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad());
    };
    let month = match month.to_ascii_lowercase().as_str() {
        "jan" | "january" => 1,
        "feb" | "february" => 2,
        "mar" | "march" => 3,
        "apr" | "april" => 4,
        "may" => 5,
        "jun" | "june" => 6,
        "jul" | "july" => 7,
        "aug" | "august" => 8,
        "sep" | "sept" | "september" => 9,
        "oct" | "october" => 10,
        "nov" | "november" => 11,
        "dec" | "december" => 12,
        _ => return Err(bad()),
    };
    let day: u32 = day.parse().map_err(|_| bad())?;
    let year: i32 = match year.len() {
        2 => 2000 + year.parse::<i32>().map_err(|_| bad())?,
        4 => year.parse().map_err(|_| bad())?,
        _ => return Err(bad()),
    };
    NaiveDate::from_ymd_opt(year, month, day)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .ok_or_else(bad)
}

fn optional(cell: &str) -> Option<String> {
    let t = cell.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Parse a NAB CSV export. Refuses a file that isn't one, that names more
/// than one account, or with any row it can't read — naming the line.
pub fn parse(text: &str) -> Result<ParsedStatement, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty());
    let Some((_, header_line)) = lines.next() else {
        return Err("the file is empty".into());
    };
    let header = split_csv_line(header_line);
    if !detect(&header) {
        return Err(format!(
            "not a NAB transactions CSV (expected the header \"{}\")",
            HEADER.join(",")
        ));
    }

    struct Raw {
        row: ParsedRow,
        processed: bool,
    }
    let mut account_number: Option<String> = None;
    let mut newest_first: Vec<Raw> = Vec::new();
    for (index, line) in lines {
        let line_no = index + 1;
        let cells = split_csv_line(line);
        if cells.len() != HEADER.len() {
            return Err(format!(
                "line {line_no}: expected {} columns, found {}",
                HEADER.len(),
                cells.len()
            ));
        }
        let at = |e: String| format!("line {line_no}: {e}");
        let number = super::normalize_account_number(Some(&cells[ACCOUNT_NUMBER]))
            .map_err(at)?
            .ok_or_else(|| at("the account number is missing".into()))?;
        match &account_number {
            None => account_number = Some(number),
            Some(n) if *n != number => {
                return Err(at(format!(
                    "account {number} differs from {n} — export one account per file"
                )));
            }
            Some(_) => {}
        }
        let posted_date = parse_date(&cells[DATE]).map_err(at)?;
        let processed = !cells[PROCESSED_ON].trim().is_empty();
        if processed {
            parse_date(&cells[PROCESSED_ON]).map_err(at)?;
        }
        let balance = cells[BALANCE].trim();
        let row = ParsedRow {
            line_no,
            posted_date,
            amount_cents: parse_cents(&cells[AMOUNT]).map_err(at)?,
            raw_description: cells[DETAILS].trim().to_string(),
            balance_after_cents: if balance.is_empty() {
                None
            } else {
                Some(parse_cents(balance).map_err(at)?)
            },
            bank_txn_type: optional(&cells[TXN_TYPE]),
            bank_category: optional(&cells[CATEGORY]),
            bank_merchant: optional(&cells[MERCHANT]),
            cells,
        };
        newest_first.push(Raw { row, processed });
    }

    // Unprocessed rows may still change: drop them and every row dated on or
    // after the earliest of them, so the rows kept are a complete run of days.
    let cutoff = newest_first
        .iter()
        .filter(|r| !r.processed)
        .map(|r| r.row.posted_date.clone())
        .min();
    let mut excluded = Vec::new();
    let mut rows = Vec::new();
    for raw in newest_first.into_iter().rev() {
        match &cutoff {
            Some(c) if raw.row.posted_date >= *c => excluded.push(ExcludedRow {
                line_no: raw.row.line_no,
                cells: raw.row.cells.clone(),
                reason: if raw.processed {
                    format!("dated on or after {c}, when NAB hadn't processed every row yet")
                } else {
                    "not yet processed by NAB (no Processed On date)".to_string()
                },
            }),
            _ => rows.push(raw.row),
        }
    }
    excluded.sort_by_key(|e| e.line_no);
    let range_end_cap = cutoff.map(|c| {
        NaiveDate::parse_from_str(&c, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.pred_opt())
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or(c)
    });

    Ok(ParsedStatement {
        parser: PARSER_NAME,
        parser_version: PARSER_VERSION,
        header,
        account_number,
        currency: None,
        rows,
        excluded,
        range_end_cap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::household::statement::check_balance_chain;

    /// Synthetic, in NAB's exact shape (newest first, empty 4th column,
    /// `.00`, `Sept`/`June`, a quoted comma, a notice row, two identical
    /// same-day transfers told apart by balance).
    const SAMPLE: &str = "\u{feff}Date,Amount,Account Number,,Transaction Type,Transaction Details,Balance,Category,Merchant Name,Processed On\n\
02 Oct 26,-12.50,123456789,,EFTPOS DEBIT,\"CAFE, MAIN ST\",1137.54,Restaurants & takeaway,Cafe Main St,02 Oct 26\n\
30 Sept 26,.00,123456789,,MISCELLANEOUS CREDIT,YOUR DEBIT INT RATE IS 6.64%,1150.04,Fees,,30 Sept 26\n\
30 Sept 26,50.00,123456789,,TRANSFER CREDIT,ONLINE A1111111111 Linked Acc Trns,1150.04,Internal transfers,,30 Sept 26\n\
30 Sept 26,50.00,123456789,,TRANSFER CREDIT,ONLINE A1111111111 Linked Acc Trns,1100.04,Internal transfers,,30 Sept 26\n\
14 June 26,1050.04,123456789,,SALARY,ACME PTY LTD PAY,1050.04,Income,,14 June 26\n";

    #[test]
    fn parses_oldest_first_with_balances() {
        let s = parse(SAMPLE).unwrap();
        assert_eq!(s.parser, "nab_csv");
        assert_eq!(s.account_number.as_deref(), Some("123456789"));
        assert_eq!(s.rows.len(), 5);
        assert!(s.excluded.is_empty());
        assert_eq!(s.range_end_cap, None);
        let first = &s.rows[0];
        assert_eq!(first.posted_date, "2026-06-14");
        assert_eq!(first.amount_cents, 105_004);
        assert_eq!(first.bank_txn_type.as_deref(), Some("SALARY"));
        assert_eq!(first.bank_merchant, None);
        let last = &s.rows[4];
        assert_eq!(last.raw_description, "CAFE, MAIN ST");
        assert_eq!(last.bank_merchant.as_deref(), Some("Cafe Main St"));
        assert_eq!(last.line_no, 2);
        assert_eq!(s.rows[3].amount_cents, 0);
        assert_eq!(s.header[3], "");
        let chain = check_balance_chain(&s.rows).unwrap().unwrap();
        assert_eq!(chain.opening_cents, 0);
        assert_eq!(chain.closing_cents, 113_754);
    }

    #[test]
    fn unprocessed_rows_cut_the_file_short() {
        let text = SAMPLE.replace(
            "02 Oct 26,-12.50,123456789,,EFTPOS DEBIT,\"CAFE, MAIN ST\",1137.54,Restaurants & takeaway,Cafe Main St,02 Oct 26",
            "02 Oct 26,-12.50,123456789,,EFTPOS DEBIT,\"CAFE, MAIN ST\",1137.54,Restaurants & takeaway,Cafe Main St,",
        );
        let s = parse(&text).unwrap();
        assert_eq!(s.rows.len(), 4);
        assert_eq!(s.excluded.len(), 1);
        assert_eq!(s.excluded[0].line_no, 2);
        assert_eq!(s.range_end_cap.as_deref(), Some("2026-10-01"));
        assert!(check_balance_chain(&s.rows).is_ok());
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("05 Dec 26").unwrap(), "2026-12-05");
        assert_eq!(parse_date("13 Sept 23").unwrap(), "2023-09-13");
        assert_eq!(parse_date("03 July 26").unwrap(), "2026-07-03");
        assert_eq!(parse_date("16 June 26").unwrap(), "2026-06-16");
        assert_eq!(parse_date("1 Jan 2025").unwrap(), "2025-01-01");
        for bad in [
            "31 Sept 26",
            "05 Dex 26",
            "05/12/26",
            "05 Dec",
            "2026-12-05",
        ] {
            assert!(parse_date(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        assert!(parse("Date,Amount\n01 Jan 26,1.00\n").is_err());
        assert!(parse("").is_err());
        let two_accounts = SAMPLE.replacen("123456789", "987654321", 1);
        assert!(
            parse(&two_accounts)
                .unwrap_err()
                .contains("one account per file")
        );
        let bad_amount = SAMPLE.replace("-12.50", "-12.5O");
        assert!(parse(&bad_amount).unwrap_err().starts_with("line 2:"));
        let short_row = format!("{SAMPLE}01 Jan 26,1.00,123456789\n");
        assert!(parse(&short_row).unwrap_err().contains("columns"));
    }
}
