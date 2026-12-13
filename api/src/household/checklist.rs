//! The monthly import checklist: for each account, whether a new statement
//! export is due, which days to export and in what format, and whether a
//! statement balance should be recorded. Derived on every read from the
//! account's import coverage and balance checks, never stored — the reminder
//! itself is whatever calls `householdImportChecklist` (a scheduled agent),
//! not a Toolbox job.

use chrono::NaiveDate;

use crate::db;
use crate::household::{apple, capital_one, chase, nab};

/// Days an export should reach back before the last day already covered.
/// Overlap is free (import compares overlapping days and inserts only what's
/// new), and it picks up rows that were still pending at the last export
/// (NAB leaves out rows it hasn't processed).
pub const OVERLAP_DAYS: i64 = 7;
/// An account covered to within this many days of today is up to date.
pub const DEFAULT_DUE_AFTER_DAYS: i64 = 7;
/// An account whose exports carry no running balance needs a statement
/// balance recorded at least this often (counted back from its last covered
/// day) to be checked at all.
pub const BALANCE_CHECK_EVERY_DAYS: i64 = 31;

/// What a bank's export looks like, for the institutions an importer exists for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportFormat {
    /// What to download, in words.
    pub format: &'static str,
    /// Whether each row carries the balance after it (so an import checks
    /// itself against its neighbours); if not, a recorded statement balance
    /// is the only check.
    pub running_balance: bool,
}

/// The export an institution's importer takes, if there is one.
pub fn export_format(institution: &str) -> Option<ExportFormat> {
    match institution {
        nab::INSTITUTION => Some(ExportFormat {
            format: "CSV",
            running_balance: true,
        }),
        chase::INSTITUTION => Some(ExportFormat {
            format: "CSV (not QFX or QBO: they cut descriptions short and carry no balance)",
            running_balance: true,
        }),
        apple::INSTITUTION => Some(ExportFormat {
            format: "OFX (not QFX or QBO: they cut descriptions short)",
            running_balance: false,
        }),
        capital_one::INSTITUTION => Some(ExportFormat {
            format: "OFX (QFX and QBO are the same file)",
            running_balance: false,
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing imported for the account yet.
    NeverImported,
    /// Its imports end more than the threshold before today (or its closing day).
    Due,
    /// Covered to within the threshold.
    UpToDate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub status: Status,
    /// Days from the last covered day to `export_to`; none when never imported.
    pub days_behind: Option<i64>,
    /// First day the next export should include: a week before the last
    /// covered day. None when never imported (export everything the bank
    /// offers).
    pub export_from: Option<String>,
    /// Last day it should include: today, or the day the account closed.
    pub export_to: String,
    pub format: Option<ExportFormat>,
    /// A statement balance should be recorded (`recordHouseholdBalance`):
    /// the account's exports carry no running balance and no balance is
    /// recorded within [`BALANCE_CHECK_EVERY_DAYS`] of its last covered day.
    pub balance_check_due: bool,
}

fn parse(date: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()
}

fn fmt(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// One account's line, or `None` for a closed account whose imports already
/// reach the day it closed (nothing more will ever be due).
///
/// `last_date` is the last day its imports cover; `last_balance_check` the
/// latest day a balance is recorded for; `today` and the dates are
/// `YYYY-MM-DD`.
pub fn item(
    account: &db::HouseholdAccountFields,
    last_date: Option<&str>,
    last_balance_check: Option<&str>,
    today: &str,
    due_after_days: i64,
) -> Option<Item> {
    let today_d = parse(today)?;
    let closed = account.closed_on.as_deref().and_then(parse);
    let last = last_date.and_then(parse);
    if let (Some(c), Some(l)) = (closed, last)
        && l >= c
    {
        return None;
    }
    let to = closed.map_or(today_d, |c| c.min(today_d));
    let format = export_format(&account.institution);
    let (status, days_behind, export_from) = match last {
        None => (Status::NeverImported, None, None),
        Some(l) => {
            let behind = (to - l).num_days().max(0);
            let status = if behind > due_after_days {
                Status::Due
            } else {
                Status::UpToDate
            };
            let from = l - chrono::Duration::days(OVERLAP_DAYS);
            (status, Some(behind), Some(fmt(from)))
        }
    };
    let balance_check_due = match (format, last) {
        (Some(f), Some(l)) if !f.running_balance => {
            let since = l - chrono::Duration::days(BALANCE_CHECK_EVERY_DAYS);
            last_balance_check.and_then(parse).is_none_or(|c| c < since)
        }
        _ => false,
    };
    Some(Item {
        status,
        days_behind,
        export_from,
        export_to: fmt(to),
        format,
        balance_check_due,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(institution: &str, closed_on: Option<&str>) -> db::HouseholdAccountFields {
        db::HouseholdAccountFields {
            name: "Test".into(),
            institution: institution.into(),
            account_type: db::HouseholdAccountType::Transaction,
            currency: "AUD".into(),
            account_number: None,
            card_endings: Vec::new(),
            holder_person_ids: Vec::new(),
            offsets_account_id: None,
            opened_on: None,
            closed_on: closed_on.map(str::to_string),
            notes: None,
        }
    }

    const TODAY: &str = "2026-12-13";

    #[test]
    fn never_imported_exports_everything() {
        let i = item(&account("nab", None), None, None, TODAY, 7).unwrap();
        assert_eq!(i.status, Status::NeverImported);
        assert_eq!(i.days_behind, None);
        assert_eq!(i.export_from, None);
        assert_eq!(i.export_to, TODAY);
        assert!(!i.balance_check_due, "nothing to check before an import");
    }

    #[test]
    fn due_after_the_threshold_with_a_week_of_overlap() {
        let i = item(&account("nab", None), Some("2026-11-30"), None, TODAY, 7).unwrap();
        assert_eq!(i.status, Status::Due);
        assert_eq!(i.days_behind, Some(13));
        assert_eq!(i.export_from.as_deref(), Some("2026-11-23"));
        assert_eq!(i.export_to, TODAY);
        assert!(i.format.unwrap().running_balance);
        assert!(!i.balance_check_due, "NAB carries a running balance");

        let i = item(&account("nab", None), Some("2026-12-06"), None, TODAY, 7).unwrap();
        assert_eq!(i.status, Status::UpToDate, "exactly the threshold");
        let i = item(&account("nab", None), Some("2026-12-05"), None, TODAY, 7).unwrap();
        assert_eq!(i.status, Status::Due);
        let i = item(&account("nab", None), Some("2026-11-30"), None, TODAY, 30).unwrap();
        assert_eq!(i.status, Status::UpToDate, "a wider threshold");
    }

    #[test]
    fn a_future_last_date_is_not_negative() {
        let i = item(&account("nab", None), Some("2026-12-20"), None, TODAY, 7).unwrap();
        assert_eq!(i.days_behind, Some(0));
        assert_eq!(i.status, Status::UpToDate);
    }

    #[test]
    fn a_closed_account_stops_at_its_closing_day() {
        let a = account("nab", Some("2026-10-31"));
        let i = item(&a, Some("2026-09-30"), None, TODAY, 7).unwrap();
        assert_eq!(i.export_to, "2026-10-31");
        assert_eq!(i.days_behind, Some(31));
        assert_eq!(i.status, Status::Due);
        assert!(item(&a, Some("2026-10-31"), None, TODAY, 7).is_none());
        assert!(item(&a, Some("2026-11-05"), None, TODAY, 7).is_none());
        let never = item(&a, None, None, TODAY, 7).unwrap();
        assert_eq!(never.status, Status::NeverImported);
        assert_eq!(never.export_to, "2026-10-31");
    }

    #[test]
    fn balance_check_for_exports_without_a_running_balance() {
        let card = account("apple", None);
        let due = |check: Option<&str>| {
            item(&card, Some("2026-12-05"), check, TODAY, 7)
                .unwrap()
                .balance_check_due
        };
        assert!(due(None));
        assert!(due(Some("2026-11-03")), "32 days before the last day");
        assert!(!due(Some("2026-11-04")), "exactly 31 days before");
        assert!(!due(Some("2026-12-01")));
        assert!(
            !item(&account("capital_one", None), None, None, TODAY, 7)
                .unwrap()
                .balance_check_due
        );
        assert!(
            !item(&account("chase", None), Some("2026-12-05"), None, TODAY, 7)
                .unwrap()
                .balance_check_due,
            "Chase CSV has a running balance"
        );
    }

    #[test]
    fn formats() {
        for (inst, running) in [
            ("nab", true),
            ("chase", true),
            ("apple", false),
            ("capital_one", false),
        ] {
            assert_eq!(
                export_format(inst).unwrap().running_balance,
                running,
                "{inst}"
            );
        }
        assert!(export_format("westpac").is_none());
        let i = item(
            &account("westpac", None),
            Some("2026-11-01"),
            None,
            TODAY,
            7,
        )
        .unwrap();
        assert!(i.format.is_none());
        assert!(!i.balance_check_due, "no importer, no check to ask for");
        assert_eq!(i.status, Status::Due);
    }
}
