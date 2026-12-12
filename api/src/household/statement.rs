//! What every bank-export parser produces, and the rules that apply to any
//! of them: amounts, the description normaliser, fingerprints, and the
//! running-balance chain. Pure — see `household::import` for the I/O.
//!
//! **Parsers never guess.** A parser turns one file into [`ParsedStatement`]
//! deterministically or refuses it with a message naming the line; amounts
//! and dates are never inferred by anything but code (CLAUDE.md's
//! "Household" entry).

use sha2::{Digest, Sha256};

/// Bumped whenever [`normalize_description`] or [`fingerprint`] changes —
/// stored on every transaction (`fingerprint_version`), because a change
/// gives existing rows different identities and needs a migration.
pub const FINGERPRINT_VERSION: u32 = 1;

/// One transaction row of a parsed export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedRow {
    /// 1-based line number in the file (the header is line 1).
    pub line_no: usize,
    /// The row's cells, verbatim.
    pub cells: Vec<String>,
    /// `YYYY-MM-DD`.
    pub posted_date: String,
    /// Signed, from the account's perspective (a purchase is negative).
    pub amount_cents: i64,
    /// The description as the bank wrote it.
    pub raw_description: String,
    /// The running balance after this row, if the export has one.
    pub balance_after_cents: Option<i64>,
    /// The bank's own transaction type (`EFTPOS DEBIT`), category and
    /// merchant name, where the export has them.
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub bank_merchant: Option<String>,
}

/// A row the parser deliberately left out, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExcludedRow {
    pub line_no: usize,
    /// The row's cells, verbatim — kept with the import like any other row.
    pub cells: Vec<String>,
    pub reason: String,
}

/// A whole parsed export: one account's rows, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedStatement {
    /// `PARSER_NAME`/`PARSER_VERSION` of the parser that produced it.
    pub parser: &'static str,
    pub parser_version: u32,
    /// The header row, verbatim.
    pub header: Vec<String>,
    /// The account number the file itself names, if it does (normalised
    /// like `household::normalize_account_number`).
    pub account_number: Option<String>,
    /// The currency the file says its amounts are in (ISO code), if it does.
    /// An import refuses a file whose currency isn't the account's.
    pub currency: Option<String>,
    /// Oldest first; within a day, in the order they happened.
    pub rows: Vec<ParsedRow>,
    pub excluded: Vec<ExcludedRow>,
    /// The last date this file is authoritative for, when the parser had to
    /// stop short of its newest row (e.g. NAB's not-yet-processed rows): the
    /// import's range ends here even though nothing may be dated on it.
    pub range_end_cap: Option<String>,
}

/// A decimal money string (`-1234.5`, `.04`, `+12`, `1,234.56`) → integer
/// cents. At most two decimal places; never via floating point.
pub fn parse_cents(raw: &str) -> Result<i64, String> {
    let s = raw.trim().replace(',', "");
    let bad = || format!("{:?} is not an amount", raw.trim());
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(&s)),
    };
    let (int_part, frac_part) = digits.split_once('.').unwrap_or((digits, ""));
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
        || frac_part.len() > 2
        || int_part.len() > 13
    {
        return Err(bad());
    }
    let int: i64 = if int_part.is_empty() {
        0
    } else {
        int_part.parse().map_err(|_| bad())?
    };
    let frac: i64 = match frac_part.len() {
        0 => 0,
        1 => frac_part.parse::<i64>().map_err(|_| bad())? * 10,
        _ => frac_part.parse().map_err(|_| bad())?,
    };
    let cents = int * 100 + frac;
    Ok(if negative { -cents } else { cents })
}

/// The description a fingerprint is computed over: uppercased, whitespace
/// collapsed, trimmed. Deliberately conservative — anything cleverer belongs
/// in enrichment, where it can change without changing identities.
pub fn normalize_description(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

/// A transaction's identity within its account when the export has no
/// stable id: sha256 over account, date, amount and normalised description
/// (first 32 hex digits). Identical same-day rows share it and are told apart
/// by `occurrence_idx`.
pub fn fingerprint(account_id: &str, posted_date: &str, amount_cents: i64, norm: &str) -> String {
    let mut h = Sha256::new();
    for part in [account_id, posted_date, &amount_cents.to_string(), norm] {
        h.update(part.as_bytes());
        h.update([0x1f]);
    }
    hex::encode(h.finalize())[..32].to_string()
}

/// Every row's `occurrence_idx`: how many earlier rows in `rows` (oldest
/// first) share its fingerprint.
pub fn occurrence_indexes(fingerprints: &[String]) -> Vec<u32> {
    let mut seen: std::collections::HashMap<&str, u32> = Default::default();
    fingerprints
        .iter()
        .map(|fp| {
            let n = seen.entry(fp.as_str()).or_insert(0);
            let idx = *n;
            *n += 1;
            idx
        })
        .collect()
}

/// The balances a statement implies, when every row has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BalanceChain {
    /// The balance before the first row.
    pub opening_cents: i64,
    /// The balance after the last row.
    pub closing_cents: i64,
}

/// Check the running balance: each row's balance must be the previous one
/// plus its amount. `Ok(None)` when the export has no balances (or no rows);
/// an error naming the first break otherwise — a file that doesn't add up is
/// refused, never half-trusted.
pub fn check_balance_chain(rows: &[ParsedRow]) -> Result<Option<BalanceChain>, String> {
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    if rows.iter().all(|r| r.balance_after_cents.is_none()) {
        return Ok(None);
    }
    let mut prev: Option<i64> = None;
    for r in rows {
        let Some(bal) = r.balance_after_cents else {
            return Err(format!("line {}: the balance is missing", r.line_no));
        };
        if let Some(p) = prev
            && p + r.amount_cents != bal
        {
            return Err(format!(
                "line {}: the running balance doesn't add up ({} + {} != {})",
                r.line_no,
                fmt_cents(p),
                fmt_cents(r.amount_cents),
                fmt_cents(bal)
            ));
        }
        prev = Some(bal);
    }
    let first_bal = first.balance_after_cents.unwrap_or_default();
    Ok(Some(BalanceChain {
        opening_cents: first_bal - first.amount_cents,
        closing_cents: prev.unwrap_or_default(),
    }))
}

/// `-1234` → `"-12.34"`, for messages.
pub fn fmt_cents(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let abs = cents.unsigned_abs();
    format!("{sign}{}.{:02}", abs / 100, abs % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Imported rows are told apart by this: a different value would insert
    /// every transaction of an overlapping file again.
    #[test]
    fn fingerprint_matches_a_known_value() {
        assert_eq!(
            fingerprint("acct", "2026-01-01", -450, "COFFEE"),
            "44eaabce2d7e3f9b44d1b3e79e7f7763"
        );
    }

    fn row(line_no: usize, amount: i64, bal: Option<i64>) -> ParsedRow {
        ParsedRow {
            line_no,
            cells: vec![],
            posted_date: "2026-01-01".into(),
            amount_cents: amount,
            raw_description: "X".into(),
            balance_after_cents: bal,
            bank_txn_type: None,
            bank_category: None,
            bank_merchant: None,
        }
    }

    #[test]
    fn cents() {
        assert_eq!(parse_cents("-50000.00"), Ok(-5_000_000));
        assert_eq!(parse_cents(".04"), Ok(4));
        assert_eq!(parse_cents(".00"), Ok(0));
        assert_eq!(parse_cents("1340483.9"), Ok(134_048_390));
        assert_eq!(parse_cents("-395"), Ok(-39_500));
        assert_eq!(parse_cents("0"), Ok(0));
        assert_eq!(parse_cents(" +1,234.5 "), Ok(123_450));
        for bad in ["", "-", ".", "1.234", "1e5", "12a", "--1", "1.-2"] {
            assert!(parse_cents(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fingerprints_and_occurrences() {
        let n = normalize_description("  card   purchase\tCoffee ");
        assert_eq!(n, "CARD PURCHASE COFFEE");
        let a = fingerprint("acct", "2026-01-01", -450, &n);
        assert_eq!(a.len(), 32);
        assert_eq!(a, fingerprint("acct", "2026-01-01", -450, &n));
        assert_ne!(a, fingerprint("acct", "2026-01-02", -450, &n));
        assert_ne!(a, fingerprint("other", "2026-01-01", -450, &n));
        assert_ne!(a, fingerprint("acct", "2026-01-01", 450, &n));
        let b = fingerprint("acct", "2026-01-01", -500, &n);
        assert_eq!(
            occurrence_indexes(&[a.clone(), b.clone(), a.clone(), a]),
            [0, 0, 1, 2]
        );
    }

    #[test]
    fn balance_chain() {
        let ok = [row(4, 100, Some(1100)), row(3, -50, Some(1050))];
        assert_eq!(
            check_balance_chain(&ok),
            Ok(Some(BalanceChain {
                opening_cents: 1000,
                closing_cents: 1050
            }))
        );
        let broken = [row(4, 100, Some(1100)), row(3, -50, Some(1000))];
        let err = check_balance_chain(&broken).unwrap_err();
        assert!(err.starts_with("line 3:"), "{err}");
        assert_eq!(check_balance_chain(&[row(2, 5, None)]), Ok(None));
        assert!(check_balance_chain(&[row(3, 5, Some(5)), row(2, 5, None)]).is_err());
        assert_eq!(fmt_cents(-1234), "-12.34");
        assert_eq!(fmt_cents(5), "0.05");
    }
}
