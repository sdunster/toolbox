//! Passkeys (WebAuthn): registering, signing in with, and managing them. See
//! `account::service::passkeys`.

use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Object, SimpleObject};
use webauthn_rs::prelude::Webauthn;

use crate::account::service::passkeys;
use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};

/// Metadata for a stored passkey credential — never the credential itself (no
/// private key material, no raw `passkey_json`).
#[derive(SimpleObject, Clone, Debug)]
pub struct PasskeyInfo {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

impl From<db::WebauthnCredential> for PasskeyInfo {
    fn from(c: db::WebauthnCredential) -> Self {
        Self {
            id: c.id,
            name: c.name,
            created_at: c.created_at as i64,
            last_used_at: c.last_used_at.map(|t| t as i64),
        }
    }
}

#[derive(SimpleObject)]
struct PasskeyChallenge {
    challenge_id: String,
    options_json: String,
}

impl From<passkeys::Challenge> for PasskeyChallenge {
    fn from(c: passkeys::Challenge) -> Self {
        Self {
            challenge_id: c.id,
            options_json: c.options_json,
        }
    }
}

pub(super) struct PasskeysMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> PasskeysMutation<A> {
    /// Start passkey registration for the authenticated user. Returns a JSON
    /// challenge to pass to the browser's WebAuthn API.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn begin_passkey_registration(&self, ctx: &Context<'_>) -> Result<PasskeyChallenge> {
        let webauthn = ctx.data_unchecked::<Arc<Webauthn>>();
        let begun =
            passkeys::begin_registration(&*self.app, actor(ctx).writer()?, webauthn).await?;
        Ok(begun.into())
    }

    /// Finish passkey registration: verify the browser response and store the
    /// credential.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn finish_passkey_registration(
        &self,
        ctx: &Context<'_>,
        challenge_id: String,
        credential_json: String,
        name: String,
    ) -> Result<PasskeyInfo> {
        let row = passkeys::finish_registration(
            &*self.app,
            actor(ctx).writer()?,
            ctx.data_unchecked::<Arc<Webauthn>>(),
            &challenge_id,
            &credential_json,
            &name,
        )
        .await?;
        Ok(row.into())
    }

    /// Start a discoverable passkey login (no username required). Returns a JSON
    /// challenge to pass to the browser's WebAuthn API.
    async fn begin_passkey_login(&self, ctx: &Context<'_>) -> Result<PasskeyChallenge> {
        let begun =
            passkeys::begin_login(&*self.app, ctx.data_unchecked::<Arc<Webauthn>>()).await?;
        Ok(begun.into())
    }

    /// Finish passkey login: verify the browser response and return an opaque
    /// `mtu_` token. `null` when the passkey is refused (an unknown, used or
    /// expired challenge, an unknown credential, an answer that doesn't verify, a
    /// disabled user). An error is a fault of the server's and says nothing about
    /// the passkey.
    async fn finish_passkey_login(
        &self,
        ctx: &Context<'_>,
        challenge_id: String,
        credential_json: String,
    ) -> Result<Option<String>> {
        passkeys::finish_login(
            &*self.app,
            ctx.data_unchecked::<Arc<Webauthn>>(),
            &challenge_id,
            &credential_json,
        )
        .await
    }

    /// Rename one of the authenticated user's passkeys. A credential belonging
    /// to someone else reports the same "not found" as a nonexistent one — never
    /// "belongs to another user" — so this can't be used to probe who owns a
    /// guessed credential id.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn rename_passkey(
        &self,
        ctx: &Context<'_>,
        id: String,
        name: String,
    ) -> Result<PasskeyInfo> {
        let row = passkeys::rename(&*self.app, actor(ctx).writer()?, &id, &name).await?;
        Ok(row.into())
    }

    /// Delete one of the authenticated user's passkeys. Same ownership-hiding
    /// "not found" as [`Self::rename_passkey`].
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn delete_passkey(&self, ctx: &Context<'_>, id: String) -> Result<bool> {
        passkeys::delete(&*self.app, actor(ctx).writer()?, &id).await?;
        Ok(true)
    }
}
