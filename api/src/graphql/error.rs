//! Machine-readable error classification, surfaced to the client as
//! `extensions.code` on a GraphQL error — the response shape, not the schema, so
//! this needs no SDL change and no Relay regeneration.
//!
//! Resolvers return ordinary `anyhow::Result<T>` and use `?`.
//! [`ApiError`] rides along as the concrete error type where the code raising it
//! wants to be explicit about the failure kind; the always-on extension in
//! `graphql::mod` downcasts for it centrally and stamps the code on the outgoing
//! error, so no resolver needs to touch `extensions` itself, and one not raising an
//! `ApiError` at all still gets classified as `INTERNAL` by default.

use crate::error::{ApiError, ErrorCode};

/// Classify a resolver failure by looking for an [`ApiError`] on its source chain.
/// `anyhow::Result` resolvers return `anyhow::Error`, which is what async-graphql's
/// blanket conversion stores as `ServerError::source` — so the first downcast steps
/// through that, then asks anyhow to find an `ApiError` anywhere in the chain
/// (present when a resolver used one; absent otherwise, in which case this falls
/// back to [`ErrorCode::Internal`]).
pub fn classify(err: &async_graphql::ServerError) -> ErrorCode {
    err.source::<anyhow::Error>()
        .and_then(|e| e.downcast_ref::<ApiError>())
        .map(|e| e.code)
        .unwrap_or(ErrorCode::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_graphql::{Error, ServerError};

    #[test]
    fn classifies_an_api_error_carried_through_anyhow() {
        let api_err = ApiError::not_found("Ticket", "abc123");
        let anyhow_err: anyhow::Error = api_err.into();
        let async_graphql_err: Error = anyhow_err.into();
        let server_err = async_graphql_err.into_server_error(Default::default());

        assert_eq!(classify(&server_err), ErrorCode::NotFound);
    }

    #[test]
    fn falls_back_to_internal_for_an_unclassified_error() {
        let anyhow_err = anyhow::anyhow!("Something else went wrong");
        let async_graphql_err: Error = anyhow_err.into();
        let server_err = async_graphql_err.into_server_error(Default::default());

        assert_eq!(classify(&server_err), ErrorCode::Internal);
    }

    #[test]
    fn falls_back_to_internal_for_an_error_with_no_source_at_all() {
        let server_err = ServerError::new("plain message", None);
        assert_eq!(classify(&server_err), ErrorCode::Internal);
    }

    #[test]
    fn a_plain_db_error_classifies_as_internal() {
        let db_err: anyhow::Error = crate::db::Error::Infrastructure("boom".into()).into();
        let async_graphql_err: Error = db_err.into();
        let server_err = async_graphql_err.into_server_error(Default::default());
        assert_eq!(classify(&server_err), ErrorCode::Internal);
    }
}
