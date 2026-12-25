//! Users: one's own record, and a superuser's administration of them all.
//!
//! No function here can grant superuser, which only `bin/cli.rs` does, and none
//! emails anybody.

use anyhow::{Result, anyhow};

use super::{one, require_name, require_user};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;

/// Everything about a user that [`update`] sets.
#[derive(Clone, Debug, Default)]
pub struct UserInput {
    pub name: String,
    pub email: String,
    pub enabled: bool,
}

/// The caller's own record.
pub async fn me(app: &(impl HasDb + Sync), who: Actor<'_>) -> Result<db::User> {
    who.require_authenticated()?;
    let id = who
        .require_user()
        .map_err(|_| anyhow!("Only an authenticated user has a `me` record"))?
        .id;
    one(app.db().get_users(&[id]).await?).ok_or_else(|| anyhow!("User with ID {id} missing"))
}

/// Every user, by email. Superuser.
pub async fn list(app: &(impl HasDb + Sync), who: Actor<'_>) -> Result<Vec<db::User>> {
    who.require_superuser()?;
    let mut users = app.db().list_users().await?;
    users.sort_by(|a, b| a.email.cmp(&b.email));
    Ok(users)
}

/// One user, or `None` if there's no such id. Superuser.
pub async fn get(app: &(impl HasDb + Sync), who: Actor<'_>, id: &str) -> Result<Option<db::User>> {
    who.require_superuser()?;
    Ok(one(app.db().get_users(&[id]).await?))
}

/// Create a user, who belongs to nothing until added to an instance
/// ([`super::members::add`]). Superuser. The address is normalized first
/// ([`db::normalize_user_email`]); one already in use is `CONFLICT`.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    email: &str,
    name: &str,
) -> Result<db::User> {
    who.require_superuser()?;
    let name = require_name(name)?;
    let email = db::normalize_user_email(email).map_err(|e| anyhow!(e))?;
    let email = email.as_str();
    if app.db().get_user_id_by_email(email).await?.is_some() {
        return Err(ApiError::conflict(format!("a user with email {email} already exists")).into());
    }
    Ok(app.db().create_user(email, name).await?)
}

/// Replace a user's name, address and whether they can sign in. Superuser, who
/// can't disable themselves: they'd have no way back in.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: UserInput,
) -> Result<db::User> {
    let caller_id = who.require_superuser()?;
    let enabled = input.enabled;
    let name = require_name(&input.name)?;
    let email = db::normalize_user_email(&input.email).map_err(|e| anyhow!(e))?;
    let current = require_user(app, id).await?;
    if !enabled && id == caller_id {
        return Err(ApiError::forbidden("Cannot disable your own account").into());
    }
    if email != current.email && app.db().get_user_id_by_email(&email).await?.is_some() {
        return Err(ApiError::conflict(format!("a user with email {email} already exists")).into());
    }
    if email != current.email {
        app.db()
            .update_user(id, db::UserUpdateShape::SetEmail { email: &email })
            .await?;
    }
    app.db()
        .update_user(id, db::UserUpdateShape::Fields { name, enabled })
        .await?;
    Ok(db::User {
        name: name.to_string(),
        email,
        enabled,
        ..current
    })
}

/// Disable a user and take away every membership; the row stays, because
/// tickets refer to it. Superuser, but not on themselves. The user is disabled
/// first, so a call that failed part way can simply be repeated.
pub async fn delete(app: &(impl HasDb + Sync), who: Writer<'_>, id: &str) -> Result<db::User> {
    let caller_id = who.require_superuser()?;
    if id == caller_id {
        return Err(ApiError::forbidden("Cannot delete your own account").into());
    }
    let current = require_user(app, id).await?;
    app.db()
        .update_user(
            id,
            db::UserUpdateShape::Fields {
                name: &current.name,
                enabled: false,
            },
        )
        .await?;
    let memberships = app.db().list_memberships_by_user(id).await?;
    for m in &memberships {
        app.db().delete_membership(&m.id).await?;
    }
    Ok(db::User {
        enabled: false,
        ..current
    })
}
