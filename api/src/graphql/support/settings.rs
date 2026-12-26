//! A support instance's settings: inbound addresses, API tokens and members'
//! notification preferences. See `support::service::settings`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::account::users::User;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::{DatabaseLoader, UserId};
use crate::graphql::instance::{Instance, MembershipInfo};
use crate::support::service::settings;

/// A member's five staff-notification preferences, exposed over GraphQL as
/// `NotificationSettings` — see `db::NotificationSettings`'s doc comment for
/// what each field means and what it defaults to when never explicitly set.
#[derive(SimpleObject, Clone, Copy, Debug, PartialEq, Eq)]
#[graphql(name = "NotificationSettings")]
pub struct NotificationSettingsInfo {
    pub new_ticket: bool,
    pub assigned_to_me: bool,
    pub assigned_to_me_updated: bool,
    pub unassigned_updated: bool,
    pub assigned_to_others_updated: bool,
}

impl From<db::NotificationSettings> for NotificationSettingsInfo {
    fn from(s: db::NotificationSettings) -> Self {
        Self {
            new_ticket: s.new_ticket,
            assigned_to_me: s.assigned_to_me,
            assigned_to_me_updated: s.assigned_to_me_updated,
            unassigned_updated: s.unassigned_updated,
            assigned_to_others_updated: s.assigned_to_others_updated,
        }
    }
}

/// `updateNotificationSettings`'s argument — a patch over
/// [`db::NotificationSettingsPatch`]: every field optional, `null`/omitted
/// meaning "leave this one alone". See that type's doc comment.
#[derive(InputObject, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotificationSettingsInput {
    pub new_ticket: Option<bool>,
    pub assigned_to_me: Option<bool>,
    pub assigned_to_me_updated: Option<bool>,
    pub unassigned_updated: Option<bool>,
    pub assigned_to_others_updated: Option<bool>,
}

impl From<NotificationSettingsInput> for db::NotificationSettingsPatch {
    fn from(i: NotificationSettingsInput) -> Self {
        Self {
            new_ticket: i.new_ticket,
            assigned_to_me: i.assigned_to_me,
            assigned_to_me_updated: i.assigned_to_me_updated,
            unassigned_updated: i.unassigned_updated,
            assigned_to_others_updated: i.assigned_to_others_updated,
        }
    }
}

/// `inbound_address.kind`, exposed over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum AddressKindType {
    Exact,
    Wildcard,
}

impl From<db::AddressKind> for AddressKindType {
    fn from(kind: db::AddressKind) -> Self {
        match kind {
            db::AddressKind::Exact => Self::Exact,
            db::AddressKind::Wildcard => Self::Wildcard,
        }
    }
}

/// An `inbound_address` row, exposed over GraphQL. Only reachable through
/// `Instance.inboundAddresses`, which is owner-guarded — see that field's doc
/// comment.
#[derive(SimpleObject, Clone, Debug)]
pub struct InboundAddressInfo {
    pub address: String,
    pub kind: AddressKindType,
    pub created_at: i64,
}

impl From<db::InboundAddress> for InboundAddressInfo {
    fn from(a: db::InboundAddress) -> Self {
        Self {
            address: a.address,
            kind: a.kind.into(),
            created_at: a.created_at as i64,
        }
    }
}

/// An `api_token` row, exposed over GraphQL. Reachable only through
/// `Instance.apiTokens` (owner-or-superuser — see that field's doc comment)
/// and as the payload of `createApiToken`/`updateApiToken`. **Never carries
/// the secret or its hash** — `createApiToken`'s `CreatedApiToken.token` is
/// the one and only place the full secret is ever returned.
#[derive(Debug, PartialEq)]
pub struct ApiTokenInfo<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::ApiToken,
}

impl<A: App + HasDb + Send + Sync> ApiTokenInfo<A> {
    pub fn new(rec: db::ApiToken) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for ApiTokenInfo<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> ApiTokenInfo<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.name
    }
    async fn enabled(&self) -> bool {
        self.rec.enabled
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn last_used_at(&self) -> Option<i64> {
        self.rec.last_used_at.map(|t| t as i64)
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment.
    async fn created_by(&self, ctx: &Context<'_>) -> Result<Option<User<A>>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rec = loader
            .load_one(UserId(ID(self.rec.created_by_user_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load createdBy via DataLoader: {}", e))?;
        Ok(rec.map(User::new))
    }
}

/// `createApiToken`'s result: the freshly minted [`ApiTokenInfo`] alongside
/// `token`, the full secret — see that mutation's doc comment for why this
/// is the one and only place it appears. Generic over `A` for the same
/// reason as [`Instance`]/[`ApiTokenInfo`] themselves (composes with
/// `build_schema`'s per-binary `A`); not a `#[derive(SimpleObject)]` like
/// [`crate::graphql::upload::AttachmentUpload`] because `ApiTokenInfo<A>` is itself
/// a `#[Object]` type carrying `A`'s bounds, not a plain value type.
#[derive(Debug, PartialEq)]
pub struct CreatedApiToken<A: App + HasDb + Send + Sync> {
    token: String,
    api_token: ApiTokenInfo<A>,
}

impl<A: App + HasDb + Send + Sync> CreatedApiToken<A> {
    pub fn new(token: String, api_token: ApiTokenInfo<A>) -> Self {
        Self { token, api_token }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> CreatedApiToken<A> {
    async fn token(&self) -> &str {
        &self.token
    }
    async fn api_token(&self) -> &ApiTokenInfo<A> {
        &self.api_token
    }
}

pub(super) struct SupportSettingsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    SupportSettingsMutation<A>
{
    /// Add an inbound address to an instance. Owner-or-superuser — see
    /// `Instance::inbound_addresses`'s doc comment. `address` is normalized
    /// and classified (exact vs. `*@domain` wildcard) by
    /// `inbound::routing::classify_for_storage`, the same logic `bin/cli.rs`'s
    /// `address add` uses, so the two can never disagree about what counts as
    /// a valid address.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn add_inbound_address(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        address: String,
    ) -> Result<InboundAddressInfo> {
        let row = settings::add_inbound_address(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &address,
        )
        .await?;
        Ok(row.into())
    }

    /// Remove an inbound address from an instance. Owner-or-superuser — see
    /// `Instance::inbound_addresses`'s doc comment. An address that doesn't
    /// exist, or that belongs to a different instance, is reported the same
    /// "not found" either way — so this can't be used to probe another
    /// instance's addresses.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn remove_inbound_address(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        address: String,
    ) -> Result<bool> {
        settings::remove_inbound_address(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &address,
        )
        .await?;
        Ok(true)
    }

    /// Mint a fresh `mta_` integration token for `instanceId`, scoped to
    /// exactly `submitVerifiedTicket` (see `auth::AuthInfo::ApiToken`'s doc
    /// comment). Owner-or-superuser, the same posture as `addInboundAddress` —
    /// this is instance settings, and the superuser boundary in `CLAUDE.md`
    /// explicitly allows a superuser to manage those without granting any
    /// ticket access.
    ///
    /// **`token` is the only time the full secret ever exists outside the
    /// caller's own storage** — only its sha256 hash is persisted (see
    /// `auth::issue_api_token`), mirroring `issue_user_token`'s "the caller
    /// keeps nothing else" contract. There is no way to recover a lost
    /// secret; the only remedy is deleting the row and minting a new one.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn create_api_token(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        name: String,
    ) -> Result<CreatedApiToken<A>> {
        let new = settings::create_api_token(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &name,
        )
        .await?;
        Ok(CreatedApiToken::new(
            new.secret,
            ApiTokenInfo::new(new.token),
        ))
    }

    /// Rename and/or enable/disable an existing token. Takes only `id` — the
    /// instance it belongs to is a fact of the record, not a caller-supplied
    /// argument — so this mutation carries **no static guard**;
    /// `require_api_token_manager` is the entire authorization story (see
    /// its doc comment). Disabling takes effect on the token's very next
    /// request: `verify_token`'s `mta_` branch checks `enabled` on every
    /// call, and nothing caches the result.
    async fn update_api_token(
        &self,
        ctx: &Context<'_>,
        id: ID,
        name: String,
        enabled: bool,
    ) -> Result<ApiTokenInfo<A>> {
        let row = settings::update_api_token(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            &name,
            enabled,
        )
        .await?;
        Ok(ApiTokenInfo::new(row))
    }

    /// Hard delete — see `db::Handler::delete_api_token`'s doc comment for
    /// why there's no soft-delete marker to set instead. Same no-static-guard,
    /// `require_api_token_manager`-only authorization as
    /// [`Self::update_api_token`].
    async fn delete_api_token(&self, ctx: &Context<'_>, id: ID) -> Result<bool> {
        settings::delete_api_token(&*self.app, actor(ctx).writer()?, id.as_str()).await?;
        Ok(true)
    }

    /// Update the caller's own staff-notification preferences for
    /// `instanceId` (`db::NotificationSettingsPatch`, `SET`-only — see
    /// `CLAUDE.md`'s omit-optional-attributes house rule). Member-only,
    /// resolved via `list_memberships_by_user(caller)` filtered to
    /// `instanceId` — never an `instanceId` argument trusted on its own,
    /// the same "never trust an id argument" posture as
    /// `require_ticket_member` — so this can only ever touch the caller's
    /// *own* membership row, which is also what makes
    /// `MembershipInfo::notification_settings`'s self-only guard
    /// meaningful: there is no mutation that can set anyone else's.
    /// Returns the membership merged onto its current settings, without a
    /// second read of the row this just wrote.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn update_notification_settings(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        settings: NotificationSettingsInput,
    ) -> Result<MembershipInfo<A>> {
        let (membership, instance) = settings::update_notification_settings(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            settings.into(),
        )
        .await?;
        Ok(MembershipInfo::new(membership, Instance::new(instance)))
    }
}
