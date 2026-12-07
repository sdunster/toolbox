//! Apple Card OFX exports (Wallet → Apple Card → Card Balance → Export
//! Transactions, or card.apple.com → Statements, format OFX).
//!
//! Apple offers four formats. OFX is the one parsed because it alone has
//! everything an import checks: the account id, the currency, an id per
//! transaction and the **full** description. QFX and QBO are the same file
//! with every description cut to 32 characters — they would give the same
//! transaction a different identity, so they are refused by name. CSV has
//! Apple's category but no account id or transaction ids.
//!
//! What the export looks like (checked against a real file, December 2026):
//!
//! - OFX 1.x SGML: a `KEY:VALUE` header block, then one long line of markup
//!   in which leaf elements have no closing tag (`<TRNAMT>-62.67<FITID>…`).
//!   `<ORG>Apple Card`, `<CURDEF>USD`, `<ACCTID>` a truncated UUID.
//! - One `<STMTTRN>` per transaction, **newest first**, each exactly
//!   `TRNTYPE`, `DTPOSTED`, `TRNAMT`, `FITID`, `NAME` (a `MEMO` is accepted).
//! - `DTPOSTED` is the **clearing** date as `YYYYMMDD120000[0:GMT]`; the
//!   date is taken as written. The purchase date is only in the CSV.
//! - `TRNAMT` is signed from the account's perspective (a purchase is
//!   negative, a payment positive), always two decimals.
//! - `&amp;` and friends are markup escapes and are decoded.
//! - There is **no running balance**. `<LEDGERBAL>` is one closing figure as
//!   Apple had it when the file was made; it isn't known to be the sum of
//!   exactly the rows listed, so no per-row balance is derived from it — an
//!   import of this format reconciles as `unchecked`, and a balance read off
//!   a statement (`recordHouseholdBalance`) is what checks the account.
//!
//! A row's `line_no` is its position in the file plus one (the markup is a
//! single line, so a real line number would be the same for every row); the
//! `header` names the cells kept for each row.

use chrono::NaiveDate;

use super::statement::{ParsedRow, ParsedStatement, parse_cents};

pub const PARSER_NAME: &str = "apple_card_ofx";
pub const PARSER_VERSION: u32 = 1;
/// The `institution` an account must have to take this parser's files.
pub const INSTITUTION: &str = "apple";

/// The `<ORG>` every Apple Card export carries.
const ORG: &str = "Apple Card";
/// The cells kept for each transaction, in this order.
const CELLS: [&str; 6] = ["TRNTYPE", "DTPOSTED", "TRNAMT", "FITID", "NAME", "MEMO"];

/// Whether `text` is an OFX file at all (any institution's).
pub fn detect(text: &str) -> bool {
    let t = text.strip_prefix('\u{feff}').unwrap_or(text).trim_start();
    t.starts_with("OFXHEADER") || t.starts_with("<OFX>") || t.starts_with("<?OFX")
}

/// `20261205120000[0:GMT]` → `2026-12-05`: the date as written.
pub fn parse_date(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let bad = || format!("{s:?} is not an OFX date (expected e.g. 20261205120000[0:GMT])");
    let digits = s.get(..8).ok_or_else(bad)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    NaiveDate::parse_from_str(digits, "%Y%m%d")
        .map(|d| d.format("%Y-%m-%d").to_string())
        .map_err(|_| bad())
}

fn unescape(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The text of the first `<TAG>` in `markup`, up to the next tag.
fn leaf<'a>(markup: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = markup.find(&open)? + open.len();
    let rest = &markup[start..];
    Some(rest[..rest.find('<').unwrap_or(rest.len())].trim())
}

/// The leaf elements of one block, in order: `(tag, text)`. Closing tags
/// are skipped.
fn leaves(block: &str) -> Result<Vec<(&str, &str)>, String> {
    let mut out = Vec::new();
    let mut rest = block.trim();
    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix('<') else {
            return Err("text outside any element".into());
        };
        let close = after.find('>').ok_or("an unclosed tag")?;
        let tag = &after[..close];
        let body = &after[close + 1..];
        let end = body.find('<').unwrap_or(body.len());
        if !tag.starts_with('/') {
            out.push((tag, body[..end].trim()));
        }
        rest = body[end..].trim_start();
    }
    Ok(out)
}

/// Parse an Apple Card OFX export. Refuses any other institution's OFX, the
/// QFX/QBO variant, and a file with any transaction it can't read — naming
/// the transaction by its position.
pub fn parse(text: &str) -> Result<ParsedStatement, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !detect(text) {
        return Err("not an OFX file".into());
    }
    let markup = &text[text.find("<OFX>").ok_or("the file has no <OFX> element")?..];
    match leaf(markup, "ORG") {
        Some(ORG) => {}
        Some(other) => {
            return Err(format!(
                "this OFX file is from {other:?}; only Apple Card OFX exports are supported so far"
            ));
        }
        None => return Err("the OFX file doesn't say which institution it is from".into()),
    }
    if markup.contains("<INTU.BID>") {
        return Err(
            "this is the QFX/QBO variant, which cuts every description to 32 characters; \
             export the same range as OFX instead"
                .into(),
        );
    }
    let currency = leaf(markup, "CURDEF")
        .filter(|c| !c.is_empty())
        .ok_or("the file names no currency (CURDEF)")?
        .to_string();
    let account_number = match leaf(markup, "ACCTID").filter(|a| !a.is_empty()) {
        Some(raw) => super::normalize_account_number(Some(raw))?,
        None => return Err("the file names no account (ACCTID)".into()),
    };

    let mut newest_first: Vec<ParsedRow> = Vec::new();
    let mut rest = markup;
    while let Some(start) = rest.find("<STMTTRN>") {
        let position = newest_first.len() + 1;
        let at = |e: String| format!("transaction {position}: {e}");
        let body = &rest[start + "<STMTTRN>".len()..];
        let end = body
            .find("</STMTTRN>")
            .ok_or_else(|| at("has no closing </STMTTRN>".into()))?;
        let mut cells = vec![String::new(); CELLS.len()];
        let mut seen = [false; CELLS.len()];
        for (tag, value) in leaves(&body[..end]).map_err(&at)? {
            let Some(i) = CELLS.iter().position(|c| *c == tag) else {
                return Err(at(format!(
                    "has an element this parser doesn't know, <{tag}>"
                )));
            };
            if seen[i] {
                return Err(at(format!("has <{tag}> twice")));
            }
            seen[i] = true;
            cells[i] = unescape(value);
        }
        let need = |i: usize| -> Result<&str, String> {
            if cells[i].is_empty() {
                Err(at(format!("has no {}", CELLS[i])))
            } else {
                Ok(cells[i].as_str())
            }
        };
        let posted_date = parse_date(need(1)?).map_err(&at)?;
        let amount_cents = parse_cents(need(2)?).map_err(&at)?;
        need(3)?;
        // Apple puts the description in NAME; a MEMO, if there ever is one,
        // is kept in the cells but is not the description.
        let raw_description = need(4)?.to_string();
        let bank_txn_type = Some(need(0)?.to_string());
        newest_first.push(ParsedRow {
            line_no: position + 1,
            cells,
            posted_date,
            amount_cents,
            raw_description,
            balance_after_cents: None,
            bank_txn_type,
            bank_category: None,
            bank_merchant: None,
        });
        rest = &body[end + "</STMTTRN>".len()..];
    }

    // Apple lists newest first. A file in neither order isn't one we know
    // how to put back in the order things happened.
    let descending = newest_first
        .windows(2)
        .all(|w| w[0].posted_date >= w[1].posted_date);
    let ascending = newest_first
        .windows(2)
        .all(|w| w[0].posted_date <= w[1].posted_date);
    let rows: Vec<ParsedRow> = if descending {
        newest_first.into_iter().rev().collect()
    } else if ascending {
        newest_first
    } else {
        return Err("the transactions are not in date order".into());
    };

    Ok(ParsedStatement {
        parser: PARSER_NAME,
        parser_version: PARSER_VERSION,
        header: CELLS.iter().map(|c| c.to_string()).collect(),
        account_number,
        currency: Some(currency),
        rows,
        excluded: Vec::new(),
        range_end_cap: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::household::statement::check_balance_chain;

    const HEADER: &str = "OFXHEADER:100\nDATA:OFXSGML\nVERSION:102\nSECURITY:NONE\nENCODING:USASCII\nCHARSET:1252\nCOMPRESSION:NONE\nOLDFILEUID:NONE\nNEWFILEUID:NONE\n\n";

    /// Synthetic, in Apple's exact shape: newest first, unclosed leaves, an
    /// escaped ampersand, a payment, and two identical same-day purchases.
    fn sample() -> String {
        format!(
            "{HEADER}<OFX><SIGNONMSGSRSV1><SONRS><STATUS><CODE>0<SEVERITY>INFO</STATUS>\
<DTSERVER>20260307120000[0:GMT]<LANGUAGE>ENG<FI><ORG>Apple Card<FID>18940</FI></SONRS></SIGNONMSGSRSV1>\
<CREDITCARDMSGSRSV1><CCSTMTTRNRS><TRNUID>0<STATUS><CODE>0<SEVERITY>INFO</STATUS><CCSTMTRS><CURDEF>USD\
<CCACCTFROM><ACCTID>0a1b2c3d-4e5f-6071-829</CCACCTFROM><BANKTRANLIST>\
<DTSTART>20260301120000[0:GMT]<DTEND>20260305120000[0:GMT]\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260305120000[0:GMT]<TRNAMT>-12.50<FITID>aaaa-0004<NAME>FISH &amp; CHIPS MAIN ST EXAMPLETOWN 2000 AUS</STMTTRN>\
<STMTTRN><TRNTYPE>PAYMENT<DTPOSTED>20260304120000[0:GMT]<TRNAMT>100.00<FITID>aaaa-0003<NAME>ACH DEPOSIT INTERNET TRANSFER FROM ACCOUNT ENDING IN 0000</STMTTRN>\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260301120000[0:GMT]<TRNAMT>-4.00<FITID>aaaa-0002<NAME>EXAMPLE CAFE</STMTTRN>\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260301120000[0:GMT]<TRNAMT>-4.00<FITID>aaaa-0001<NAME>EXAMPLE CAFE</STMTTRN>\
</BANKTRANLIST><LEDGERBAL><BALAMT>-20.50<DTASOF>20260305120000[0:GMT]</LEDGERBAL>\
<AVAILBAL><BALAMT>979.50<DTASOF>20260305120000[0:GMT]</AVAILBAL></CCSTMTRS></CCSTMTTRNRS></CREDITCARDMSGSRSV1></OFX>\n"
        )
    }

    #[test]
    fn parses_oldest_first() {
        let s = parse(&sample()).unwrap();
        assert_eq!(s.parser, "apple_card_ofx");
        assert_eq!(s.account_number.as_deref(), Some("0a1b2c3d4e5f6071829"));
        assert_eq!(s.currency.as_deref(), Some("USD"));
        assert_eq!(s.rows.len(), 4);
        assert!(s.excluded.is_empty());
        assert_eq!(s.range_end_cap, None);
        assert_eq!(s.header, CELLS);

        let first = &s.rows[0];
        assert_eq!(first.posted_date, "2026-03-01");
        assert_eq!(first.amount_cents, -400);
        assert_eq!(first.cells[3], "aaaa-0001");
        // Position 4 in the file, plus one.
        assert_eq!(first.line_no, 5);
        assert_eq!(s.rows[1].cells[3], "aaaa-0002");

        assert_eq!(s.rows[2].amount_cents, 10_000);
        assert_eq!(s.rows[2].bank_txn_type.as_deref(), Some("PAYMENT"));

        let last = &s.rows[3];
        assert_eq!(
            last.raw_description,
            "FISH & CHIPS MAIN ST EXAMPLETOWN 2000 AUS"
        );
        assert_eq!(last.line_no, 2);
        assert_eq!(last.balance_after_cents, None);
        assert_eq!(last.cells[5], "");

        // No running balance: nothing to chain, nothing invented.
        assert_eq!(check_balance_chain(&s.rows).unwrap(), None);
    }

    #[test]
    fn line_numbers_are_unique() {
        let s = parse(&sample()).unwrap();
        let mut lines: Vec<usize> = s.rows.iter().map(|r| r.line_no).collect();
        lines.sort_unstable();
        assert_eq!(lines, [2, 3, 4, 5]);
    }

    #[test]
    fn refuses_qfx_and_other_institutions() {
        let qfx = sample().replace("</FI>", "</FI><INTU.BID>18940");
        assert!(parse(&qfx).unwrap_err().contains("QFX/QBO"));
        let other = sample().replace("<ORG>Apple Card", "<ORG>Some Bank");
        assert!(parse(&other).unwrap_err().contains("only Apple Card"));
        assert!(parse("Date,Amount\n").unwrap_err().contains("not an OFX"));
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        let s = sample();
        for (from, to, want) in [
            ("<TRNAMT>-12.50", "<TRNAMT>-12.505", "transaction 1"),
            ("<TRNAMT>100.00", "", "transaction 2: has no TRNAMT"),
            ("<FITID>aaaa-0002", "", "transaction 3: has no FITID"),
            (
                "<DTPOSTED>20260304120000[0:GMT]",
                "<DTPOSTED>20261304120000[0:GMT]",
                "transaction 2",
            ),
            ("<CURDEF>USD", "", "no currency"),
            (
                "<CCACCTFROM><ACCTID>0a1b2c3d-4e5f-6071-829</CCACCTFROM>",
                "",
                "no account",
            ),
        ] {
            let text = s.replacen(from, to, 1);
            assert_ne!(text, s, "{from} not found");
            let err = parse(&text).unwrap_err();
            assert!(err.contains(want), "{from}: {err}");
        }
        // An element the parser doesn't know is refused, not ignored.
        let extra = s.replacen(
            "<NAME>EXAMPLE CAFE</STMTTRN>",
            "<NAME>EXAMPLE CAFE<SIC>5812</STMTTRN>",
            1,
        );
        assert!(parse(&extra).unwrap_err().contains("<SIC>"));
        // Neither oldest- nor newest-first.
        let jumbled = s.replacen("20260304120000", "20260306120000", 1);
        assert!(parse(&jumbled).unwrap_err().contains("date order"));
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("20261205120000[0:GMT]").unwrap(), "2026-12-05");
        assert_eq!(parse_date("20260101").unwrap(), "2026-01-01");
        for bad in ["2026-12-05", "20261305120000", "202612", "", "2026120é"] {
            assert!(parse_date(bad).is_err(), "{bad}");
        }
    }
}
