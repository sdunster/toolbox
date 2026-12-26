//! Connected AI apps: the consent screen and the grants it makes. See
//! `account::service::oauth_grants`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, Object, SimpleObject};

use crate::account::service::oauth_grants;
use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::convert::id_strings;

/// A user's "connected AI app" — an authorized OAuth client. Never exposes the
/// token hashes or the (self-claimed, DCR-issued) `client_id`; the redirect
/// host is what actually identifies the client to a viewer, same reasoning as
/// `OAuthAuthorizationRequest` on the consent screen.
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthGrant {
    rec: db::OAuthGrant,
}

impl OAuthGrant {
    pub(crate) fn new(rec: db::OAuthGrant) -> Self {
        Self { rec }
    }
}

#[Object]
impl OAuthGrant {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn client_name(&self) -> &str {
        &self.rec.client_name
    }
    /// Host the client's tokens redirect back to. Shown alongside the
    /// (unauthenticated, self-claimed) client name, same as on the consent
    /// screen.
    async fn redirect_host(&self) -> String {
        oauth_grants::redirect_host(&self.rec.redirect_uri)
            .unwrap_or_else(|| self.rec.redirect_uri.clone())
    }
    async fn scope(&self) -> &str {
        &self.rec.scope
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn last_used_at(&self) -> Option<i64> {
        self.rec.last_used_at.map(|t| t as i64)
    }
    /// When this grant's refresh token stops working if it's never used
    /// again. Sliding: it moves out on every refresh, up to the grant's
    /// absolute cap (not exposed — a grant in active use never approaches it).
    async fn refresh_expires_at(&self) -> i64 {
        self.rec.refresh_expires_at as i64
    }
    /// The only instances this connection can reach, as chosen when it was
    /// approved; `null` is every instance the user belongs to.
    async fn instance_ids(&self) -> Option<Vec<ID>> {
        self.rec
            .instance_ids
            .as_ref()
            .map(|ids| ids.iter().map(|id| ID(id.clone())).collect())
    }
    /// The connection can look but not change anything.
    async fn read_only(&self) -> bool {
        self.rec.read_only
    }
}

/// What the OAuth consent screen needs to show before a user approves or denies
/// an authorization request: the client's self-claimed name, and — the one
/// value that actually matters, since dynamic client registration is
/// unauthenticated — the host it will redirect back to.
#[derive(SimpleObject, Clone, Debug)]
pub struct OAuthAuthorizationRequest {
    pub client_name: String,
    pub redirect_host: String,
}

pub(super) struct OauthGrantsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> OauthGrantsQuery<A> {
    /// Look up an OAuth client + redirect URI before showing the consent
    /// screen. Deliberately returns nothing about the client beyond its
    /// (self-claimed, since registration is unauthenticated) name and the
    /// redirect host — the consent page shows the host prominently precisely
    /// because the name alone can't be trusted. A signed-in `User` only: a
    /// `Requester` capability token is not someone who can grant access.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn oauth_authorization_request(
        &self,
        ctx: &Context<'_>,
        client_id: String,
        redirect_uri: String,
    ) -> Result<OAuthAuthorizationRequest> {
        let request = oauth_grants::authorization_request(actor(ctx), &client_id, &redirect_uri)?;
        Ok(OAuthAuthorizationRequest {
            client_name: request.client_name,
            redirect_host: request.redirect_host,
        })
    }
}

pub(super) struct OauthGrantsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    OauthGrantsMutation<A>
{
    /// Approve an OAuth authorization request: the user has seen the consent
    /// screen (`oauthAuthorizationRequest`) and clicked "Approve". Mints a
    /// single-use authorization code and returns the client's `redirect_uri`
    /// with `code` (and `state`, if given) appended — the caller just navigates
    /// there.
    ///
    /// `User` only (a web session, `mtu_`): an `mtoa_` OAuth token never reaches
    /// GraphQL at all, so an MCP client can't approve further grants for itself.
    /// Re-validates the client id and redirect URI itself rather than trusting
    /// whatever the consent page last read: nothing stops a client from calling
    /// this directly, so every check the query made is repeated here.
    ///
    /// `instanceIds` limits the connection to those instances (each must be
    /// one the caller belongs to; omitted means all of them, including any
    /// joined later) and `readOnly` to looking without changing anything.
    /// Both are the user's choice on the consent screen — nothing in the
    /// client's own request can set or widen them. They can be changed later
    /// by the user with `updateOauthGrant`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    #[allow(clippy::too_many_arguments)]
    async fn approve_oauth_authorization(
        &self,
        ctx: &Context<'_>,
        client_id: String,
        redirect_uri: String,
        code_challenge: String,
        code_challenge_method: String,
        scope: Option<String>,
        resource: Option<String>,
        state: Option<String>,
        instance_ids: Option<Vec<ID>>,
        read_only: Option<bool>,
    ) -> Result<String> {
        oauth_grants::approve(
            &*self.app,
            actor(ctx).writer()?,
            oauth_grants::Approval {
                client_id,
                redirect_uri,
                code_challenge,
                code_challenge_method,
                scope,
                resource,
                state,
                instance_ids: instance_ids.map(id_strings),
                read_only: read_only.unwrap_or(false),
            },
        )
        .await
    }

    /// Revoke one of the caller's own "connected AI apps". Same ownership-hiding
    /// "not found" as [`Self::delete_passkey`]: a grant that doesn't exist and
    /// one that belongs to someone else fail identically, so a caller can't
    /// probe for other users' grant ids. Deliberately **not** superuser-
    /// overridable — a superuser can't list another user's grants either (see
    /// `User.oauthGrants`), and disabling a user already stops every credential
    /// of theirs, this one included, via `fetch_update_user_auth_info`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn revoke_oauth_grant(&self, ctx: &Context<'_>, id: ID) -> Result<bool> {
        oauth_grants::revoke(&*self.app, actor(ctx).writer()?, id.as_str()).await?;
        Ok(true)
    }

    /// Change the limits of one of the caller's own "connected AI apps": which
    /// instances it may reach (`instanceIds`, `null` = every instance, including
    /// any joined later) and whether it is `readOnly`. A full replace, with the
    /// same validation as approval (each id one of the caller's memberships).
    /// Same ownership-hiding "not found" and no superuser override as
    /// [`Self::revoke_oauth_grant`]. Needs a real user session (`mtu_`): an
    /// `mtoa_` token never reaches GraphQL, so a connection can't widen itself.
    /// Takes effect on the connection's next request — limits are read from the
    /// grant on every verify — and touches no token.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_oauth_grant(
        &self,
        ctx: &Context<'_>,
        id: ID,
        instance_ids: Option<Vec<ID>>,
        read_only: bool,
    ) -> Result<OAuthGrant> {
        let row = oauth_grants::update(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            instance_ids.map(id_strings),
            read_only,
        )
        .await?;
        Ok(OAuthGrant::new(row))
    }
}
