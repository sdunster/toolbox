//! Forward paging for a list any interface can serve: what a caller asks for
//! ([`PageRequest`]) and the rows it gets back, each with its cursor
//! ([`Page`]). Knows nothing about GraphQL; `graphql::pagination` turns a
//! [`Page`] into a Relay connection.

use anyhow::{Result, anyhow};

/// Which page of a list: at most `first` rows (the list's own default when
/// omitted), starting after the row whose cursor is `after`.
#[derive(Clone, Debug, Default)]
pub struct PageRequest {
    pub first: Option<i32>,
    pub after: Option<String>,
}

/// [`PageRequest`] for a list that can also be read from its end: the last
/// `last` rows, before the row whose cursor is `before`.
#[derive(Clone, Debug, Default)]
pub struct TwoWayPageRequest {
    pub first: Option<i32>,
    pub last: Option<i32>,
    pub after: Option<String>,
    pub before: Option<String>,
}

impl From<PageRequest> for TwoWayPageRequest {
    fn from(page: PageRequest) -> Self {
        Self {
            first: page.first,
            after: page.after,
            ..Self::default()
        }
    }
}

/// One page of rows, in order, each with the cursor that resumes after it.
#[derive(Clone, Debug)]
pub struct Page<T> {
    pub rows: Vec<(String, T)>,
    pub has_previous_page: bool,
    pub has_next_page: bool,
}

impl<T> Page<T> {
    /// Build a page from what the store returned for [`fetch_limit`] rows:
    /// one more than `page_size` means there is a next page. `has_after` is
    /// whether the request had a cursor.
    pub fn new(
        rows: Vec<T>,
        page_size: usize,
        has_after: bool,
        cursor: impl Fn(&T) -> String,
    ) -> Self {
        Self::two_way(rows, page_size, false, has_after, false, cursor)
    }

    /// [`Self::new`] for a [`TwoWayPageRequest`]. In last mode the store is
    /// asked for the rows in reverse, so they are put back in order here, and
    /// the extra one means there is a *previous* page.
    pub fn two_way(
        mut rows: Vec<T>,
        page_size: usize,
        is_last_mode: bool,
        has_after: bool,
        has_before: bool,
        cursor: impl Fn(&T) -> String,
    ) -> Self {
        let fetched_extra = rows.len() > page_size;
        rows.truncate(page_size);
        if is_last_mode {
            rows.reverse();
        }
        let (has_previous_page, has_next_page) = if is_last_mode {
            (fetched_extra || has_after, has_before)
        } else {
            (has_after, fetched_extra)
        };
        Self {
            rows: rows.into_iter().map(|row| (cursor(&row), row)).collect(),
            has_previous_page,
            has_next_page,
        }
    }
}

/// How many rows to ask the store for to fill a page of `page_size` and learn
/// whether another follows.
pub fn fetch_limit(page_size: usize) -> Result<i32> {
    i32::try_from(page_size.saturating_add(1)).map_err(|_| anyhow!("Requested page is too large"))
}

/// Validate and extract `(page_size, is_last_mode)` from `first`/`last` arguments.
///
/// Returns an error if both are specified, either is negative, or either exceeds
/// `max_size`. Returns `(default_size, false)` when neither is specified.
pub fn pagination_args(
    first: Option<i32>,
    last: Option<i32>,
    default_size: usize,
    max_size: usize,
) -> Result<(usize, bool)> {
    match (first, last) {
        (Some(_), Some(_)) => Err(anyhow!("Cannot specify both first and last")),
        (Some(v), None) => {
            if v < 0 {
                return Err(anyhow!("first must be non-negative"));
            }
            if v as usize > max_size {
                return Err(anyhow!("first must be less than or equal to {}", max_size));
            }
            Ok((v as usize, false))
        }
        (None, Some(v)) => {
            if v < 0 {
                return Err(anyhow!("last must be non-negative"));
            }
            if v as usize > max_size {
                return Err(anyhow!("last must be less than or equal to {}", max_size));
            }
            Ok((v as usize, true))
        }
        (None, None) => Ok((default_size, false)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_knows_whether_rows_come_before_and_after_it() {
        for (fetched, size, has_after, kept, next) in [
            (vec![], 2, false, 0, false),
            (vec![1, 2], 2, true, 2, false),
            (vec![1, 2, 3], 2, false, 2, true),
            // `first: 0` still says whether there is anything at all.
            (vec![1], 0, false, 0, true),
        ] {
            let page = Page::new(fetched, size, has_after, |n| format!("c{n}"));
            assert_eq!(page.rows.len(), kept);
            assert_eq!(page.has_next_page, next);
            assert_eq!(page.has_previous_page, has_after);
            assert!(page.rows.iter().all(|(c, n)| c == &format!("c{n}")));
        }
        assert_eq!(fetch_limit(25).unwrap(), 26);
    }
}
