//! The error a caller can tell apart: a message plus a machine-readable
//! [`ErrorCode`].
//!
//! Knows nothing about how it reaches the caller. Code returning
//! `anyhow::Result` raises an [`ApiError`] with `?` wherever it wants to be
//! explicit about the kind of failure, and each interface finds it again by
//! downcasting (`graphql::error::classify`). Anything else counts as
//! [`ErrorCode::Internal`].

use std::fmt;

/// Client-visible failure classification. Message text is unchanged by this — only
/// a machine-readable `code` is added alongside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// The requested record does not exist (or is soft-deleted).
    NotFound,
    /// Authenticated, but not permitted to act on this resource.
    Forbidden,
    /// No credential, or the wrong kind of credential, for this field.
    Unauthenticated,
    /// The request conflicts with the resource's current state.
    Conflict,
    /// Anything else — an unclassified failure. Deliberately the default, so a
    /// resolver that doesn't opt in still gets a code rather than none.
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::NotFound => "NOT_FOUND",
            ErrorCode::Forbidden => "FORBIDDEN",
            ErrorCode::Unauthenticated => "UNAUTHENTICATED",
            ErrorCode::Conflict => "CONFLICT",
            ErrorCode::Internal => "INTERNAL",
        }
    }
}

/// An error carrying a machine-readable [`ErrorCode`]. Raise it with `?` or
/// `.into()` like any other error implementing `std::error::Error`:
///
/// ```ignore
/// return Err(ApiError::not_found("Ticket", ticket_id).into());
/// ```
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn not_found(kind: &str, id: impl fmt::Display) -> Self {
        Self::new(ErrorCode::NotFound, format!("{kind} with ID {id} missing"))
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Forbidden, message)
    }

    pub fn unauthenticated(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unauthenticated, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_strings_are_stable() {
        assert_eq!(ErrorCode::NotFound.as_str(), "NOT_FOUND");
        assert_eq!(ErrorCode::Forbidden.as_str(), "FORBIDDEN");
        assert_eq!(ErrorCode::Unauthenticated.as_str(), "UNAUTHENTICATED");
        assert_eq!(ErrorCode::Conflict.as_str(), "CONFLICT");
        assert_eq!(ErrorCode::Internal.as_str(), "INTERNAL");
    }
}
