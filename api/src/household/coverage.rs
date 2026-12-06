//! Which days each account's imports cover, and the gaps between them —
//! derived from the batches' `range_start..=range_end`, never stored.

use chrono::NaiveDate;

/// Merge inclusive `YYYY-MM-DD` ranges: overlapping or back-to-back ranges
/// (one ends the day before the next starts) become one. Sorted.
pub fn merge_ranges(ranges: &[(String, String)]) -> Vec<(String, String)> {
    let mut sorted: Vec<(String, String)> = ranges.to_vec();
    sorted.sort();
    let mut out: Vec<(String, String)> = Vec::new();
    for (start, end) in sorted {
        if let Some(last) = out.last_mut()
            && (start <= last.1 || day_after(&last.1).as_deref() == Some(start.as_str()))
        {
            if end > last.1 {
                last.1 = end;
            }
            continue;
        }
        out.push((start, end));
    }
    out
}

/// The days between merged ranges that no import covers.
pub fn gaps(merged: &[(String, String)]) -> Vec<(String, String)> {
    merged
        .windows(2)
        .filter_map(|w| Some((day_after(&w[0].1)?, day_before(&w[1].0)?)))
        .collect()
}

fn shift(date: &str, days: i64) -> Option<String> {
    let d = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(
        (d + chrono::Duration::days(days))
            .format("%Y-%m-%d")
            .to_string(),
    )
}

pub(crate) fn day_after(date: &str) -> Option<String> {
    shift(date, 1)
}

fn day_before(date: &str) -> Option<String> {
    shift(date, -1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(a: &str, b: &str) -> (String, String) {
        (a.into(), b.into())
    }

    #[test]
    fn merges_and_finds_gaps() {
        let merged = merge_ranges(&[
            r("2026-03-01", "2026-03-31"),
            r("2026-01-01", "2026-01-31"),
            r("2026-02-01", "2026-02-10"),
            r("2026-01-15", "2026-01-20"),
            r("2026-05-01", "2026-05-02"),
        ]);
        assert_eq!(
            merged,
            [
                r("2026-01-01", "2026-02-10"),
                r("2026-03-01", "2026-03-31"),
                r("2026-05-01", "2026-05-02"),
            ]
        );
        assert_eq!(
            gaps(&merged),
            [r("2026-02-11", "2026-02-28"), r("2026-04-01", "2026-04-30")]
        );
        assert!(merge_ranges(&[]).is_empty());
        assert!(gaps(&[r("2026-01-01", "2026-01-02")]).is_empty());
    }
}
