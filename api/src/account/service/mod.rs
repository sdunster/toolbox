//! The operations on accounts and on instances themselves: who may do what,
//! and what it does.
//!
//! One module per topic, each a set of free functions taking the app, the
//! caller and plain inputs, and returning `db` rows. Whatever interface called
//! them (GraphQL today) converts its own types at the edge; nothing here
//! knows about it (`crate::layering` checks).
//!
//! **Every operation authorises its caller itself** and never assumes that an
//! interface already did. One that changes something takes a
//! [`Writer`](crate::access::Writer), one that only reads an
//! [`Actor`]. Four take no caller, because they are how
//! someone gets a credential: [`login::request_code`], [`login::verify_code`],
//! [`passkeys::begin_login`] and [`passkeys::finish_login`].
//!
//! **Administration takes a superuser** ([`users`], [`instances`],
//! [`members`]), and gives one no ticket, invoice or household record. Nothing
//! here can make anyone a superuser: only `bin/cli.rs` can.
//!
//! **Passkeys and connected apps are their own user's**, superusers included:
//! someone else's id is refused exactly like one that doesn't exist.
//!
//! **A connected app can't extend its own reach.** Approving a connection,
//! changing one's limits and registering a passkey (which signs in as the user
//! with no limits) each need the user's own session ([`own_session`]), never a
//! caller who came in through an OAuth grant.
//!
//! - [`login`]: the emailed code, and signing out. [`passkeys`]: registering,
//!   signing in with, and managing them.
//! - [`oauth_grants`]: the consent screen, and the apps a user has connected.
//! - [`users`], [`instances`] and [`members`]: reading and administering them.

pub mod instances;
pub mod login;
pub mod members;
pub mod oauth_grants;
pub mod passkeys;
pub mod users;

use anyhow::{Result, anyhow};

use crate::access::{Actor, User};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;

/// The row a store's `get_*(&[id])` found for a single id.
fn one<T>(rows: Vec<Option<T>>) -> Option<T> {
    rows.into_iter().next().flatten()
}

/// A signed-in user: `UNAUTHENTICATED` for nobody and for an integration
/// token, `FORBIDDEN` for the holder of a submit token.
fn signed_in(who: Actor<'_>) -> Result<User<'_>, ApiError> {
    who.require_authenticated()?;
    who.require_user()
}

/// [`signed_in`], in a session of their own: `FORBIDDEN` for a connected app
/// acting as the user, whatever its limits.
fn own_session(who: Actor<'_>) -> Result<User<'_>, ApiError> {
    let user = signed_in(who)?;
    if user.grant_id.is_some() {
        return Err(ApiError::forbidden(
            "Only the user can do this, signed in to Toolbox themselves",
        ));
    }
    Ok(user)
}

/// Fetch an instance, deleted or not, `NOT_FOUND` when it's missing. Says
/// nothing about the caller: check them first.
async fn require_instance(app: &(impl HasDb + Sync), id: &str) -> Result<db::Instance> {
    Ok(one(app.db().get_instances(&[id]).await?)
        .ok_or_else(|| ApiError::not_found("Instance", id))?)
}

/// Fetch a user, disabled or not, `NOT_FOUND` when they're missing. Says
/// nothing about the caller: check them first.
async fn require_user(app: &(impl HasDb + Sync), id: &str) -> Result<db::User> {
    Ok(one(app.db().get_users(&[id]).await?).ok_or_else(|| ApiError::not_found("User", id))?)
}

/// Trim a required name.
fn require_name(raw: &str) -> Result<&str> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(anyhow!("name cannot be empty"));
    }
    Ok(name)
}
