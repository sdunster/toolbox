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
//! The reading itself is `household::ofx`'s; the `header` names the cells
//! kept for each row.

use super::ofx;
use super::statement::ParsedStatement;

pub const PARSER_NAME: &str = "apple_card_ofx";
pub const PARSER_VERSION: u32 = 1;
/// The `institution` an account must have to take this parser's files.
pub const INSTITUTION: &str = "apple";

/// The `<ORG>` every Apple Card export carries.
pub const ORG: &str = "Apple Card";
/// The cells kept for each transaction, in this order.
const CELLS: [&str; 6] = ["TRNTYPE", "DTPOSTED", "TRNAMT", "FITID", "NAME", "MEMO"];
const SPEC: ofx::Spec = ofx::Spec {
    parser: PARSER_NAME,
    parser_version: PARSER_VERSION,
    cells: &CELLS,
};

/// Parse an Apple Card OFX export. Refuses any other institution's OFX, the
/// QFX/QBO variant, and a file with any transaction it can't read — naming
/// the transaction by its position.
pub fn parse(text: &str) -> Result<ParsedStatement, String> {
    let markup = ofx::markup(text)?;
    match ofx::org(markup) {
        Some(ORG) => {}
        Some(other) => {
            return Err(format!("this OFX file is from {other:?}, not Apple Card"));
        }
        None => return Err("the OFX file doesn't say which institution it is from".into()),
    }
    if markup.contains("<INTU.BID>") {
        return Err(
            "this is Apple Card's QFX/QBO variant, which cuts every description to 32 \
             characters; export the same range as OFX instead"
                .into(),
        );
    }
    ofx::parse_statement(markup, &SPEC)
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
        assert!(parse(&other).unwrap_err().contains("not Apple Card"));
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
}
