//! Signing in with an emailed code, and signing out.

use anyhow::Result;
use tracing::{info, warn};

use super::one;
use crate::access::{User, Writer};
use crate::app::{App, HasDb, HasMail};
use crate::auth::{self, LOGIN_CODE_DIGITS, LOGIN_CODE_MAX_ATTEMPTS, LOGIN_CODE_RATE_LIMIT_S};
use crate::db;
use crate::db::prelude::*;
use crate::mail::Handler as _;

/// Email a login code. **Takes no caller**, being for someone with no
/// credential, and **returns nothing whatever happened**: a malformed or
/// unknown address, a disabled user, a failed Turnstile challenge, the rate
/// limit and a failed send are only logged, so none can be told from success.
///
/// The address is normalized once ([`db::normalize_user_email`]) and that form
/// used throughout, here and in [`verify_code`], so signing in ignores case.
pub async fn request_code(
    app: &(impl HasDb + HasMail + Sync),
    email: &str,
    turnstile_token: Option<&str>,
    remote_ip: Option<&str>,
) {
    let email = match db::normalize_user_email(email) {
        Ok(e) => e,
        Err(e) => {
            info!("request_auth_code: malformed email: {e}");
            return;
        }
    };

    match crate::turnstile::verify(turnstile_token, remote_ip).await {
        Ok(true) => {}
        Ok(false) => {
            info!("Turnstile challenge failed for request_auth_code");
            return;
        }
        Err(e) => {
            warn!("Turnstile error in request_auth_code: {:#}", e);
            return;
        }
    }

    let user_id = match app.db().get_user_id_by_email(&email).await {
        Ok(Some(id)) => id,
        Ok(None) => return,
        Err(e) => {
            warn!("DB error looking up user in request_auth_code: {:#}", e);
            return;
        }
    };

    match app.db().get_users(&[&user_id]).await {
        Ok(users) => match one(users) {
            Some(user) if user.enabled => {}
            _ => {
                info!("request_auth_code: user disabled or missing id={}", user_id);
                return;
            }
        },
        Err(e) => {
            warn!(
                "DB error checking user enabled in request_auth_code: {:#}",
                e
            );
            return;
        }
    }

    let now = crate::clock::now_sec();

    let code = crate::nonce::generate_code(LOGIN_CODE_DIGITS);

    // Log only in debug builds, so a code never reaches a production log.
    #[cfg(debug_assertions)]
    info!("Email login code for email={}: {}", email, code);

    let code_hash = auth::hash_token(&code);
    let expires_at = crate::expire::ExpirePolicy::LoginCode.expires_at(now);

    // At most one code per LOGIN_CODE_RATE_LIMIT_S per address. As a new code
    // starts with no attempts made, this is also what bounds guessing.
    match app
        .db()
        .put_login_code(&email, &code_hash, expires_at, now, LOGIN_CODE_RATE_LIMIT_S)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            info!("Rate limit hit for request_auth_code email={}", email);
            return;
        }
        Err(e) => {
            warn!("Failed to store login code: {:#}", e);
            return;
        }
    }

    let subject = "Your Toolbox login code";
    let body = format!(
        "Your login code is: {code}\n\n\
         This code expires in 10 minutes. Do not share it.\n\n\
         If you did not request this code, you can ignore this email."
    );

    info!(user_id = %user_id, "Sending login code to {}", email);
    if let Err(e) = app.mail().send_plain_text(&email, subject, &body).await {
        warn!("Failed to send login code email to {}: {:#}", email, e);
    }
}

/// Exchange a code from [`request_code`] for a new `mtu_` session token.
/// **Takes no caller**, and is `None` on every failure, so a wrong code, an
/// expired one, one never sent and a disabled user look the same. An attempt is
/// counted before the code is compared, and a code that matches is used up
/// before anything else is looked at.
pub async fn verify_code(
    app: &(impl App + HasDb + Sync),
    email: &str,
    code: &str,
) -> Option<String> {
    let email = match db::normalize_user_email(email) {
        Ok(e) => e,
        Err(e) => {
            info!("verify_auth_code: malformed email: {e}");
            return None;
        }
    };
    let now = crate::clock::now_sec();

    // Counted before the code is compared, and in the same write that checks the
    // limit, so sending guesses all at once gains nothing.
    let record = match app
        .db()
        .count_login_code_attempt(&email, now, LOGIN_CODE_MAX_ATTEMPTS)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            info!(
                "verify_auth_code: no code, an expired one or too many attempts for email={}",
                email
            );
            return None;
        }
        Err(e) => {
            warn!("DB error in verify_auth_code: {:#}", e);
            return None;
        }
    };

    if record.code_hash != auth::hash_token(code) {
        info!("verify_auth_code: wrong code for email={}", email);
        return None;
    }

    // One code signs in once: only the request that used it up goes on.
    match app.db().take_login_code(&email, &record.code_hash).await {
        Ok(true) => {}
        Ok(false) => {
            info!("verify_auth_code: code already used for email={}", email);
            return None;
        }
        Err(e) => {
            warn!("DB error using up a login code: {:#}", e);
            return None;
        }
    }

    let user_id = match app.db().get_user_id_by_email(&email).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            warn!("verify_auth_code: user not found for email={}", email);
            return None;
        }
        Err(e) => {
            warn!("DB error fetching user in verify_auth_code: {:#}", e);
            return None;
        }
    };

    match app.db().get_users(&[&user_id]).await {
        Ok(users) => match one(users) {
            Some(user) if user.enabled => {}
            _ => {
                info!("verify_auth_code: user disabled or missing id={}", user_id);
                return None;
            }
        },
        Err(e) => {
            warn!(
                "DB error checking user enabled in verify_auth_code: {:#}",
                e
            );
            return None;
        }
    }

    match auth::issue_user_token(app, &user_id).await {
        Ok(token) => {
            info!("Issued user token for user_id={}", user_id);
            Some(token)
        }
        Err(e) => {
            warn!("Failed to issue user token: {:#}", e);
            None
        }
    }
}

/// Revoke the session token the caller presented, and no other. Nothing to do,
/// and no error, for a caller without one: the holder of a submit token, a
/// connected app, an impersonated dev session.
pub async fn logout(app: &(impl HasDb + Sync), who: Writer<'_>) -> Result<()> {
    who.require_authenticated()?;
    if let Ok(User {
        token_id: Some(token_id),
        ..
    }) = who.require_user()
    {
        app.db().delete_user_token(token_id).await?;
    }
    Ok(())
}
