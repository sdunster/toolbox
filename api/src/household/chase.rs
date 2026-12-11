//! Chase checking-account CSV exports (chase.com → the account → Download
//! account activity, file type CSV).
//!
//! Chase offers CSV, QFX, QBO and QIF. **CSV is the only one parsed**: its
//! QFX/QBO are OFX 1.x SGML (`<ORG>B1`, identical but for `<INTU.BID>`) that
//! cut every description to 32 characters in `<NAME>` and carry the rest in
//! `<MEMO>`, split mid-word (`APPLE CASH BANK XFER Samu` / `el Dunster …`),
//! and have no running balance. The CSV has the whole description in one
//! cell and a balance on every row, which chains — so an import of it is
//! checked row by row. Chase's OFX is refused by name ([`OFX_ORG`]).
//!
//! What the export looks like (checked against a real file, December 2026):
//!
//! - Header `Details,Posting Date,Description,Amount,Type,Balance,Check or
//!   Slip #` — seven names, but **every data row ends with an extra comma**
//!   (eight cells, the last empty). Either is accepted; a non-empty eighth
//!   cell is refused.
//! - **Newest row first**; within a day the balances chain in the file's
//!   order, so reversing the file gives the order things happened.
//! - `Details` is `DEBIT`, `CREDIT`, `DSLIP` (a deposit slip) or `CHECK`;
//!   `Type` is the finer kind (`ACH_DEBIT`, `ACH_CREDIT`, `DEBIT_CARD`,
//!   `ACCT_XFER`, `DEPOSIT`, `MISC_CREDIT`, …) and is the row's bank type.
//! - `Posting Date` is `MM/DD/YYYY`; `Amount` is signed from the account's
//!   perspective; `Balance` is the running balance after the row.
//! - The file names **no account number and no currency**. A Chase account
//!   is a US account, so the currency is USD — stated, so an import into an
//!   account created with the AUD default is refused rather than mislabelled.
//!   The account must be passed (`--account` on the CLI).

use chrono::NaiveDate;

use super::fx::split_csv_line;
use super::statement::{ParsedRow, ParsedStatement, parse_cents};

pub const PARSER_NAME: &str = "chase_csv";
pub const PARSER_VERSION: u32 = 1;
/// The `institution` an account must have to take this parser's files.
pub const INSTITUTION: &str = "chase";
/// The `<ORG>` Chase's QFX/QBO carry — refused, see the module comment.
pub const OFX_ORG: &str = "B1";
/// What every Chase checking export is denominated in.
const CURRENCY: &str = "USD";

const HEADER: [&str; 7] = [
    "Details",
    "Posting Date",
    "Description",
    "Amount",
    "Type",
    "Balance",
    "Check or Slip #",
];
const DATE: usize = 1;
const DESCRIPTION: usize = 2;
const AMOUNT: usize = 3;
const TYPE: usize = 4;
const BALANCE: usize = 5;

/// The cells of a header or row with Chase's trailing empty cell taken off.
fn trimmed(mut cells: Vec<String>) -> Vec<String> {
    if cells.len() == HEADER.len() + 1 && cells[HEADER.len()].trim().is_empty() {
        cells.pop();
    }
    cells
}

/// Whether `header` is a Chase checking export's.
pub fn detect(header: &[String]) -> bool {
    let header = trimmed(header.to_vec());
    header.len() == HEADER.len()
        && header
            .iter()
            .zip(HEADER)
            .all(|(h, expected)| h.trim().eq_ignore_ascii_case(expected))
}

/// `12/01/2026` → `2026-12-01`.
pub fn parse_date(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let bad = || format!("{s:?} is not a Chase date (expected e.g. 12/01/2026)");
    if s.len() != 10 {
        return Err(bad());
    }
    NaiveDate::parse_from_str(s, "%m/%d/%Y")
        .map(|d| d.format("%Y-%m-%d").to_string())
        .map_err(|_| bad())
}

/// The message for a Chase QFX/QBO, which is never parsed.
pub fn ofx_refusal() -> String {
    "this is Chase's QFX/QBO, which cuts every description to 32 characters and has no \
     running balance; download the account activity as CSV instead"
        .into()
}

/// Parse a Chase checking CSV export. Refuses a file that isn't one, that
/// isn't newest first, or with any row it can't read — naming the line.
pub fn parse(text: &str) -> Result<ParsedStatement, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty());
    let Some((_, header_line)) = lines.next() else {
        return Err("the file is empty".into());
    };
    let header = trimmed(split_csv_line(header_line));
    if !detect(&header) {
        return Err(format!(
            "not a Chase checking CSV (expected the header \"{}\")",
            HEADER.join(",")
        ));
    }

    let mut newest_first: Vec<ParsedRow> = Vec::new();
    for (index, line) in lines {
        let line_no = index + 1;
        let at = |e: String| format!("line {line_no}: {e}");
        let cells = trimmed(split_csv_line(line));
        if cells.len() != HEADER.len() {
            return Err(at(format!(
                "expected {} columns, found {}",
                HEADER.len(),
                cells.len()
            )));
        }
        let description = cells[DESCRIPTION].trim();
        if description.is_empty() {
            return Err(at("has no description".into()));
        }
        let balance = cells[BALANCE].trim();
        let kind = cells[TYPE].trim();
        newest_first.push(ParsedRow {
            line_no,
            posted_date: parse_date(&cells[DATE]).map_err(at)?,
            amount_cents: parse_cents(&cells[AMOUNT]).map_err(at)?,
            raw_description: description.to_string(),
            balance_after_cents: if balance.is_empty() {
                None
            } else {
                Some(parse_cents(balance).map_err(at)?)
            },
            bank_txn_type: (!kind.is_empty()).then(|| kind.to_string()),
            bank_category: None,
            bank_merchant: None,
            cells,
        });
    }

    // Exports list newest first; the balance chain is checked in the order
    // this yields, so a file in any other order isn't put right by guessing.
    if let Some(w) = newest_first
        .windows(2)
        .find(|w| w[0].posted_date < w[1].posted_date)
    {
        return Err(format!(
            "line {}: the rows are not newest first ({} comes after {})",
            w[1].line_no, w[1].posted_date, w[0].posted_date
        ));
    }

    Ok(ParsedStatement {
        parser: PARSER_NAME,
        parser_version: PARSER_VERSION,
        header,
        account_number: None,
        currency: Some(CURRENCY.into()),
        rows: newest_first.into_iter().rev().collect(),
        excluded: Vec::new(),
        range_end_cap: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::household::statement::check_balance_chain;

    /// Synthetic, in Chase's exact shape: newest first, the trailing comma on
    /// every row but not the header, two same-day rows that chain in file
    /// order, a deposit slip, a quoted comma.
    const SAMPLE: &str = "Details,Posting Date,Description,Amount,Type,Balance,Check or Slip #\n\
DEBIT,12/01/2026,\"EXAMPLE CARD PAYMENT    1111         WEB ID: 0000000001\",-20.00,ACH_DEBIT,1030.00,,\n\
DEBIT,12/01/2026,\"EXAMPLE CARD PAYMENT    2222         WEB ID: 0000000001\",-50.00,ACH_DEBIT,1050.00,,\n\
DSLIP,11/23/2026,\"DEPOSIT  ID NUMBER  12345\",1000.00,DEPOSIT,1100.00,,\n\
CREDIT,11/02/2026,\"EXAMPLE, INC     PAYROLL               PPD ID: 0000000002\",100.00,ACH_CREDIT,100.00,,\n";

    #[test]
    fn parses_oldest_first_with_balances() {
        let s = parse(SAMPLE).unwrap();
        assert_eq!(s.parser, "chase_csv");
        assert_eq!(s.account_number, None);
        assert_eq!(s.currency.as_deref(), Some("USD"));
        assert_eq!(s.header, HEADER);
        assert_eq!(s.rows.len(), 4);
        let first = &s.rows[0];
        assert_eq!(first.posted_date, "2026-11-02");
        assert_eq!(first.amount_cents, 10_000);
        assert_eq!(
            first.raw_description,
            "EXAMPLE, INC     PAYROLL               PPD ID: 0000000002"
        );
        assert_eq!(first.bank_txn_type.as_deref(), Some("ACH_CREDIT"));
        assert_eq!(first.line_no, 5);
        assert_eq!(first.cells.len(), 7);
        assert_eq!(s.rows[1].bank_txn_type.as_deref(), Some("DEPOSIT"));
        // Same day: the file's lower row happened first.
        assert!(s.rows[2].raw_description.contains("2222"));
        assert!(s.rows[3].raw_description.contains("1111"));
        let chain = check_balance_chain(&s.rows).unwrap().unwrap();
        assert_eq!(chain.opening_cents, 0);
        assert_eq!(chain.closing_cents, 103_000);
    }

    #[test]
    fn rows_without_the_trailing_comma() {
        let text = SAMPLE.replace(",,\n", ",\n");
        assert_eq!(parse(&text).unwrap().rows.len(), 4);
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("12/01/2026").unwrap(), "2026-12-01");
        assert_eq!(parse_date(" 02/29/2024 ").unwrap(), "2024-02-29");
        for bad in ["2026-12-01", "13/01/2026", "02/29/2026", "1/2/2026", ""] {
            assert!(parse_date(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        assert!(parse("").is_err());
        assert!(parse("Date,Amount\n01/01/2026,1.00\n").is_err());
        for (from, to, want) in [
            ("-20.00", "-20.0O", "line 2:"),
            ("11/23/2026", "2026-11-23", "line 4:"),
            ("1100.00,,", "1100.00,,x", "line 4: expected 7 columns"),
            (
                "\"DEPOSIT  ID NUMBER  12345\"",
                "\"\"",
                "line 4: has no description",
            ),
            (
                "11/02/2026",
                "12/02/2026",
                "line 5: the rows are not newest first",
            ),
        ] {
            let text = SAMPLE.replacen(from, to, 1);
            assert_ne!(text, SAMPLE, "{from} not found");
            let err = parse(&text).unwrap_err();
            assert!(err.contains(want), "{from}: {err}");
        }
        // A balance that doesn't chain is the import's to refuse.
        let broken = parse(&SAMPLE.replace("1050.00", "1051.00")).unwrap();
        assert!(check_balance_chain(&broken.rows).is_err());
    }
}
