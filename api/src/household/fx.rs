//! Historical exchange rates for household instances: parsing the Reserve
//! Bank of Australia's published table, and converting with the result.
//!
//! The source is RBA table F11.1 "Exchange Rates – Daily"
//! (`https://www.rba.gov.au/statistics/tables/csv/f11.1-data.csv`). The file
//! is UTF-8 with a BOM, a handful of metadata rows (`Title`, `Description`,
//! `Units`, … and a couple of blank ones), then a `Series ID` row naming each
//! column, then one row per business day (`03-Jan-2023,0.6828,61.40,…`),
//! newest last, followed by a long run of blank lines. Cells can be empty (a
//! currency with no rate that day). The AUD/USD column is the one whose
//! series id is `FXRUSD`, found by that header and never by position; its
//! value is **USD per 1 AUD**.
//!
//! Rates are never floating point: a rate is kept as published
//! (`"0.6828"`) and as integer millionths ([`parse_rate_micros`]), and
//! [`usd_cents_to_aud_cents`] converts with integer arithmetic only.
//!
//! Pure: no I/O, so the CLI, the GraphQL mutation and the tests share it.

use chrono::NaiveDate;

use crate::db::FxRateInput;

/// The only supported pair: base AUD, quote USD — the rate is USD per 1 AUD.
pub const PAIR_AUDUSD: &str = "AUDUSD";
/// Every pair this module can load or convert. A second pair is a new entry
/// here plus its source column in [`parse_rba_f11`]'s caller.
pub const SUPPORTED_PAIRS: [&str; 1] = [PAIR_AUDUSD];
/// `source` stored on rows loaded from RBA table F11.1.
pub const SOURCE_RBA_F11: &str = "rba_f11";
/// The F11.1 series id of the AUD/USD column.
pub const SERIES_AUDUSD: &str = "FXRUSD";

/// Largest CSV `importHouseholdFxRates` accepts (the real file is ~150 KB).
pub const MAX_CSV_BYTES: usize = 5 * 1024 * 1024;
/// Most rates one import may carry (a daily series is ~250 rows a year).
pub const MAX_RATES: usize = 20_000;

/// One million: the scale of `rate_micros`.
const MICROS: u64 = 1_000_000;
/// The largest rate accepted. AUD/USD has never left 0.4–1.1; this only
/// catches a wrongly-read column.
const MAX_RATE_MICROS: u64 = 100 * MICROS;

/// Normalise a pair code: trimmed and uppercased, then it must be supported.
pub fn validate_pair(raw: &str) -> Result<&'static str, String> {
    let p = raw.trim().to_ascii_uppercase();
    SUPPORTED_PAIRS
        .iter()
        .copied()
        .find(|s| *s == p)
        .ok_or_else(|| {
            format!(
                "unsupported currency pair {:?} (supported: {})",
                raw.trim(),
                SUPPORTED_PAIRS.join(", ")
            )
        })
}

/// What [`parse_rba_f11`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RbaParse {
    /// AUD/USD rates in file order, each date canonical `YYYY-MM-DD`.
    pub rates: Vec<FxRateInput>,
    /// Data rows with a date but no usable AUD/USD value (an empty cell, or
    /// text such as `CLOSED`). Wholly blank lines are not counted.
    pub skipped: usize,
}

/// A rate as published (`"0.6828"`) → integer millionths. At most six decimal
/// places; `0 < rate ≤ 100`; digits and one `.` only (no sign, no exponent).
pub fn parse_rate_micros(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    let bad = || format!("{s:?} is not a valid rate");
    let (int_part, frac_part) = match s.split_once('.') {
        Some((i, f)) => (i, f),
        None => (s, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return Err(bad());
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    if frac_part.len() > 6 {
        return Err(format!("{s:?} has more than 6 decimal places"));
    }
    if int_part.len() > 3 {
        return Err(format!("{s:?} is out of range"));
    }
    let int: u64 = if int_part.is_empty() {
        0
    } else {
        int_part.parse().map_err(|_| bad())?
    };
    let mut frac_padded = frac_part.to_string();
    while frac_padded.len() < 6 {
        frac_padded.push('0');
    }
    let frac: u64 = frac_padded.parse().map_err(|_| bad())?;
    let micros = int * MICROS + frac;
    if micros == 0 {
        return Err(format!("{s:?} is zero"));
    }
    if micros > MAX_RATE_MICROS {
        return Err(format!("{s:?} is out of range"));
    }
    Ok(micros)
}

/// Split one CSV line into cells, honouring double quotes (`"a,b"`, `""`).
pub(crate) fn split_csv_line(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if in_quotes && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => cells.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    cells.push(cur);
    cells
}

/// An RBA date (`03-Jan-2023`) → canonical `YYYY-MM-DD`. The canonical
/// `2023-01-03` is accepted too.
fn parse_rba_date(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    NaiveDate::parse_from_str(s, "%d-%b-%Y")
        .or_else(|_| NaiveDate::parse_from_str(s, "%Y-%m-%d"))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .map_err(|_| format!("{s:?} is not a valid date (expected e.g. 03-Jan-2023)"))
}

/// Parse an RBA F11.1 CSV into AUD/USD rates.
///
/// - A leading BOM and CRLF line endings are tolerated.
/// - The column is found from the `Series ID` row (first cell equals
///   `Series ID`, case-insensitively); a file with no such row, or whose row
///   has no `FXRUSD` column, is refused. Metadata rows above it are ignored,
///   so a change to them doesn't matter.
/// - Below the header, a wholly blank line is ignored; a row with a date and
///   an empty or non-numeric AUD/USD cell is skipped and counted; a row whose
///   date doesn't parse, or whose AUD/USD cell is numeric but invalid (more
///   than six decimals, zero, out of range), refuses the whole file — a
///   half-understood file must not be half-loaded.
/// - A date listed twice keeps its last value.
pub fn parse_rba_f11(csv: &str) -> Result<RbaParse, String> {
    let csv = csv.strip_prefix('\u{feff}').unwrap_or(csv);
    let mut lines = csv.lines().enumerate();

    let mut column: Option<usize> = None;
    for (_, line) in lines.by_ref() {
        let cells = split_csv_line(line);
        if cells
            .first()
            .is_some_and(|c| c.trim().eq_ignore_ascii_case("series id"))
        {
            column = Some(
                cells
                    .iter()
                    .position(|c| c.trim().eq_ignore_ascii_case(SERIES_AUDUSD))
                    .ok_or_else(|| {
                        format!("the Series ID row has no {SERIES_AUDUSD} (AUD/USD) column")
                    })?,
            );
            break;
        }
    }
    let Some(column) = column else {
        return Err("no \"Series ID\" row found — is this RBA table F11.1?".into());
    };

    let mut rates: Vec<FxRateInput> = Vec::new();
    let mut skipped = 0usize;
    let mut index_by_date: std::collections::HashMap<String, usize> = Default::default();
    for (index, line) in lines {
        if line.trim().is_empty()
            || line
                .trim_matches(|c: char| c == ',' || c.is_whitespace())
                .is_empty()
        {
            continue;
        }
        let line_no = index + 1;
        let cells = split_csv_line(line);
        let date = parse_rba_date(&cells[0]).map_err(|e| format!("line {line_no}: {e}"))?;
        let value = cells.get(column).map(|c| c.trim()).unwrap_or("");
        // Empty, or text like CLOSED: a day with no published rate.
        if value.is_empty() || !value.bytes().any(|b| b.is_ascii_digit()) {
            skipped += 1;
            continue;
        }
        let rate_micros = parse_rate_micros(value).map_err(|e| format!("line {line_no}: {e}"))?;
        let entry = FxRateInput {
            date,
            rate: value.to_string(),
            rate_micros,
        };
        match index_by_date.get(&entry.date) {
            Some(&at) => rates[at] = entry,
            None => {
                index_by_date.insert(entry.date.clone(), rates.len());
                rates.push(entry);
            }
        }
    }
    Ok(RbaParse { rates, skipped })
}

/// Convert USD cents to AUD cents at `aud_usd_rate_micros` (USD per 1 AUD, ×
/// 1,000,000): `AUD = USD ÷ rate`, rounded half away from zero. Signed:
/// a refund or debit converts to a negative amount of the same size.
/// Integer arithmetic only (`i128`, so no overflow for any `i64` amount).
///
/// Panics if the rate is zero — a stored rate never is
/// ([`parse_rate_micros`]).
pub fn usd_cents_to_aud_cents(usd_cents: i64, aud_usd_rate_micros: u64) -> i64 {
    assert!(aud_usd_rate_micros > 0, "an exchange rate cannot be zero");
    let numerator = i128::from(usd_cents) * i128::from(MICROS);
    let divisor = i128::from(aud_usd_rate_micros);
    let half = divisor / 2;
    // Half away from zero: nudge the magnitude by half the divisor, truncate.
    let rounded = if numerator >= 0 {
        (numerator + half) / divisor
    } else {
        (numerator - half) / divisor
    };
    rounded as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\u{feff}F11.1  EXCHANGE RATES\n\
Title,A$1=USD,Trade-weighted Index May 1970 = 100,A$1=CNY\n\
Description,AUD/USD Exchange Rate; see notes for further detail.,Australian Dollar Trade-weighted Index,AUD/CNY Exchange Rate\n\
Frequency,Daily,Daily,Daily\n\
\n\
\n\
Source,WM/Reuters,RBA,RBA\n\
Publication date,04-Dec-2026,04-Dec-2026,04-Dec-2026\n\
Series ID,FXRUSD,FXRTWI,FXRCR\n\
03-Jan-2023,0.6828,61.40,4.6994\n\
04-Jan-2023,0.6809,61.50,4.6906\n\
05-Jan-2023,0.6815,61.50,\n\
\n\
\n";

    #[test]
    fn parses_the_published_layout() {
        let p = parse_rba_f11(SAMPLE).unwrap();
        assert_eq!(p.skipped, 0);
        assert_eq!(
            p.rates,
            vec![
                FxRateInput {
                    date: "2023-01-03".into(),
                    rate: "0.6828".into(),
                    rate_micros: 682_800
                },
                FxRateInput {
                    date: "2023-01-04".into(),
                    rate: "0.6809".into(),
                    rate_micros: 680_900
                },
                FxRateInput {
                    date: "2023-01-05".into(),
                    rate: "0.6815".into(),
                    rate_micros: 681_500
                },
            ]
        );
    }

    #[test]
    fn column_is_found_by_series_id_not_position() {
        let csv = "Series ID,FXRTWI,FXRCR,FXRUSD\n03-Jan-2023,61.40,4.6994,0.6828\n";
        let p = parse_rba_f11(csv).unwrap();
        assert_eq!(p.rates[0].rate, "0.6828");
    }

    #[test]
    fn tolerates_crlf_and_no_bom_and_a_different_metadata_block() {
        let csv =
            "Whatever\r\nNew metadata row,1\r\nSeries ID,FXRUSD\r\n29-Dec-2023,0.6819\r\n\r\n";
        let p = parse_rba_f11(csv).unwrap();
        assert_eq!(p.rates.len(), 1);
        assert_eq!(p.rates[0].date, "2023-12-29");
    }

    #[test]
    fn empty_and_text_cells_are_skipped_and_counted() {
        let csv = "Series ID,FXRUSD,FXRTWI\n\
03-Jan-2023,0.6828,1\n\
25-Dec-2023,CLOSED,1\n\
26-Dec-2023,,1\n\
27-Dec-2023,\n\
,,\n\
28-Dec-2023,0.6800,1\n";
        let p = parse_rba_f11(csv).unwrap();
        assert_eq!(p.rates.len(), 2);
        assert_eq!(p.skipped, 3);
    }

    #[test]
    fn a_blank_line_run_after_the_data_is_fine() {
        let csv = format!("Series ID,FXRUSD\n03-Jan-2023,0.6828\n{}", "\n".repeat(500));
        let p = parse_rba_f11(&csv).unwrap();
        assert_eq!((p.rates.len(), p.skipped), (1, 0));
    }

    #[test]
    fn refuses_a_file_with_no_series_id_row() {
        let err = parse_rba_f11("Title,A$1=USD\n03-Jan-2023,0.6828\n").unwrap_err();
        assert!(err.contains("Series ID"), "{err}");
        assert!(parse_rba_f11("").is_err());
    }

    #[test]
    fn refuses_a_file_with_no_fxrusd_column() {
        let err = parse_rba_f11("Series ID,FXRTWI,FXRCR\n03-Jan-2023,61.4,4.6\n").unwrap_err();
        assert!(err.contains("FXRUSD"), "{err}");
    }

    #[test]
    fn refuses_a_bad_date_naming_the_line() {
        let err =
            parse_rba_f11("Series ID,FXRUSD\n03-Jan-2023,0.6828\n31-Feb-2023,0.68\n").unwrap_err();
        assert!(err.contains("line 3"), "{err}");
        let err = parse_rba_f11("Series ID,FXRUSD\nyesterday,0.68\n").unwrap_err();
        assert!(err.contains("not a valid date"), "{err}");
    }

    #[test]
    fn refuses_too_many_decimals_zero_and_absurd_rates() {
        for bad in ["0.6828123", "0", "0.0", "-0.68", "101", "1e-1", "0.68.1"] {
            let csv = format!("Series ID,FXRUSD\n03-Jan-2023,{bad}\n");
            assert!(parse_rba_f11(&csv).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn a_repeated_date_keeps_the_last_value() {
        let p =
            parse_rba_f11("Series ID,FXRUSD\n03-Jan-2023,0.6828\n03-Jan-2023,0.7000\n").unwrap();
        assert_eq!(p.rates.len(), 1);
        assert_eq!(p.rates[0].rate_micros, 700_000);
        let p = parse_rba_f11(
            "Series ID,FXRUSD\n03-Jan-2023,0.6828\n04-Jan-2023,0.69\n03-Jan-2023,0.7000\n",
        )
        .unwrap();
        assert_eq!(p.rates.len(), 2);
        assert_eq!(p.rates[0].rate_micros, 700_000);
    }

    #[test]
    fn quoted_cells_are_split_correctly() {
        let csv = "\"Series ID\",\"FXRUSD\"\n\"03-Jan-2023\",\"0.6828\"\n";
        assert_eq!(parse_rba_f11(csv).unwrap().rates.len(), 1);
    }

    #[test]
    fn rate_micros_parses_exactly() {
        assert_eq!(parse_rate_micros("0.6828"), Ok(682_800));
        assert_eq!(parse_rate_micros("0.682801"), Ok(682_801));
        assert_eq!(parse_rate_micros("1"), Ok(1_000_000));
        assert_eq!(parse_rate_micros(" 1.5 "), Ok(1_500_000));
        assert_eq!(parse_rate_micros(".5"), Ok(500_000));
        assert_eq!(parse_rate_micros("100"), Ok(100_000_000));
        assert!(parse_rate_micros("100.000001").is_err());
        assert!(parse_rate_micros("").is_err());
        assert!(parse_rate_micros(".").is_err());
    }

    #[test]
    fn pair_validation() {
        assert_eq!(validate_pair("audusd"), Ok("AUDUSD"));
        assert_eq!(validate_pair(" AUDUSD "), Ok("AUDUSD"));
        assert!(validate_pair("AUDNZD").unwrap_err().contains("unsupported"));
    }

    #[test]
    fn converts_usd_to_aud_with_integer_math() {
        // 100.00 USD at 0.6828 USD/AUD = 146.4558… AUD.
        assert_eq!(usd_cents_to_aud_cents(10_000, 682_800), 14_646);
        // At parity nothing changes.
        assert_eq!(usd_cents_to_aud_cents(12_345, 1_000_000), 12_345);
        assert_eq!(usd_cents_to_aud_cents(0, 682_800), 0);
        // 0.50 AUD/USD doubles.
        assert_eq!(usd_cents_to_aud_cents(1_001, 500_000), 2_002);
    }

    #[test]
    fn rounds_half_away_from_zero() {
        // 1 USD cent at 2.0 = 0.5 AUD cent → 1; -1 → -1.
        assert_eq!(usd_cents_to_aud_cents(1, 2_000_000), 1);
        assert_eq!(usd_cents_to_aud_cents(-1, 2_000_000), -1);
        // 1 USD cent at 3.0 = 0.333… → 0.
        assert_eq!(usd_cents_to_aud_cents(1, 3_000_000), 0);
        assert_eq!(usd_cents_to_aud_cents(-1, 3_000_000), 0);
        // 3 USD cents at 2.0 = 1.5 → 2; -3 → -2.
        assert_eq!(usd_cents_to_aud_cents(3, 2_000_000), 2);
        assert_eq!(usd_cents_to_aud_cents(-3, 2_000_000), -2);
    }

    #[test]
    fn negatives_mirror_positives() {
        for usd in [1, 7, 99, 10_000, 123_456_789] {
            assert_eq!(
                usd_cents_to_aud_cents(-usd, 682_800),
                -usd_cents_to_aud_cents(usd, 682_800)
            );
        }
        assert_eq!(usd_cents_to_aud_cents(-10_000, 682_800), -14_646);
    }

    #[test]
    fn large_amounts_do_not_overflow() {
        let aud = usd_cents_to_aud_cents(i64::MAX / 2, 682_800);
        assert!(aud > i64::MAX / 2);
    }
}
