//! Capital One credit-card OFX exports (capitalone.com → the card → Download
//! Transactions, format OFX).
//!
//! Capital One offers CSV, OFX, QFX and QBO. Its three OFX-family files are
//! the **same file** (they differ only in the timestamp it was made), so any
//! of them is accepted. OFX is parsed rather than CSV because it has the
//! account id, the currency and an id per transaction; the CSV's only extra
//! is Capital One's own category, and its descriptions are the same.
//!
//! What the export looks like (checked against a real file, December 2026):
//!
//! - OFX 2.x XML, one element per line, every element closed. `<ORG>C1`,
//!   `<CURDEF>USD`, and `<ACCTID>` the **last four digits** of the primary
//!   card — all the file says about which account it is.
//! - One `<STMTTRN>` per transaction, **newest first**: `TRNTYPE`,
//!   `DTPOSTED` (the posted date, which dates the row), `DTUSER` (the day of
//!   the purchase, kept in the cells), `TRNAMT`, `FITID`, `NAME`, a `MEMO`
//!   that repeats the name, and `CCACCTTO.ACCTID` — the last four digits of
//!   the **card that was used**, which differs from the account's for an
//!   authorised user's card. It is kept in the cells.
//! - `TRNAMT` is signed from the account's perspective (a purchase is
//!   negative; a payment, a refund and a cash-back credit are positive).
//! - Descriptions are at most 25 characters in every format.
//! - No running balance; see `household::ofx` on `<LEDGERBAL>`.

use super::ofx;
use super::statement::ParsedStatement;

pub const PARSER_NAME: &str = "capital_one_ofx";
pub const PARSER_VERSION: u32 = 1;
/// The `institution` an account must have to take this parser's files.
pub const INSTITUTION: &str = "capital_one";

/// The `<ORG>` every Capital One export carries.
pub const ORG: &str = "C1";
/// The cells kept for each transaction, in this order.
const CELLS: [&str; 8] = [
    "TRNTYPE",
    "DTPOSTED",
    "DTUSER",
    "TRNAMT",
    "FITID",
    "NAME",
    "MEMO",
    "CCACCTTO.ACCTID",
];
const SPEC: ofx::Spec = ofx::Spec {
    parser: PARSER_NAME,
    parser_version: PARSER_VERSION,
    cells: &CELLS,
};

/// Parse a Capital One OFX export (or its identical QFX/QBO). Refuses any
/// other institution's OFX and a file with any transaction it can't read —
/// naming the transaction by its position.
pub fn parse(text: &str) -> Result<ParsedStatement, String> {
    let markup = ofx::markup(text)?;
    match ofx::org(markup) {
        Some(ORG) => {}
        Some(other) => {
            return Err(format!("this OFX file is from {other:?}, not Capital One"));
        }
        None => return Err("the OFX file doesn't say which institution it is from".into()),
    }
    ofx::parse_statement(markup, &SPEC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txn(
        ty: &str,
        posted: &str,
        user: &str,
        amount: &str,
        id: &str,
        name: &str,
        card: &str,
    ) -> String {
        format!(
            "<STMTTRN>\n   <TRNTYPE>{ty}</TRNTYPE>\n   <DTPOSTED>{posted}000000.000</DTPOSTED>\n   \
             <DTUSER>{user}000000.000</DTUSER>\n   <TRNAMT>{amount}</TRNAMT>\n   \
             <FITID>{id}</FITID>\n   <NAME>{name}</NAME>\n   <CCACCTTO>\n      \
             <ACCTID>{card}</ACCTID>\n   </CCACCTTO>\n   <MEMO>{name}</MEMO>\n</STMTTRN>\n"
        )
    }

    /// Synthetic, in Capital One's exact shape: XML, newest first, a second
    /// card, a payment, an escaped ampersand.
    fn sample() -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n\
<?OFX OFXHEADER=\"200\" VERSION=\"202\" SECURITY=\"NONE\" OLDFILEUID=\"NONE\" NEWFILEUID=\"NONE\"?>\n\
<OFX>\n<SIGNONMSGSRSV1>\n<SONRS>\n<STATUS>\n<CODE>0</CODE>\n<SEVERITY>INFO</SEVERITY>\n</STATUS>\n\
<DTSERVER>20260307015346.667</DTSERVER>\n<LANGUAGE>ENG</LANGUAGE>\n<FI>\n<ORG>C1</ORG>\n<FID>1001</FID>\n</FI>\n\
<INTU.BID>7492</INTU.BID>\n</SONRS>\n</SIGNONMSGSRSV1>\n<CREDITCARDMSGSRSV1>\n<CCSTMTTRNRS>\n<TRNUID>0</TRNUID>\n\
<CCSTMTRS>\n<CURDEF>USD</CURDEF>\n<CCACCTFROM>\n<ACCTID>1111</ACCTID>\n</CCACCTFROM>\n<BANKTRANLIST>\n\
<DTSTART>20260301000000.000</DTSTART>\n<DTEND>20260306000000.000</DTEND>\n{}{}{}</BANKTRANLIST>\n\
<LEDGERBAL>\n<BALAMT>-10.00</BALAMT>\n<DTASOF>20260307015346.667</DTASOF>\n</LEDGERBAL>\n\
</CCSTMTRS>\n</CCSTMTTRNRS>\n</CREDITCARDMSGSRSV1>\n</OFX>\n",
            txn(
                "DEBIT",
                "20260305",
                "20260304",
                "-25.00",
                "c3",
                "FISH &amp; CHIPS",
                "2222"
            ),
            txn(
                "CREDIT",
                "20260303",
                "20260303",
                "100.00",
                "c2",
                "EXAMPLE AUTOPAY PYMT",
                "1111"
            ),
            txn(
                "DEBIT",
                "20260301",
                "20260228",
                "-85.00",
                "c1",
                "EXAMPLE INSURANCE",
                "1111"
            ),
        )
    }

    #[test]
    fn parses_oldest_first() {
        let s = parse(&sample()).unwrap();
        assert_eq!(s.parser, "capital_one_ofx");
        // The statement's account, not the card on a transaction.
        assert_eq!(s.account_number.as_deref(), Some("1111"));
        assert_eq!(s.currency.as_deref(), Some("USD"));
        assert_eq!(s.header, CELLS);
        assert_eq!(s.rows.len(), 3);

        let first = &s.rows[0];
        assert_eq!(first.posted_date, "2026-03-01");
        assert_eq!(first.amount_cents, -8500);
        assert_eq!(first.raw_description, "EXAMPLE INSURANCE");
        // The purchase date and the card used are kept in the cells.
        assert_eq!(first.cells[2], "20260228000000.000");
        assert_eq!(first.cells[7], "1111");
        assert_eq!(first.line_no, 4);

        assert_eq!(s.rows[1].amount_cents, 10_000);
        assert_eq!(s.rows[1].bank_txn_type.as_deref(), Some("CREDIT"));

        let last = &s.rows[2];
        assert_eq!(last.raw_description, "FISH & CHIPS");
        assert_eq!(last.cells[7], "2222");
        assert_eq!(last.balance_after_cents, None);
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        let s = sample();
        let other = s.replace("<ORG>C1</ORG>", "<ORG>Apple Card</ORG>");
        assert!(parse(&other).unwrap_err().contains("not Capital One"));
        for (from, to, want) in [
            (
                "<TRNAMT>100.00</TRNAMT>",
                "<TRNAMT></TRNAMT>",
                "transaction 2: has no TRNAMT",
            ),
            ("<FITID>c1</FITID>", "", "transaction 3: has no FITID"),
            (
                "<NAME>FISH &amp; CHIPS</NAME>",
                "<NAME>X</NAME><SIC>5812</SIC>",
                "<SIC>",
            ),
            ("<CURDEF>USD</CURDEF>", "", "no currency"),
            (
                "<CCACCTFROM>\n<ACCTID>1111</ACCTID>\n</CCACCTFROM>",
                "",
                "no account",
            ),
            ("<DTPOSTED>20260303", "<DTPOSTED>20260309", "date order"),
        ] {
            let text = s.replacen(from, to, 1);
            assert_ne!(text, s, "{from} not found");
            let err = parse(&text).unwrap_err();
            assert!(err.contains(want), "{from}: {err}");
        }
    }
}
