//! Who belongs to an instance, and in what role. See `account::service::members`.

use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, Object};

use crate::account::service::members;
use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::instance::Instance;

use super::users::User;

/// `membership.role`, exposed over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum MembershipRoleType {
    Owner,
    Agent,
}

impl From<db::MembershipRole> for MembershipRoleType {
    fn from(role: db::MembershipRole) -> Self {
        match role {
            db::MembershipRole::Owner => Self::Owner,
            db::MembershipRole::Agent => Self::Agent,
        }
    }
}

impl From<MembershipRoleType> for db::MembershipRole {
    fn from(role: MembershipRoleType) -> Self {
        match role {
            MembershipRoleType::Owner => Self::Owner,
            MembershipRoleType::Agent => Self::Agent,
        }
    }
}

/// One member of an instance: the user, and their role in this instance
/// specifically (a user's role can differ across the instances they belong
/// to).
#[derive(Debug, PartialEq)]
pub struct MemberInfo<A: App + HasDb + Send + Sync> {
    pub(in crate::graphql) user: User<A>,
    pub(in crate::graphql) role: MembershipRoleType,
}

impl<A: App + HasDb + Send + Sync> Clone for MemberInfo<A> {
    fn clone(&self) -> Self {
        Self {
            user: self.user.clone(),
            role: self.role,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> MemberInfo<A> {
    async fn user(&self) -> &User<A> {
        &self.user
    }
    async fn role(&self) -> MembershipRoleType {
        self.role
    }
}

pub(super) struct MembersMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> MembersMutation<A> {
    /// Grant `userId` a role in `instanceId`. Superuser-only — the web
    /// counterpart to `bin/cli.rs`'s `member add`. Verifies the instance and
    /// the user both exist, and rejects if a membership already exists
    /// (mirroring the CLI's own pre-check) — use [`Self::set_member_role`]
    /// to change an existing membership's role instead.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn add_member(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        user_id: ID,
        role: MembershipRoleType,
    ) -> Result<Instance<A>> {
        let row = members::add(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            user_id.as_str(),
            role.into(),
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Revoke `userId`'s membership in `instanceId`. Superuser-only. A
    /// membership that doesn't exist is reported `NOT_FOUND`, same as a
    /// missing instance — there's no cross-tenant probing concern to hide
    /// behind a uniform "not found" here the way ticket mutations do, since
    /// a superuser can already see every instance/user via `adminInstances`/
    /// `adminUsers`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn remove_member(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        user_id: ID,
    ) -> Result<Instance<A>> {
        let row = members::remove(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            user_id.as_str(),
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Change an existing membership's role in place
    /// (`db::Handler::update_membership_role`), rather than a
    /// remove-then-add — see that method's doc comment for why: it keeps
    /// the membership row's own id stable and never leaves a window with no
    /// membership row at all if a second write failed. Superuser-only.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn set_member_role(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        user_id: ID,
        role: MembershipRoleType,
    ) -> Result<Instance<A>> {
        let row = members::set_role(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            user_id.as_str(),
            role.into(),
        )
        .await?;
        Ok(Instance::new(row))
    }
}
