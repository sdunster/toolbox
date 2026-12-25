//! Connected AI apps: what the consent screen shows and does, and the
//! connections (grants) a user has approved. Turning an approval into tokens
//! is `crate::oauth_http`'s job, and verifying one `crate::oauth`'s.
//!
//! **A grant is its own user's**, superusers included. Someone else's id and
//! one that doesn't exist fail the same way, so ids can't be probed.

use anyhow::{Context as _, Result, anyhow};

use super::{own_session, signed_in};
use crate::access::{Actor, User, Writer};
use crate::app::HasDb;
use crate::auth;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::oauth::{self, ClientRegistration};
use crate::oauth_http::{
    AuthCodePayload, OAUTH_CODE_STATE_KIND, OAUTH_CODE_TTL_S, oauth_code_state_id,
};

/// What a user is shown before approving a connection. The name is the
/// client's own claim; the host is where the credentials will actually go.
#[derive(Clone, Debug)]
pub struct AuthorizationRequest {
    pub client_name: String,
    pub redirect_host: String,
}

/// An authorization request as the client made it, and the limits the user
/// chose on the consent screen.
#[derive(Clone, Debug, Default)]
pub struct Approval {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub scope: Option<String>,
    pub resource: Option<String>,
    pub state: Option<String>,
    /// The only instances the connection may reach; `None` is every one the
    /// user belongs to, including any joined later.
    pub instance_ids: Option<Vec<String>>,
    pub read_only: bool,
}

/// Look up the client asking for access, for the consent screen.
pub fn authorization_request(
    who: Actor<'_>,
    client_id: &str,
    redirect_uri: &str,
) -> Result<AuthorizationRequest> {
    signed_in(who)?;
    let registration = registered_client(client_id, redirect_uri)?;
    let redirect_host =
        redirect_host(redirect_uri).ok_or_else(|| anyhow!("redirect_uri has no host"))?;
    Ok(AuthorizationRequest {
        client_name: registration.client_name,
        redirect_host,
    })
}

/// Approve a connection: mint a single-use authorization code and return the
/// client's redirect URI carrying it. Needs the user's own session. Checks
/// everything [`authorization_request`] did again, since nothing makes a caller
/// ask that first.
pub async fn approve(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    input: Approval,
) -> Result<String> {
    let user = own_session(*who)?;
    let instance_ids = chosen_instances(user, input.instance_ids)?;

    let registration = registered_client(&input.client_id, &input.redirect_uri)?;
    if input.code_challenge_method != "S256" {
        return Err(anyhow!("code_challenge_method must be S256"));
    }
    // RFC 7636 S256 challenges are exactly the base64url (no padding)
    // encoding of a 32-byte SHA-256 digest: always 43 characters.
    if input.code_challenge.len() != 43
        || !input
            .code_challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(anyhow!(
            "code_challenge does not look like a valid S256 challenge"
        ));
    }
    if let Some(scope) = &input.scope
        && scope != oauth::DEFAULT_SCOPE
    {
        return Err(anyhow!("Unsupported scope: {scope:?}"));
    }

    let now = crate::clock::now_sec();
    let code = crate::nonce::generate_nonce(32);
    let payload = AuthCodePayload {
        user_id: user.id.to_string(),
        client_id: input.client_id,
        client_name: registration.client_name,
        redirect_uri: input.redirect_uri.clone(),
        code_challenge: input.code_challenge,
        scope: input.scope,
        resource: input.resource,
        instance_ids,
        read_only: input.read_only,
    };
    let payload_json =
        serde_json::to_string(&payload).context("serializing authorization code payload")?;
    app.db()
        .put_ephemeral_state(
            &oauth_code_state_id(&auth::hash_token(&code)),
            OAUTH_CODE_STATE_KIND,
            &payload_json,
            now + OAUTH_CODE_TTL_S,
        )
        .await?;

    let mut url = url::Url::parse(&input.redirect_uri)
        .map_err(|_| anyhow!("redirect_uri is not a valid URL"))?;
    url.query_pairs_mut().append_pair("code", &code);
    if let Some(state) = &input.state {
        url.query_pairs_mut().append_pair("state", state);
    }
    Ok(url.to_string())
}

/// A user's connected apps, newest first, for that user only: `FORBIDDEN` for
/// anyone else, a superuser included. Leaves out any already past its expiry,
/// since DynamoDB's deletion lags behind it.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    user_id: &str,
) -> Result<Vec<db::OAuthGrant>> {
    let user = signed_in(who)?;
    if user.id != user_id {
        return Err(ApiError::forbidden("Cannot view another user's connected apps").into());
    }
    let now = crate::clock::now_sec();
    let mut grants = app
        .db()
        .list_oauth_grants_by_user(user_id)
        .await?
        .into_iter()
        .filter(|g| g.expires_at > now && g.refresh_expires_at > now)
        .collect::<Vec<_>>();
    grants.sort_by_key(|g| std::cmp::Reverse(g.created_at));
    Ok(grants)
}

/// Replace the limits of one of the caller's own connections, checked like an
/// approval's. Needs the user's own session, so a connection can't widen
/// itself. It applies from the connection's next request, and touches no token.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    instance_ids: Option<Vec<String>>,
    read_only: bool,
) -> Result<db::OAuthGrant> {
    let user = own_session(*who)?;
    let mut grant = own_grant(app, user, id).await?;
    let instance_ids = chosen_instances(user, instance_ids)?;

    app.db()
        .update_oauth_grant(
            id,
            db::OAuthGrantUpdateShape::SetLimits {
                instance_ids: instance_ids.clone(),
                read_only,
            },
        )
        .await?;
    grant.instance_ids = instance_ids;
    grant.read_only = read_only;
    Ok(grant)
}

/// Disconnect one of the caller's own connected apps.
pub async fn revoke(app: &(impl HasDb + Sync), who: Writer<'_>, id: &str) -> Result<()> {
    let user = signed_in(*who)?;
    own_grant(app, user, id).await?;
    app.db().delete_oauth_grant(id).await?;
    Ok(())
}

/// The host a client's credentials are sent to.
pub fn redirect_host(redirect_uri: &str) -> Option<String> {
    url::Url::parse(redirect_uri)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
}

/// One of `user`'s grants, with the same error for someone else's as for one
/// that doesn't exist.
async fn own_grant(app: &(impl HasDb + Sync), user: User<'_>, id: &str) -> Result<db::OAuthGrant> {
    let grant = app
        .db()
        .get_oauth_grant(id)
        .await?
        .ok_or_else(|| anyhow!("OAuth grant not found"))?;
    if grant.user_id != user.id {
        return Err(anyhow!("OAuth grant not found"));
    }
    Ok(grant)
}

/// The client a `client_id` encodes, if this server signed it and it
/// registered `redirect_uri`.
fn registered_client(client_id: &str, redirect_uri: &str) -> Result<ClientRegistration> {
    let registration = oauth::client_id_key_from_env()
        .and_then(|key| oauth::decode_client_id(&key, client_id))
        .ok_or_else(|| anyhow!("Unknown or invalid client"))?;
    if !registration.redirect_uris.iter().any(|u| u == redirect_uri) {
        return Err(anyhow!("redirect_uri is not registered for this client"));
    }
    Ok(registration)
}

/// Check the instances a connection is to be limited to: each must be one of
/// `user`'s own.
fn chosen_instances(user: User<'_>, chosen: Option<Vec<String>>) -> Result<Option<Vec<String>>> {
    chosen
        .map(|ids| oauth::validate_grant_instances(&ids, user.memberships))
        .transpose()
        .map_err(|e| anyhow!(e))
}
