//! The operations of a support instance: who may do what, and what it does.
//!
//! One module per topic, each a set of free functions taking the app, the
//! caller and plain inputs, and returning `db` rows. Whatever interface called
//! them (GraphQL today) converts its own types at the edge; nothing here
//! knows about it (`crate::layering` checks).
//!
//! **Every operation authorises its caller itself** and never assumes that an
//! interface already did. One that changes something takes a
//! [`Writer`](crate::access::Writer), one that only reads an
//! [`Actor`](crate::access::Actor). Three take no caller, because they are
//! what someone without a credential uses: [`submit::public_instances`],
//! [`submit::request_code`] and [`submit::verify_code`].
//!
//! **A superuser gets nothing here but the instance settings** in
//! [`settings`]: no ticket, and no broadcast.
//!
//! **A finance, household or deleted instance is `NOT_FOUND`**, exactly like
//! one that doesn't exist ([`support_instance`]), so none of these can be used
//! to learn what kind an instance is.
//!
//! **Who is emailed, and whether that can fail the operation**, is said on
//! each function; CLAUDE.md's "Outbound mail" and "Staff notifications" have
//! the rules. In short, mail that *is* the operation (a reply, a broadcast
//! test) fails it; mail about something already done (an acknowledgement, a
//! close or reopen notice, every staff notice) is only logged.
//!
//! - [`tickets`]: reading, searching, replying, notes, status, assignment and
//!   recipients.
//! - [`submit`]: the public form, its emailed code, and tickets opened with an
//!   integration token.
//! - [`broadcasts`]: announcements, their drafts, tests, images and senders.
//! - [`settings`]: inbound addresses, integration tokens, and a member's own
//!   notification preferences.

pub mod broadcasts;
mod notices;
pub mod settings;
pub mod submit;
pub mod tickets;

use anyhow::{Result, anyhow};

use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;

/// The row a store's `get_*(&[id])` found for a single id.
fn one<T>(rows: Vec<Option<T>>) -> Option<T> {
    rows.into_iter().next().flatten()
}

/// Fetch a support instance: `NOT_FOUND` for a missing or deleted one and for
/// one of another kind, alike. Says nothing about the caller: check them
/// first.
async fn support_instance(app: &(impl HasDb + Sync), instance_id: &str) -> Result<db::Instance> {
    Ok(one(app.db().get_instances(&[instance_id]).await?)
        .filter(|i| !i.deleted && i.kind == db::InstanceKind::Support)
        .ok_or_else(|| ApiError::not_found("Instance", instance_id))?)
}

/// Trim a required piece of text (`field` names it in the error).
fn require_text<'a>(raw: &'a str, field: &str) -> Result<&'a str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("{field} cannot be empty"));
    }
    Ok(trimmed)
}
