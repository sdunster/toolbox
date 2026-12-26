//! Conversions between GraphQL values and what the services take and return.

use async_graphql::ID;

/// Convert every row of a list.
pub(super) fn into_all<T, U: From<T>>(rows: Vec<T>) -> Vec<U> {
    rows.into_iter().map(U::from).collect()
}

/// The ids a caller listed, as the services take them.
pub(super) fn id_strings(ids: Vec<ID>) -> Vec<String> {
    ids.into_iter().map(|id| id.0).collect()
}
