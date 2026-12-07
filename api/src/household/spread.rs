//! Spreads: a payment that covers a stretch of days — a year's insurance, a
//! quarter's power in arrears — counted over those days instead of all on
//! the day it was paid. Pure — no I/O.
//!
//! A spread is two inclusive dates ([`TxnSpread`]), independent of the
//! posted date, so it can run forward from the payment, back from it, or
//! anywhere else. It is given either as those dates or as a number of
//! months from the posted date ([`SpreadSpec`], forward unless `backward`)
//! and is always stored on a transaction as dates; only a rule keeps the
//! months, resolved against each transaction it is applied to.
//!
//! **Pro rata by day, in integer cents.** [`share`] is the difference of a
//! cumulative figure — `round(total × days so far ÷ total days)` — so the
//! shares of any way of cutting a spread into stretches add up to the
//! payment exactly, whatever the rounding.

use chrono::{Datelike, Months, NaiveDate};

use crate::db::{SpreadSpec, TxnEnrichment, TxnSpread};

/// The longest a spread may run, in days: three years, a guard against a
/// mistyped year rather than a limit anything real reaches.
pub const MAX_SPREAD_DAYS: i64 = 1096;
/// The longest a spread given in months may run.
pub const MAX_SPREAD_MONTHS: u32 = 36;

const FMT: &str = "%Y-%m-%d";

fn date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, FMT).ok()
}

fn canonical(raw: &str, field: &str) -> Result<NaiveDate, String> {
    let s = raw.trim();
    date(s)
        .filter(|d| d.format(FMT).to_string() == s)
        .ok_or_else(|| format!("spread {field} {s:?} is not a valid date (expected YYYY-MM-DD)"))
}

fn checked(from: NaiveDate, to: NaiveDate) -> Result<TxnSpread, String> {
    let days = (to - from).num_days() + 1;
    if days < 2 {
        return Err("a spread covers at least two days, from on or before to".into());
    }
    if days > MAX_SPREAD_DAYS {
        return Err(format!(
            "a spread covers at most {MAX_SPREAD_DAYS} days (three years)"
        ));
    }
    Ok(TxnSpread {
        from: from.format(FMT).to_string(),
        to: to.format(FMT).to_string(),
    })
}

/// Check a spread's own shape, without resolving it: dates must be real and
/// in order, months 1 to [`MAX_SPREAD_MONTHS`].
pub fn validate_spec(spec: &SpreadSpec) -> Result<SpreadSpec, String> {
    match spec {
        SpreadSpec::Dates(d) => Ok(SpreadSpec::Dates(checked(
            canonical(&d.from, "from")?,
            canonical(&d.to, "to")?,
        )?)),
        SpreadSpec::Months { months, .. } => {
            if !(1..=MAX_SPREAD_MONTHS).contains(months) {
                return Err(format!("a spread is 1 to {MAX_SPREAD_MONTHS} months"));
            }
            Ok(spec.clone())
        }
    }
}

/// The days a spread covers for a transaction posted on `posted_date`.
/// Months run forward from that day (12 months from 14 March end on 13
/// March), or back to it when `backward` (12 months ending on 14 March
/// start on 15 March the year before).
pub fn resolve(spec: &SpreadSpec, posted_date: &str) -> Result<TxnSpread, String> {
    match validate_spec(spec)? {
        SpreadSpec::Dates(d) => Ok(d),
        SpreadSpec::Months { months, backward } => {
            let posted = date(posted_date)
                .ok_or_else(|| format!("{posted_date:?} is not a date to spread from"))?;
            let out_of_range = || "the spread runs outside the calendar".to_string();
            let one_day = chrono::Duration::days(1);
            let (from, to) = if backward {
                let start = posted
                    .checked_sub_months(Months::new(months))
                    .ok_or_else(out_of_range)?;
                (start + one_day, posted)
            } else {
                let end = posted
                    .checked_add_months(Months::new(months))
                    .ok_or_else(out_of_range)?;
                (posted, end - one_day)
            };
            checked(from, to)
        }
    }
}

/// How many days a spread covers (0 for one that isn't two real dates).
pub fn total_days(s: &TxnSpread) -> i64 {
    match (date(&s.from), date(&s.to)) {
        (Some(f), Some(t)) if t >= f => (t - f).num_days() + 1,
        _ => 0,
    }
}

/// `total × k ÷ days`, rounded half away from zero.
fn cumulative(total: i64, k: i64, days: i64) -> i64 {
    let n = i128::from(total) * i128::from(k);
    let d = i128::from(days);
    let half = d / 2;
    let q = if n >= 0 {
        (n + half) / d
    } else {
        (n - half) / d
    };
    q as i64
}

/// The part of `total` that falls on the spread's days within `lo..=hi`.
/// Zero when they don't overlap. Shares of adjoining stretches add up: the
/// whole spread's is `total` exactly.
pub fn share(total: i64, s: &TxnSpread, lo: &str, hi: &str) -> i64 {
    let days = total_days(s);
    let (Some(from), Some(to), Some(lo), Some(hi)) =
        (date(&s.from), date(&s.to), date(lo), date(hi))
    else {
        return 0;
    };
    let (first, last) = (from.max(lo), to.min(hi));
    if days == 0 || first > last {
        return 0;
    }
    // Days of the spread before `first`, and up to and including `last`.
    let before = (first - from).num_days();
    let through = (last - from).num_days() + 1;
    cumulative(total, through, days) - cumulative(total, before, days)
}

/// One calendar month's stretch of a spread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stretch {
    /// The first and last of the spread's days in the month, inclusive.
    pub from: String,
    pub to: String,
}

/// The spread's days within `lo..=hi`, cut at each month's end, oldest
/// first. Empty when they don't overlap.
pub fn stretches(s: &TxnSpread, lo: &str, hi: &str) -> Vec<Stretch> {
    let (Some(from), Some(to), Some(lo), Some(hi)) =
        (date(&s.from), date(&s.to), date(lo), date(hi))
    else {
        return Vec::new();
    };
    let (mut first, last) = (from.max(lo), to.min(hi));
    let mut out = Vec::new();
    while first <= last {
        let next_month = if first.month() == 12 {
            NaiveDate::from_ymd_opt(first.year() + 1, 1, 1)
        } else {
            NaiveDate::from_ymd_opt(first.year(), first.month() + 1, 1)
        };
        let Some(next_month) = next_month else { break };
        let end = (next_month - chrono::Duration::days(1)).min(last);
        out.push(Stretch {
            from: first.format(FMT).to_string(),
            to: end.format(FMT).to_string(),
        });
        first = next_month;
    }
    out
}

/// The first and last day any spread of a transaction covers — its own and
/// its split parts' — or `None` when nothing of it is spread.
pub fn bounds(e: &TxnEnrichment) -> Option<(String, String)> {
    let parts = e
        .splits
        .iter()
        .filter_map(|p| p.values.spread.as_ref().and_then(SpreadSpec::dates));
    let all: Vec<&TxnSpread> = e.spread.iter().chain(parts).collect();
    let from = all.iter().map(|s| s.from.as_str()).min()?;
    let to = all.iter().map(|s| s.to.as_str()).max()?;
    Some((from.to_string(), to.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dates(from: &str, to: &str) -> TxnSpread {
        TxnSpread {
            from: from.into(),
            to: to.into(),
        }
    }

    fn months(months: u32, backward: bool) -> SpreadSpec {
        SpreadSpec::Months { months, backward }
    }

    #[test]
    fn months_run_forward_from_the_posted_date_by_default() {
        assert_eq!(
            resolve(&months(12, false), "2026-03-14").unwrap(),
            dates("2026-03-14", "2027-03-13")
        );
        // Two years, across a leap day.
        assert_eq!(
            resolve(&months(24, false), "2027-06-01").unwrap(),
            dates("2027-06-01", "2029-05-31")
        );
        // A month end clamps to the shorter month.
        assert_eq!(
            resolve(&months(1, false), "2026-01-31").unwrap(),
            dates("2026-01-31", "2026-02-27")
        );
    }

    #[test]
    fn months_run_back_to_the_posted_date_when_backward() {
        assert_eq!(
            resolve(&months(12, true), "2026-03-14").unwrap(),
            dates("2025-03-15", "2026-03-14")
        );
        assert_eq!(
            resolve(&months(3, true), "2026-07-05").unwrap(),
            dates("2026-04-06", "2026-07-05")
        );
    }

    #[test]
    fn dates_are_checked() {
        let spec = |from: &str, to: &str| SpreadSpec::Dates(dates(from, to));
        assert!(resolve(&spec("2026-03-14", "2027-03-13"), "2020-01-01").is_ok());
        for (from, to) in [
            ("2026-03-14", "2026-03-13"),
            ("2026-03-14", "2026-03-14"),
            ("2026-3-14", "2026-04-14"),
            ("2026-02-30", "2026-04-14"),
            ("2026-01-01", "2029-01-02"),
        ] {
            assert!(
                resolve(&spec(from, to), "2026-01-01").is_err(),
                "{from}..{to}"
            );
        }
        assert!(resolve(&spec("2026-01-01", "2028-12-31"), "2026-01-01").is_ok());
        assert!(validate_spec(&months(0, false)).is_err());
        assert!(validate_spec(&months(37, false)).is_err());
        assert!(validate_spec(&months(36, true)).is_ok());
    }

    #[test]
    fn shares_are_pro_rata_by_day() {
        // 365 days, $1,825.00: $5 a day.
        let s = dates("2026-03-14", "2027-03-13");
        assert_eq!(total_days(&s), 365);
        assert_eq!(share(-182_500, &s, "2026-03-14", "2026-03-31"), -9_000);
        assert_eq!(share(-182_500, &s, "2026-04-01", "2026-04-30"), -15_000);
        assert_eq!(share(-182_500, &s, "2027-03-01", "2027-03-31"), -6_500);
        // Outside it, nothing.
        assert_eq!(share(-182_500, &s, "2026-01-01", "2026-03-13"), 0);
        assert_eq!(share(-182_500, &s, "2027-03-14", "2027-12-31"), 0);
        // A range wider than the spread is the whole payment.
        assert_eq!(share(-182_500, &s, "2020-01-01", "2030-01-01"), -182_500);
    }

    #[test]
    fn stretches_add_up_to_the_payment_however_it_rounds() {
        // An amount that divides badly, both signs, several spreads.
        for total in [-100_001_i64, 99_999, -7, 1, -1] {
            for s in [
                dates("2026-03-14", "2027-03-13"),
                dates("2026-01-31", "2026-02-01"),
                dates("2027-06-01", "2029-05-31"),
            ] {
                let all = stretches(&s, "0001-01-01", "9999-12-31");
                let sum: i64 = all.iter().map(|m| share(total, &s, &m.from, &m.to)).sum();
                assert_eq!(sum, total, "{total} over {s:?}");
                // And cut anywhere in two.
                let cut = share(total, &s, "0001-01-01", "2026-09-09")
                    + share(total, &s, "2026-09-10", "9999-12-31");
                assert_eq!(cut, total);
            }
        }
    }

    #[test]
    fn stretches_are_cut_at_month_ends_and_clipped() {
        let s = dates("2026-11-20", "2027-02-10");
        let all = stretches(&s, "0001-01-01", "9999-12-31");
        let pairs: Vec<(&str, &str)> = all
            .iter()
            .map(|m| (m.from.as_str(), m.to.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("2026-11-20", "2026-11-30"),
                ("2026-12-01", "2026-12-31"),
                ("2027-01-01", "2027-01-31"),
                ("2027-02-01", "2027-02-10"),
            ]
        );
        let clipped = stretches(&s, "2026-12-15", "2027-01-05");
        assert_eq!(clipped.len(), 2);
        assert_eq!(clipped[0].from, "2026-12-15");
        assert_eq!(clipped[1].to, "2027-01-05");
        assert!(stretches(&s, "2027-02-11", "2027-03-01").is_empty());
    }

    #[test]
    fn bounds_cover_the_transaction_and_its_parts() {
        let mut e = TxnEnrichment::default();
        assert_eq!(bounds(&e), None);
        e.splits = vec![
            crate::db::TxnSplit {
                amount_cents: -100,
                note: None,
                values: crate::db::EnrichmentPatch {
                    spread: Some(SpreadSpec::Dates(dates("2026-01-01", "2026-12-31"))),
                    ..Default::default()
                },
            },
            crate::db::TxnSplit {
                amount_cents: -100,
                note: None,
                values: crate::db::EnrichmentPatch {
                    spread: Some(SpreadSpec::Dates(dates("2027-01-01", "2027-12-31"))),
                    ..Default::default()
                },
            },
        ];
        assert_eq!(bounds(&e), Some(("2026-01-01".into(), "2027-12-31".into())));
        e.spread = Some(dates("2025-06-01", "2025-08-31"));
        assert_eq!(bounds(&e), Some(("2025-06-01".into(), "2027-12-31".into())));
    }
}
