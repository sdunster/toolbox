//! `Instance` and the caller's membership of one. Shared by every product,
//! and the one place that joins them: an instance has finance settings and
//! brands, support addresses, tokens and broadcasts, and members. Its fields stay
//! in one `#[Object]` because splitting them would reorder the published schema.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, Object};

use crate::account::service::members;
use crate::app::{App, HasDb};
use crate::db;
use crate::finance::service::settings;
use crate::support::service::{broadcasts, settings as support_settings};

use super::account::members::{MemberInfo, MembershipRoleType};
use super::account::users::User;
use super::auth::{AuthGuard, AuthRequirement, actor};
use super::finance::settings::{Brand, FinanceSettingsInfo};
use super::support::broadcasts::{Broadcast, BroadcastSender};
use super::support::settings::{ApiTokenInfo, InboundAddressInfo, NotificationSettingsInfo};

/// `instance.kind`, exposed over GraphQL. Immutable after creation — see
/// `db::InstanceKind`'s doc comment.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum InstanceKindType {
    Support,
    Finance,
    Household,
}

impl From<db::InstanceKind> for InstanceKindType {
    fn from(kind: db::InstanceKind) -> Self {
        match kind {
            db::InstanceKind::Support => Self::Support,
            db::InstanceKind::Finance => Self::Finance,
            db::InstanceKind::Household => Self::Household,
        }
    }
}

impl From<InstanceKindType> for db::InstanceKind {
    fn from(kind: InstanceKindType) -> Self {
        match kind {
            InstanceKindType::Support => Self::Support,
            InstanceKindType::Finance => Self::Finance,
            InstanceKindType::Household => Self::Household,
        }
    }
}

/// An `instance` row, exposed over GraphQL to its members. Generic over `A`
/// for the same reason as [`User`] — see that type's doc comment.
#[derive(Debug, PartialEq)]
pub struct Instance<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Instance,
}

impl<A: App + HasDb + Send + Sync> Instance<A> {
    pub fn new(rec: db::Instance) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Instance<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Instance<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.name
    }
    async fn slug(&self) -> &str {
        &self.rec.slug
    }
    /// Immutable after creation — see `db::InstanceKind`'s doc comment.
    async fn kind(&self) -> InstanceKindType {
        self.rec.kind.into()
    }
    /// This instance's finance settings, or `null` for a support instance.
    /// See [`FinanceSettingsInfo`]'s doc comment.
    async fn finance_settings(&self) -> Option<FinanceSettingsInfo<A>> {
        if self.rec.kind != db::InstanceKind::Finance {
            return None;
        }
        Some(FinanceSettingsInfo::new(self.rec.clone()))
    }
    /// The names this finance instance issues under: the default brand
    /// (its own finance settings, id `"default"`) first, then every
    /// other brand in the order they were added, archived ones included.
    /// Empty for a support instance. See CLAUDE.md's "Brands" entry.
    async fn brands(&self) -> Vec<Brand> {
        settings::brands(&self.rec)
            .into_iter()
            .map(Brand::from)
            .collect()
    }
    async fn public_submission_enabled(&self) -> bool {
        self.rec.public_submission_enabled
    }
    // Named `from_display_name`, not `from_name`, purely to dodge an
    // async-graphql-derive quirk: the `#[Object]` macro generates an internal
    // `__FieldIdent` enum whose variants are the *literal* resolver method
    // identifiers (no case conversion) alongside its own associated function
    // `__FieldIdent::from_name(...)` — a resolver actually named `from_name`
    // collides with that generated function name and fails to compile. The
    // GraphQL field name is unaffected (`#[graphql(name = ...)]` below).
    #[graphql(name = "fromName")]
    async fn from_display_name(&self) -> &str {
        &self.rec.from_name
    }
    async fn signature(&self) -> &str {
        &self.rec.signature
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    /// Soft-delete marker — see `SCHEMA.md`'s instance soft-delete section.
    /// Reachable here (unlike most tenant data) because the admin
    /// (`adminInstances`/`adminInstance`) queries deliberately surface
    /// deleted instances too, so the web admin UI can show and restore
    /// them; a plain member-facing path never reaches a deleted instance in
    /// the first place (`instance(slug)` returns `null` for one, and
    /// `User.memberships` filters them out), so this field is harmless
    /// there too.
    async fn deleted(&self) -> bool {
        self.rec.deleted
    }

    /// Every inbound address mapped to this instance. Owner-or-superuser:
    /// per the build plan, member invites are deferred to the CLI, and
    /// inbound addressing is treated with the same "owner, not just any
    /// member" sensitivity — an agent can work tickets without being able
    /// to reconfigure where mail routes. A superuser can reach this too
    /// (admin/support), but — per the superuser boundary in `CLAUDE.md` —
    /// that is instance *settings*, not ticket access; nothing ticket-facing
    /// grants a superuser anything here.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(self.rec.id.clone()))"
    )]
    async fn inbound_addresses(&self, ctx: &Context<'_>) -> Result<Vec<InboundAddressInfo>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = support_settings::inbound_addresses(&**app, actor(ctx), &self.rec.id).await?;
        Ok(rows.into_iter().map(InboundAddressInfo::from).collect())
    }

    /// Every member of this instance and their role. Readable by any member
    /// (owner or agent) — agents hand tickets to each other, so the
    /// assignee picker needs the team list, and colleague names/emails are
    /// not sensitive within an instance — and by a superuser, whose admin UI
    /// manages membership through `addMember`/`removeMember`/`setMemberRole`
    /// (superuser-only, `graphql::account::members`); `bin/cli.rs`'s `member add`
    /// remains available for operators working outside the web UI. A
    /// colleague's `User` reached through here can't be used to see which
    /// *other* instances they belong to: `User.memberships` is
    /// self-or-superuser.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::MemberOrSuperuser(self.rec.id.clone()))")]
    async fn members(&self, ctx: &Context<'_>) -> Result<Vec<MemberInfo<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = members::list(&**app, actor(ctx), &self.rec.id).await?;
        Ok(rows
            .into_iter()
            .map(|m| MemberInfo {
                user: User::new(m.user),
                role: m.role.into(),
            })
            .collect())
    }

    /// Every `api_token` row for this instance, oldest first — the token
    /// management page's data source. Owner-or-superuser, same posture (and
    /// same doc-comment reasoning) as [`Self::inbound_addresses`]/
    /// [`Self::members`]: an integration credential is instance *settings*,
    /// not something a plain agent needs to see or a superuser is barred
    /// from managing on an owner's behalf. The secret itself never appears
    /// here — see `createApiToken`'s doc comment for the only time it does.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(self.rec.id.clone()))"
    )]
    async fn api_tokens(&self, ctx: &Context<'_>) -> Result<Vec<ApiTokenInfo<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = support_settings::api_tokens(&**app, actor(ctx), &self.rec.id).await?;
        Ok(rows.into_iter().map(ApiTokenInfo::new).collect())
    }

    /// This instance's broadcasts, newest first (at most `first`, default
    /// 25, max 100). Owner-only — **not** superuser: a broadcast is
    /// customer communication, the ticket side of the superuser boundary in
    /// CLAUDE.md. `null`-free empty list for a finance instance, which
    /// can't send one.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(self.rec.id.clone()))")]
    async fn broadcasts(
        &self,
        ctx: &Context<'_>,
        #[graphql(default = 25)] first: i32,
    ) -> Result<Vec<Broadcast<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = broadcasts::list(&**app, actor(ctx), &self.rec.id, first).await?;
        Ok(rows.into_iter().map(Broadcast::new).collect())
    }

    /// One of this instance's broadcasts (a draft, typically, to edit it),
    /// or `null` if there's no such broadcast here. Owner-only, like
    /// [`Self::broadcasts`].
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(self.rec.id.clone()))")]
    async fn broadcast(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Broadcast<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let row = broadcasts::get(&**app, actor(ctx), &self.rec.id, id.as_str()).await?;
        Ok(row.map(Broadcast::new))
    }

    /// The domains a broadcast from this instance may be sent from — the
    /// domains of its inbound addresses (`broadcast::instance_mail_domains`).
    /// Owner-only, like [`Self::broadcasts`]; empty for a finance
    /// instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(self.rec.id.clone()))")]
    async fn broadcast_from_domains(&self, ctx: &Context<'_>) -> Result<Vec<String>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        broadcasts::from_domains(&**app, actor(ctx), &self.rec).await
    }

    /// Saved From name + address pairs to pick from when drafting a
    /// broadcast, in the order they were added (`addBroadcastSender`).
    /// Owner-only, like [`Self::broadcasts`]; empty for a finance
    /// instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(self.rec.id.clone()))")]
    async fn broadcast_senders(&self, ctx: &Context<'_>) -> Result<Vec<BroadcastSender>> {
        let rows = broadcasts::senders(actor(ctx), &self.rec)?;
        Ok(rows.into_iter().map(BroadcastSender::from).collect())
    }
}

/// One of the caller's own memberships: which instance, and their role in it.
/// Backs `User.memberships` (i.e. `me.memberships`), which `adminUser` also
/// reuses for a superuser looking up someone else's memberships — see that
/// field's doc comment. Holds the whole membership row, so
/// [`Self::notification_settings`] needs no second read.
#[derive(Debug, PartialEq)]
pub struct MembershipInfo<A: App + HasDb + Send + Sync> {
    rec: db::Membership,
    instance: Instance<A>,
}

impl<A: App + HasDb + Send + Sync> MembershipInfo<A> {
    /// A membership row with its instance, both already read.
    pub fn new(rec: db::Membership, instance: Instance<A>) -> Self {
        Self { rec, instance }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for MembershipInfo<A> {
    fn clone(&self) -> Self {
        Self {
            rec: self.rec.clone(),
            instance: self.instance.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> MembershipInfo<A> {
    async fn instance(&self) -> &Instance<A> {
        &self.instance
    }
    async fn role(&self) -> MembershipRoleType {
        self.rec.role.into()
    }

    /// This member's own staff-notification preferences for this instance.
    /// **Self only** — the same defence-in-depth reasoning as
    /// `User::passkeys`: `adminUser` lets a superuser reach another user's
    /// `memberships`, and notification preferences are exactly the kind of
    /// per-person setting that shouldn't leak to a lookup, even though
    /// (unlike passkeys) there's no credential material involved.
    /// `FORBIDDEN`, not the defaults, for anyone but the member themselves —
    /// an innocuous-looking default response would be the wrong failure
    /// mode here too, for the same reason `User::passkeys` doesn't return an
    /// empty list.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn notification_settings(&self, ctx: &Context<'_>) -> Result<NotificationSettingsInfo> {
        Ok(support_settings::notification_settings(actor(ctx), &self.rec)?.into())
    }
}
