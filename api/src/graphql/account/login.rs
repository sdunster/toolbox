//! Signing in with an emailed code, and signing out. See `account::service::login`.

use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Object};

use crate::account::service::login;
use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};

pub(super) struct LoginMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> LoginMutation<A> {
    /// Request an email login code. **Always returns `true`**, whether or not the
    /// address belongs to a real, enabled user — telling the caller otherwise
    /// would let anyone enumerate registered emails one guess at a time. Every
    /// early-return path below exists to preserve that: a bad Turnstile token, an
    /// unknown/disabled user, a malformed email, and a rate-limit hit are all
    /// indistinguishable from the outside. `email` is normalized
    /// ([`db::normalize_user_email`]) once, up front, and the normalized form is
    /// used for every lookup/write below (`get_user_id_by_email`, the
    /// `login_code` row, the mail send) — this is what makes login
    /// case-insensitive: `Bob@Example.com` finds the same user and `login_code`
    /// row as `bob@example.com`.
    async fn request_auth_code(
        &self,
        ctx: &Context<'_>,
        email: String,
        turnstile_token: Option<String>,
    ) -> bool {
        let remote_ip = ctx
            .data_opt::<crate::graphql::ClientIp>()
            .and_then(|ip| ip.0.as_deref());
        login::request_code(&*self.app, &email, turnstile_token.as_deref(), remote_ip).await;
        true
    }

    /// Verify an email login code and return an opaque `mtu_` token on success.
    /// **Returns `null` on every failure path** — expired, wrong code, too many
    /// attempts, unknown/disabled user, malformed email — so the response never
    /// tells the caller which step failed. `email` is normalized
    /// ([`db::normalize_user_email`]) once, up front, exactly like
    /// [`Self::request_auth_code`], so a differently-cased address still
    /// resolves to the `login_code` row `requestAuthCode` wrote.
    async fn verify_auth_code(&self, email: String, code: String) -> Option<String> {
        login::verify_code(&*self.app, &email, &code).await
    }

    /// Revoke the calling token, if there is one to revoke (a `Requester`
    /// capability token, or an impersonated dev-auth session, has none — this is
    /// still a harmless `true` for either).
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn logout(&self, ctx: &Context<'_>) -> Result<bool> {
        login::logout(&*self.app, actor(ctx).writer()?).await?;
        Ok(true)
    }
}
