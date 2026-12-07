//! OFX, the format several card exports share — both spellings: OFX 1.x
//! SGML (a `KEY:VALUE` header, leaf elements with no closing tag) and
//! OFX 2.x XML (every element closed). One reader for both; what differs
//! per institution (which `<ORG>` it answers to, which elements a
//! transaction has) is a [`Spec`] in that institution's own module
//! (`apple`, `capital_one`).
//!
//! A transaction's elements are read as `(path, text)` leaves, an element
//! inside an aggregate named by its path (`CCACCTTO.ACCTID`). **An element
//! the spec doesn't list refuses the file** — nothing is silently dropped.
//!
//! Rows come out oldest first; a file in neither date order is refused. A
//! row's `line_no` is its position in the file plus one: SGML exports put
//! every transaction on one line, so a real line number wouldn't tell rows
//! apart. There is never a per-row balance (OFX has none), and none is
//! derived from `<LEDGERBAL>`: it is the balance when the file was made,
//! not known to be the sum of exactly the rows listed.

use chrono::NaiveDate;

use super::statement::{ParsedRow, ParsedStatement, parse_cents};

/// What one institution's OFX export looks like.
pub struct Spec {
    pub parser: &'static str,
    pub parser_version: u32,
    /// The element paths kept for each transaction, in this order — the
    /// row's cells. Must include `TRNTYPE`, `DTPOSTED`, `TRNAMT`, `FITID`
    /// and `NAME`, which every transaction must have.
    pub cells: &'static [&'static str],
}

const REQUIRED: [&str; 5] = ["TRNTYPE", "DTPOSTED", "TRNAMT", "FITID", "NAME"];

/// Whether `text` is an OFX file at all (any institution's, either
/// spelling).
pub fn detect(text: &str) -> bool {
    let t = text.strip_prefix('\u{feff}').unwrap_or(text).trim_start();
    t.starts_with("OFXHEADER")
        || t.starts_with("<OFX>")
        || t.starts_with("<?OFX")
        || (t.starts_with("<?xml") && t.contains("<OFX>"))
}

/// The markup, from `<OFX>` on.
pub fn markup(text: &str) -> Result<&str, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !detect(text) {
        return Err("not an OFX file".into());
    }
    Ok(&text[text.find("<OFX>").ok_or("the file has no <OFX> element")?..])
}

/// The institution an OFX file says it is from (`<ORG>`).
pub fn org(markup: &str) -> Option<&str> {
    leaf(markup, "ORG").filter(|o| !o.is_empty())
}

/// `20261205120000[0:GMT]`, `20261203000000.000` → `2026-12-05`: the date
/// as written, whatever time and zone follow it.
pub fn parse_date(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let bad = || format!("{s:?} is not an OFX date (expected e.g. 20261205120000)");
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
pub fn leaf<'a>(markup: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = markup.find(&open)? + open.len();
    let rest = &markup[start..];
    Some(rest[..rest.find('<').unwrap_or(rest.len())].trim())
}

/// The leaf elements of one block, in order, as `(path, text)`. An element
/// with no text that is followed by another opening tag is an aggregate and
/// prefixes its children's paths.
fn leaves(block: &str) -> Result<Vec<(String, &str)>, String> {
    let mut out = Vec::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut rest = block.trim();
    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix('<') else {
            return Err("text outside any element".into());
        };
        let close = after.find('>').ok_or("an unclosed tag")?;
        let tag = &after[..close];
        let body = &after[close + 1..];
        let end = body.find('<').unwrap_or(body.len());
        let text = body[..end].trim();
        let next = &body[end..];
        if let Some(name) = tag.strip_prefix('/') {
            // Closes an aggregate, or a leaf already recorded (XML).
            if stack.last() == Some(&name) {
                stack.pop();
            }
            if !text.is_empty() {
                return Err("text outside any element".into());
            }
        } else if text.is_empty() && !next.is_empty() && !next.starts_with("</") {
            stack.push(tag);
        } else {
            let mut path = stack.join(".");
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(tag);
            out.push((path, text));
        }
        rest = next;
    }
    Ok(out)
}

/// Read a statement out of `markup` (from [`markup`]) as `spec` describes.
/// Refuses a file with no currency or account, or with any transaction it
/// can't read — naming the transaction by its position.
pub fn parse_statement(markup: &str, spec: &Spec) -> Result<ParsedStatement, String> {
    let currency = leaf(markup, "CURDEF")
        .filter(|c| !c.is_empty())
        .ok_or("the file names no currency (CURDEF)")?
        .to_string();
    let account_number = match leaf(markup, "ACCTID").filter(|a| !a.is_empty()) {
        // The statement's own account comes before any transaction's.
        Some(raw) if markup.find("<ACCTID>") < markup.find("<STMTTRN>").or(Some(usize::MAX)) => {
            super::normalize_account_number(Some(raw))?
        }
        _ => return Err("the file names no account (ACCTID)".into()),
    };
    let cell = |name: &str| {
        spec.cells
            .iter()
            .position(|c| *c == name)
            .expect("a spec lists every required element")
    };
    let [ty, date, amount, fitid, name] = REQUIRED.map(cell);

    let mut newest_first: Vec<ParsedRow> = Vec::new();
    let mut rest = markup;
    while let Some(start) = rest.find("<STMTTRN>") {
        let position = newest_first.len() + 1;
        let at = |e: String| format!("transaction {position}: {e}");
        let body = &rest[start + "<STMTTRN>".len()..];
        let end = body
            .find("</STMTTRN>")
            .ok_or_else(|| at("has no closing </STMTTRN>".into()))?;
        let mut cells = vec![String::new(); spec.cells.len()];
        let mut seen = vec![false; spec.cells.len()];
        for (path, value) in leaves(&body[..end]).map_err(&at)? {
            let Some(i) = spec.cells.iter().position(|c| *c == path) else {
                return Err(at(format!(
                    "has an element this parser doesn't know, <{path}>"
                )));
            };
            if seen[i] {
                return Err(at(format!("has <{path}> twice")));
            }
            seen[i] = true;
            cells[i] = unescape(value);
        }
        let need = |i: usize| -> Result<&str, String> {
            if cells[i].is_empty() {
                Err(at(format!("has no {}", spec.cells[i])))
            } else {
                Ok(cells[i].as_str())
            }
        };
        let posted_date = parse_date(need(date)?).map_err(&at)?;
        let amount_cents = parse_cents(need(amount)?).map_err(&at)?;
        need(fitid)?;
        // The description is NAME; a MEMO is kept in the cells only.
        let raw_description = need(name)?.to_string();
        let bank_txn_type = Some(need(ty)?.to_string());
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

    // Exports list newest first. A file in neither order isn't one we know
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
        parser: spec.parser,
        parser_version: spec.parser_version,
        header: spec.cells.iter().map(|c| c.to_string()).collect(),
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

    #[test]
    fn dates() {
        assert_eq!(parse_date("20261205120000[0:GMT]").unwrap(), "2026-12-05");
        assert_eq!(parse_date("20261203000000.000").unwrap(), "2026-12-03");
        assert_eq!(parse_date("20260101").unwrap(), "2026-01-01");
        for bad in ["2026-12-05", "20261305120000", "202612", "", "2026120é"] {
            assert!(parse_date(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn leaves_of_both_spellings() {
        // SGML: no closing tags on leaves.
        assert_eq!(
            leaves("<TRNTYPE>DEBIT<TRNAMT>-1.00<NAME>A &amp; B").unwrap(),
            [
                ("TRNTYPE".to_string(), "DEBIT"),
                ("TRNAMT".to_string(), "-1.00"),
                ("NAME".to_string(), "A &amp; B"),
            ]
        );
        // XML: closed leaves, and an aggregate that prefixes its children.
        assert_eq!(
            leaves(
                "\n <TRNTYPE>DEBIT</TRNTYPE>\n <CCACCTTO>\n  <ACCTID>1234</ACCTID>\n \
                 </CCACCTTO>\n <MEMO></MEMO>\n"
            )
            .unwrap(),
            [
                ("TRNTYPE".to_string(), "DEBIT"),
                ("CCACCTTO.ACCTID".to_string(), "1234"),
                ("MEMO".to_string(), ""),
            ]
        );
        assert!(leaves("stray <A>1").is_err());
        assert!(leaves("<A>1</A> stray").is_err());
    }

    #[test]
    fn detects_either_spelling() {
        assert!(detect("OFXHEADER:100\nDATA:OFXSGML\n\n<OFX>"));
        assert!(detect(
            "<?xml version=\"1.0\" ?>\n<?OFX OFXHEADER=\"200\"?>\n<OFX>"
        ));
        assert!(!detect("<?xml version=\"1.0\" ?><html>"));
        assert!(!detect("Date,Amount\n"));
    }
}
