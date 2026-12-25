//! Who belongs to which instance, and as what. Members see each other; nobody
//! but a superuser sees which other instances a colleague belongs to. Only a
//! superuser changes it, and nobody is emailed.

use anyhow::Result;

use super::{one, require_instance, signed_in};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;

/// Someone in an instance, and their role in that one.
#[derive(Clone, Debug)]
pub struct Member {
    pub user: db::User,
    pub role: db::MembershipRole,
}

/// Everyone in an instance: for any member, who may hand a ticket to one, and
/// for a superuser, who manages them.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<Member>> {
    who.require_member_or_superuser(instance_id)?;
    let memberships = app.db().list_memberships_by_instance(instance_id).await?;
    if memberships.is_empty() {
        return Ok(vec![]);
    }
    let user_ids: Vec<&str> = memberships.iter().map(|m| m.user_id.as_str()).collect();
    let users = app.db().get_users(&user_ids).await?;
    Ok(memberships
        .into_iter()
        .zip(users)
        .filter_map(|(m, user)| user.map(|user| Member { user, role: m.role }))
        .collect())
}

/// Every instance a user belongs to that isn't deleted, each with their
/// membership of it. For the user themselves and for a superuser; `FORBIDDEN`
/// for a colleague, who has no business knowing the others.
pub async fn of_user(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    user_id: &str,
) -> Result<Vec<(db::Membership, db::Instance)>> {
    let user = signed_in(who)?;
    if user.id != user_id && !user.is_superuser {
        return Err(ApiError::forbidden("Cannot view another user's memberships").into());
    }
    let mut memberships = app.db().list_memberships_by_user(user_id).await?;
    // An MCP connection limited to some instances (`oauth::limit_auth_info`)
    // must not learn the names of the others from its own user's record:
    // this reads the table afresh, so narrow it to what the caller holds.
    if user.grant_id.is_some() && user.id == user_id {
        memberships.retain(|m| user.is_member(&m.instance_id));
    }
    if memberships.is_empty() {
        return Ok(vec![]);
    }
    let instance_ids: Vec<&str> = memberships.iter().map(|m| m.instance_id.as_str()).collect();
    let instances = app.db().get_instances(&instance_ids).await?;
    Ok(memberships
        .into_iter()
        .zip(instances)
        .filter_map(|(m, inst)| inst.filter(|i| !i.deleted).map(|i| (m, i)))
        .collect())
}

/// Add a user to an instance; `CONFLICT` if they're already in it, whatever
/// their role. Superuser. Returns the instance.
pub async fn add(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    user_id: &str,
    role: db::MembershipRole,
) -> Result<db::Instance> {
    who.require_superuser()?;
    let instance = require_instance(app, instance_id).await?;
    let user_exists = one(app.db().get_users(&[user_id]).await?).is_some();
    if !user_exists {
        return Err(ApiError::not_found("User", user_id).into());
    }
    let existing = app.db().list_memberships_by_user(user_id).await?;
    if existing.iter().any(|m| m.instance_id == instance.id) {
        return Err(ApiError::conflict(format!(
            "user {user_id} is already a member of instance {instance_id} — use setMemberRole to change the role"
        ))
        .into());
    }
    app.db()
        .create_membership(user_id, &instance.id, role)
        .await?;
    Ok(instance)
}

/// Take a user out of an instance. Superuser. Returns the instance. Nothing
/// stops the last owner being removed: a superuser can always add another.
pub async fn remove(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    user_id: &str,
) -> Result<db::Instance> {
    who.require_superuser()?;
    let (instance, membership) = require_membership(app, instance_id, user_id).await?;
    app.db().delete_membership(&membership.id).await?;
    Ok(instance)
}

/// Change a member's role, in place, so there's never a moment they have none.
/// Superuser. Returns the instance.
pub async fn set_role(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    user_id: &str,
    role: db::MembershipRole,
) -> Result<db::Instance> {
    who.require_superuser()?;
    let (instance, membership) = require_membership(app, instance_id, user_id).await?;
    app.db()
        .update_membership_role(&membership.id, role)
        .await?;
    Ok(instance)
}

/// An instance and one user's membership of it, `NOT_FOUND` for whichever is
/// missing. Says nothing about the caller: check them first.
async fn require_membership(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    user_id: &str,
) -> Result<(db::Instance, db::Membership)> {
    let instance = require_instance(app, instance_id).await?;
    let membership = app
        .db()
        .list_memberships_by_user(user_id)
        .await?
        .into_iter()
        .find(|m| m.instance_id == instance.id)
        .ok_or_else(|| ApiError::not_found("Membership", format!("{user_id}@{instance_id}")))?;
    Ok((instance, membership))
}
