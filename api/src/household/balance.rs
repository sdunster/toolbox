//! Balance checks: a balance someone read off a statement ("on 31 March the
//! account stood at …"), compared with what the imported transactions say.
//! The comparison is derived on every read, never stored, so it is always
//! about the transactions as they are now.
//!
//! A balance is the account's closing balance on its day, signed from the
//! account's perspective like every amount (money owed is negative).
//!
//! [`evaluate`] has two ways to work out what the balance should be:
//!
//! 1. **The export's own running balance**, when the account's last
//!    transaction on or before the day carries one (NAB's always does).
//! 2. **The previous recorded balance plus the transactions since**, for
//!    exports with no running balance — the first check of such an account
//!    has nothing to be compared with and anchors the later ones.
//!
//! Either way the days in between must be covered by imports without a gap:
//! a balance is never called wrong because of transactions nobody has
//! imported yet.

use crate::db;
use crate::household::statement::fmt_cents;

/// Longest note on a balance check.
pub const MAX_NOTE_LEN: usize = 200;
/// The largest balance accepted, either sign ($100 billion).
pub const MAX_BALANCE_CENTS: i64 = 10_000_000_000_000;

/// `recordHouseholdBalance`'s input, checked: the canonical date and the
/// trimmed note. `latest_date` is the last day accepted (tomorrow in UTC, so
/// "today" works in every timezone).
pub fn validate_check(
    date: &str,
    balance_cents: i64,
    note: Option<&str>,
    latest_date: &str,
) -> Result<(String, Option<String>), String> {
    let date = crate::finance::validate_item_date(date)?;
    if date.as_str() > latest_date {
        return Err(format!("{date} is in the future"));
    }
    if balance_cents.abs() > MAX_BALANCE_CENTS {
        return Err("balanceCents is out of range".into());
    }
    let note = note.map(str::trim).filter(|s| !s.is_empty());
    if note.is_some_and(|n| n.chars().count() > MAX_NOTE_LEN) {
        return Err(format!(
            "note cannot be longer than {MAX_NOTE_LEN} characters"
        ));
    }
    Ok((date, note.map(str::to_string)))
}

/// What the transactions say about one recorded balance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluation {
    pub status: db::ReconciliationStatus,
    /// The balance the transactions give (absent when unchecked).
    pub expected_cents: Option<i64>,
    /// Why it's a mismatch or unchecked.
    pub detail: Option<String>,
}

fn unchecked(detail: String) -> Evaluation {
    Evaluation {
        status: db::ReconciliationStatus::Unchecked,
        expected_cents: None,
        detail: Some(detail),
    }
}

/// Evaluate one account's recorded balances.
///
/// - `checks`: `(date, balance_cents)`, oldest first, one per date;
/// - `txns`: the account's non-superseded transactions, oldest first
///   (`posted_key` order);
/// - `covered`: the account's merged import ranges
///   (`coverage::merge_ranges`).
///
/// Returns one [`Evaluation`] per check, in order.
pub fn evaluate(
    checks: &[(String, i64)],
    txns: &[db::HouseholdTxn],
    covered: &[(String, String)],
) -> Vec<Evaluation> {
    checks
        .iter()
        .enumerate()
        .map(|(i, (date, balance))| {
            let Some(range) = covered
                .iter()
                .find(|(s, e)| s.as_str() <= date.as_str() && date.as_str() <= e.as_str())
            else {
                return unchecked(format!("no import covers {date} yet"));
            };
            // Transactions dated on or before the day.
            let upto = txns.partition_point(|t| t.posted_date.as_str() <= date.as_str());
            let running = txns[..upto]
                .last()
                .filter(|t| t.posted_date.as_str() >= range.0.as_str())
                .and_then(|t| t.balance_after_cents);
            let expected = match running {
                Some(b) => b,
                None => {
                    // The previous recorded balance, if imports cover every
                    // day after it up to this one.
                    let anchor = i.checked_sub(1).map(|j| &checks[j]).filter(|(d, _)| {
                        super::coverage::day_after(d)
                            .is_some_and(|next| next.as_str() >= range.0.as_str())
                    });
                    let Some((anchor_date, anchor_balance)) = anchor else {
                        return unchecked(
                            "nothing to compare it with: the account's transactions carry no \
                             running balance, and there is no earlier recorded balance with \
                             imports covering every day since"
                                .into(),
                        );
                    };
                    let since =
                        txns.partition_point(|t| t.posted_date.as_str() <= anchor_date.as_str());
                    anchor_balance
                        + txns[since..upto]
                            .iter()
                            .map(|t| t.amount_cents)
                            .sum::<i64>()
                }
            };
            if expected == *balance {
                Evaluation {
                    status: db::ReconciliationStatus::Ok,
                    expected_cents: Some(expected),
                    detail: None,
                }
            } else {
                Evaluation {
                    status: db::ReconciliationStatus::Mismatch,
                    expected_cents: Some(expected),
                    detail: Some(format!(
                        "recorded {} but the transactions give {} (a difference of {})",
                        fmt_cents(*balance),
                        fmt_cents(expected),
                        fmt_cents(*balance - expected)
                    )),
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::ReconciliationStatus as S;

    fn txn(date: &str, amount: i64, bal: Option<i64>) -> db::HouseholdTxn {
        db::HouseholdTxn {
            id: "t".into(),
            instance_id: "i".into(),
            account_id: Some("a".into()),
            posted_date: date.into(),
            posted_key: format!("{date}#0000"),
            amount_cents: amount,
            currency: "AUD".into(),
            raw_description: String::new(),
            description_norm: String::new(),
            balance_after_cents: bal,
            bank_txn_type: None,
            bank_category: None,
            bank_merchant: None,
            fingerprint: String::new(),
            fingerprint_version: 1,
            occurrence_idx: 0,
            batch_id: "b".into(),
            line_no: 2,
            created_at: 0,
            superseded_at: None,
            superseded_by: None,
            manual: None,
            matched: None,
            enrichment: Default::default(),
            enrichment_version: 0,
        }
    }

    fn r(a: &str, b: &str) -> (String, String) {
        (a.into(), b.into())
    }

    fn c(date: &str, bal: i64) -> (String, i64) {
        (date.into(), bal)
    }

    #[test]
    fn validates() {
        let ok = validate_check("2026-03-31", -5, Some("  March statement "), "2026-04-01");
        assert_eq!(
            ok,
            Ok(("2026-03-31".into(), Some("March statement".into())))
        );
        assert_eq!(
            validate_check("2026-04-01", 0, Some(" "), "2026-04-01"),
            Ok(("2026-04-01".into(), None))
        );
        assert!(validate_check("2026-04-02", 0, None, "2026-04-01").is_err());
        assert!(validate_check("2026-4-1", 0, None, "2026-04-01").is_err());
        assert!(validate_check("2026-03-31", MAX_BALANCE_CENTS + 1, None, "2026-04-01").is_err());
        assert!(validate_check("2026-03-31", -MAX_BALANCE_CENTS - 1, None, "2026-04-01").is_err());
        let long = "x".repeat(MAX_NOTE_LEN + 1);
        assert!(validate_check("2026-03-31", 0, Some(&long), "2026-04-01").is_err());
    }

    #[test]
    fn running_balance_is_the_last_on_or_before_the_day() {
        let txns = [
            txn("2026-01-05", 1000, Some(1000)),
            txn("2026-01-09", -400, Some(600)),
            txn("2026-01-09", -100, Some(500)),
            txn("2026-01-20", 50, Some(550)),
        ];
        let covered = [r("2026-01-01", "2026-01-31")];
        let out = evaluate(
            &[
                c("2026-01-04", 0),
                c("2026-01-09", 500),
                c("2026-01-15", 600),
                c("2026-02-01", 550),
            ],
            &txns,
            &covered,
        );
        // Before the first transaction there's no balance to read.
        assert_eq!(out[0].status, S::Unchecked);
        assert_eq!(out[1].status, S::Ok);
        assert_eq!(out[1].expected_cents, Some(500));
        assert_eq!(out[2].status, S::Mismatch);
        assert_eq!(out[2].expected_cents, Some(500));
        assert!(out[2].detail.as_deref().unwrap().contains("1.00"));
        // A day no import covers is never called wrong.
        assert_eq!(out[3].status, S::Unchecked);
        assert!(out[3].detail.as_deref().unwrap().contains("2026-02-01"));
    }

    #[test]
    fn a_running_balance_from_before_a_gap_is_not_trusted() {
        let txns = [txn("2026-01-31", 1000, Some(1000))];
        let covered = [r("2026-01-01", "2026-01-31"), r("2026-03-01", "2026-03-31")];
        // February is missing, so January's last balance says nothing
        // about 2 March.
        let out = evaluate(&[c("2026-03-02", 1000)], &txns, &covered);
        assert_eq!(out[0].status, S::Unchecked);
    }

    #[test]
    fn without_running_balances_each_check_follows_the_one_before() {
        let txns = [
            txn("2026-01-05", -1000, None),
            txn("2026-01-31", -500, None),
            txn("2026-02-01", -200, None),
            txn("2026-02-10", 1700, None),
            txn("2026-03-05", -50, None),
        ];
        let covered = [r("2026-01-01", "2026-04-30")];
        let out = evaluate(
            &[
                c("2026-01-31", -1500),
                c("2026-02-28", 0),
                c("2026-03-31", -60),
                c("2026-04-01", -50),
            ],
            &txns,
            &covered,
        );
        // The first anchors the rest.
        assert_eq!(out[0].status, S::Unchecked);
        // Only transactions after the anchor's day count.
        assert_eq!(out[1].status, S::Ok);
        assert_eq!(out[1].expected_cents, Some(0));
        assert_eq!(out[2].status, S::Mismatch);
        assert_eq!(out[2].expected_cents, Some(-50));
        // Each is compared with the recorded balance before it, right or
        // wrong, so a discrepancy stays in its own interval.
        assert_eq!(out[3].expected_cents, Some(-60));
    }

    #[test]
    fn an_anchor_needs_unbroken_coverage() {
        let txns = [txn("2026-03-05", -50, None)];
        let gap = [r("2026-01-01", "2026-01-31"), r("2026-03-01", "2026-03-31")];
        let checks = [c("2026-01-31", 100), c("2026-03-31", 50)];
        assert_eq!(evaluate(&checks, &txns, &gap)[1].status, S::Unchecked);
        // An anchor on the day before the range starts is enough.
        let from_feb = [r("2026-02-01", "2026-03-31")];
        let out = evaluate(&checks, &txns, &from_feb);
        assert_eq!(out[0].status, S::Unchecked);
        assert_eq!(out[1].status, S::Ok);
    }
}
