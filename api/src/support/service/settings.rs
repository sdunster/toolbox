//! A support instance's settings: the addresses its mail arrives at and the
//! tokens other services open tickets with, which take an owner or a
//! superuser; and each member's own notification preferences, which are
//! nobody else's business.

use anyhow::{Result, anyhow};

use super::{one, require_text, support_instance};
use crate::access::{Actor, Writer};
use crate::app::{App, HasDb};
use crate::auth;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::inbound::routing;

/// Longest name of an integration token, in characters.
const MAX_API_TOKEN_NAME_LEN: usize = 100;

/// An integration token just minted.
#[derive(Clone)]
pub struct NewApiToken {
    pub token: db::ApiToken,
    /// The credential itself. Only its hash is stored, so this is the one time
    /// it can be shown.
    pub secret: String,
}

/// Every address whose mail opens tickets in this instance.
pub async fn inbound_addresses(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<db::InboundAddress>> {
    who.require_owner_or_superuser(instance_id)?;
    Ok(app
        .db()
        .list_inbound_addresses_by_instance(instance_id)
        .await?)
}

/// Send an address's mail to this instance: an exact address, or `*@domain`. One
/// that already goes somewhere is `CONFLICT`.
pub async fn add_inbound_address(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    address: &str,
) -> Result<db::InboundAddress> {
    who.require_owner_or_superuser(instance_id)?;
    support_instance(app, instance_id).await?;
    let (normalized, kind) = routing::classify_for_storage(address).map_err(ApiError::forbidden)?;
    if let Some(existing) = app.db().get_inbound_address(&normalized).await? {
        return Err(ApiError::conflict(format!(
            "{normalized} is already mapped to instance {}",
            existing.instance_id
        ))
        .into());
    }
    let created = app
        .db()
        .create_inbound_address(&normalized, instance_id, kind)
        .await?;
    Ok(created)
}

/// Stop an address's mail going to this instance. `NOT_FOUND` for one it doesn't
/// have, whether or not another instance does.
pub async fn remove_inbound_address(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    address: &str,
) -> Result<()> {
    who.require_owner_or_superuser(instance_id)?;
    let normalized = address.trim().to_lowercase();
    let existing = app
        .db()
        .get_inbound_address(&normalized)
        .await?
        .filter(|a| a.instance_id == instance_id)
        .ok_or_else(|| ApiError::not_found("InboundAddress", &normalized))?;
    app.db().delete_inbound_address(&existing.address).await?;
    Ok(())
}

/// An instance's integration tokens, oldest first. Never the secrets, which
/// aren't kept.
pub async fn api_tokens(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<db::ApiToken>> {
    who.require_owner_or_superuser(instance_id)?;
    let mut tokens = app.db().list_api_tokens_by_instance(instance_id).await?;
    tokens.sort_by_key(|t| t.created_at);
    Ok(tokens)
}

/// Mint an integration token for this instance. All it can do is open tickets
/// there ([`super::submit::submit_verified`]).
pub async fn create_api_token(
    app: &(impl App + HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    name: &str,
) -> Result<NewApiToken> {
    let user_id = who.require_owner_or_superuser(instance_id)?;
    let name = require_token_name(name)?;

    support_instance(app, instance_id).await?;

    let (token, secret) = auth::issue_api_token(app, instance_id, name, user_id).await?;
    Ok(NewApiToken { token, secret })
}

/// Rename an integration token, and turn it on or off, which takes effect on its
/// very next use.
pub async fn update_api_token(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    name: &str,
    enabled: bool,
) -> Result<db::ApiToken> {
    let existing = require_api_token_manager(app, *who, id).await?;
    let name = require_token_name(name)?;
    app.db()
        .update_api_token(
            &existing.id,
            db::ApiTokenUpdateShape::Fields { name, enabled },
        )
        .await?;
    Ok(db::ApiToken {
        name: name.to_string(),
        enabled,
        ..existing
    })
}

/// Delete an integration token for good.
pub async fn delete_api_token(app: &(impl HasDb + Sync), who: Writer<'_>, id: &str) -> Result<()> {
    let existing = require_api_token_manager(app, *who, id).await?;
    app.db().delete_api_token(&existing.id).await?;
    Ok(())
}

/// Change the caller's own notification preferences for an instance they belong
/// to; a setting left out keeps its value. There is no way to change anyone
/// else's: the membership is found from who is asking. Returns it as it now
/// stands, with its instance.
pub async fn update_notification_settings(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    patch: db::NotificationSettingsPatch,
) -> Result<(db::Membership, db::Instance)> {
    let user_id = who.require_member(instance_id)?;
    let membership = app
        .db()
        .list_memberships_by_user(user_id)
        .await?
        .into_iter()
        .find(|m| m.instance_id == instance_id)
        .ok_or_else(|| ApiError::not_found("Membership", instance_id))?;

    if !patch.is_empty() {
        app.db()
            .update_membership_notification_settings(&membership.id, &patch)
            .await?;
    }
    let notification_settings = patch.merged_onto(membership.notification_settings);

    let instance = one(app.db().get_instances(&[instance_id]).await?)
        .ok_or_else(|| ApiError::not_found("Instance", instance_id))?;

    Ok((
        db::Membership {
            notification_settings,
            ..membership
        },
        instance,
    ))
}

/// A membership's notification preferences, for the member themselves.
/// `FORBIDDEN` for anyone else, a superuser included, rather than the
/// defaults, which would look like an answer.
pub fn notification_settings(
    who: Actor<'_>,
    membership: &db::Membership,
) -> Result<db::NotificationSettings> {
    let user = who.require_user()?;
    if user.id != membership.user_id {
        return Err(
            ApiError::forbidden("Cannot view another member's notification settings").into(),
        );
    }
    Ok(membership.notification_settings)
}

/// The authorization of an operation on one integration token, which takes
/// only its id: an owner of *its* instance, or a superuser. Someone who isn't
/// a user is refused before the fetch, so learns nothing about the id; for a
/// user, one that doesn't exist and one they may not manage are the same
/// `NOT_FOUND`.
async fn require_api_token_manager(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::ApiToken> {
    let user = who.require_user()?;
    let token = app.db().get_api_token(id).await?;
    Ok(user.owner_or_superuser_record("ApiToken", id, token, |t| &t.instance_id)?)
}

fn require_token_name(raw: &str) -> Result<&str> {
    let name = require_text(raw, "name")?;
    if name.chars().count() > MAX_API_TOKEN_NAME_LEN {
        return Err(anyhow!(
            "name cannot be longer than {MAX_API_TOKEN_NAME_LEN} characters"
        ));
    }
    Ok(name)
}
