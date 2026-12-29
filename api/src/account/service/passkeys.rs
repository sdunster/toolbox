//! Passkeys: registering one, signing in with one, and managing one's own.
//!
//! Each WebAuthn ceremony is a `begin` and a `finish`, joined by a challenge
//! kept for five minutes. A registration challenge belongs to the user who
//! began it and can't be finished by another, nor used to sign in.

use anyhow::{Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tracing::info;
use webauthn_rs::prelude::*;

use super::{one, own_session, signed_in};
use crate::access::{Actor, Writer};
use crate::app::{App, HasDb};
use crate::auth;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;

/// Passkeys a single user may register. Matches seslogin's cap; re-checked after
/// the WebAuthn ceremony completes (see [`finish_registration`]) to close
/// the race between the pre-check and the write.
const MAX_PASSKEYS_PER_USER: usize = 10;

/// A ceremony that has begun: what the browser's WebAuthn API is given, and
/// the id to finish it with.
pub struct Challenge {
    pub id: String,
    pub options_json: String,
}

/// Start registering a passkey for the caller. Needs their own session: a
/// passkey signs in with none of a connection's limits.
pub async fn begin_registration(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    webauthn: &Webauthn,
) -> Result<Challenge> {
    let user_id = own_session(*who)?.id;

    let count = app.db().count_webauthn_credentials_by_user(user_id).await?;
    if count >= MAX_PASSKEYS_PER_USER {
        return Err(anyhow!(
            "Maximum of {MAX_PASSKEYS_PER_USER} passkeys allowed"
        ));
    }

    let existing = app.db().list_webauthn_credentials_by_user(user_id).await?;

    // The user handle stays tied to the (immutable) user id so a passkey
    // keeps working if the user's email changes. Only the display name —
    // what the OS/password manager shows — uses the email.
    let user_uuid = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, user_id.as_bytes());
    let display_name = one(app.db().get_users(&[user_id]).await?)
        .map(|u| u.email)
        .unwrap_or_else(|| user_id.to_string());

    let existing_cred_ids: Vec<CredentialID> = existing
        .iter()
        .filter_map(|c| {
            serde_json::from_str::<Passkey>(&c.passkey_json)
                .ok()
                .map(|pk| pk.cred_id().clone())
        })
        .collect();

    let exclude = if existing_cred_ids.is_empty() {
        None
    } else {
        Some(existing_cred_ids)
    };

    let (ccr, reg_state) =
        webauthn.start_passkey_registration(user_uuid, &display_name, &display_name, exclude)?;

    // Force the credential to be discoverable (a resident key). webauthn-rs's
    // registration options don't expose a builder knob for the modern
    // `residentKey` field (only the legacy `requireResidentKey` boolean), so
    // inject `residentKey: "required"` into the options JSON before handing
    // it to the browser. A platform authenticator makes a credential
    // discoverable by default, but a security key may not unless asked — and
    // a non-discoverable credential can't be used by [`begin_login`]'s
    // usernameless flow. [`finish_registration`] doesn't validate
    // residency itself, so there's no verification mismatch from patching
    // the request but not the response.
    let mut options_value = serde_json::to_value(&ccr.public_key)
        .map_err(|e| anyhow!("Failed to serialize registration options: {e}"))?;
    if let Some(sel) = options_value
        .get_mut("authenticatorSelection")
        .and_then(|v| v.as_object_mut())
    {
        sel.insert("residentKey".to_string(), serde_json::json!("required"));
        sel.insert("requireResidentKey".to_string(), serde_json::json!(true));
    }
    let options_json = serde_json::to_string(&options_value)
        .map_err(|e| anyhow!("Failed to serialize registration options: {e}"))?;
    let state_json = serde_json::to_string(&reg_state)
        .map_err(|e| anyhow!("Failed to serialize registration state: {e}"))?;

    let challenge_id = nanoid::nanoid!(32);
    let expires_at = crate::expire::ExpirePolicy::WebauthnChallenge.from_now();

    app.db()
        .put_webauthn_state(&challenge_id, "reg", Some(user_id), &state_json, expires_at)
        .await?;

    Ok(Challenge {
        id: challenge_id,
        options_json,
    })
}

/// Finish registering: check the browser's answer to the caller's own
/// challenge and store the credential.
pub async fn finish_registration(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    webauthn: &Webauthn,
    challenge_id: &str,
    credential_json: &str,
    name: &str,
) -> Result<db::WebauthnCredential> {
    let user_id = own_session(*who)?.id;

    let state_record = app
        .db()
        .get_webauthn_state(challenge_id)
        .await?
        .ok_or_else(|| anyhow!("Registration challenge not found or expired"))?;

    if state_record.kind != "reg" {
        return Err(anyhow!("Invalid challenge kind"));
    }
    if state_record.user_id.as_deref() != Some(user_id) {
        return Err(anyhow!("Challenge belongs to a different user"));
    }

    let now = crate::clock::now_sec();
    if now >= state_record.expires_at {
        let _ = app.db().delete_webauthn_state(challenge_id).await;
        return Err(anyhow!("Registration challenge expired"));
    }

    let reg_state: PasskeyRegistration = serde_json::from_str(&state_record.state_json)
        .map_err(|e| anyhow!("Failed to deserialize registration state: {e}"))?;
    let reg_credential: RegisterPublicKeyCredential = serde_json::from_str(credential_json)
        .map_err(|e| anyhow!("Failed to parse credential: {e}"))?;

    let passkey = webauthn
        .finish_passkey_registration(&reg_credential, &reg_state)
        .map_err(|e| anyhow!("Passkey registration failed: {e}"))?;

    // Re-check the cap to guard against a race with a second concurrent
    // registration from the same user.
    let count = app.db().count_webauthn_credentials_by_user(user_id).await?;
    if count >= MAX_PASSKEYS_PER_USER {
        let _ = app.db().delete_webauthn_state(challenge_id).await;
        return Err(anyhow!(
            "Maximum of {MAX_PASSKEYS_PER_USER} passkeys allowed"
        ));
    }

    let cred_id = URL_SAFE_NO_PAD.encode(passkey.cred_id().as_slice());
    let passkey_json =
        serde_json::to_string(&passkey).map_err(|e| anyhow!("Failed to serialize passkey: {e}"))?;

    let cred = app
        .db()
        .create_webauthn_credential(&cred_id, user_id, name, &passkey_json)
        .await?;

    let _ = app.db().delete_webauthn_state(challenge_id).await;

    info!(
        "Passkey registered for user_id={} cred_id={}",
        user_id, cred_id
    );

    Ok(cred)
}

/// Start signing in with a passkey, without saying who. **Takes no caller**,
/// being for someone with no credential.
pub async fn begin_login(app: &(impl HasDb + Sync), webauthn: &Webauthn) -> Result<Challenge> {
    let (rcr, auth_state) = webauthn
        .start_discoverable_authentication()
        .map_err(|e| anyhow!("Failed to start passkey login: {e}"))?;

    let options_json = serde_json::to_string(&rcr.public_key)
        .map_err(|e| anyhow!("Failed to serialize login options: {e}"))?;
    let state_json = serde_json::to_string(&auth_state)
        .map_err(|e| anyhow!("Failed to serialize auth state: {e}"))?;

    let challenge_id = nanoid::nanoid!(32);
    let expires_at = crate::expire::ExpirePolicy::WebauthnChallenge.from_now();

    app.db()
        .put_webauthn_state(&challenge_id, "auth", None, &state_json, expires_at)
        .await?;

    Ok(Challenge {
        id: challenge_id,
        options_json,
    })
}

/// Finish signing in: check the browser's answer and return a new `mtu_`
/// session token. **Takes no caller.** `None` is a refusal, logged with its
/// reason: a challenge that is unknown, used or expired, a credential this
/// server doesn't know, an answer that is malformed or doesn't verify, or a
/// disabled user. An error is a fault of ours, such as a failed database read,
/// and says nothing about the passkey.
///
/// The challenge is used up whatever the outcome.
pub async fn finish_login(
    app: &(impl App + HasDb + Sync),
    webauthn: &Webauthn,
    challenge_id: &str,
    credential_json: &str,
) -> Result<Option<String>> {
    let Some(state_record) = app.db().get_webauthn_state(challenge_id).await? else {
        info!("passkey login: refused, challenge not found");
        return Ok(None);
    };
    if state_record.kind != "auth" {
        info!("passkey login: refused, not a login challenge");
        return Ok(None);
    }
    let _ = app.db().delete_webauthn_state(challenge_id).await;
    if crate::clock::now_sec() >= state_record.expires_at {
        info!("passkey login: refused, challenge expired");
        return Ok(None);
    }

    let auth_state: DiscoverableAuthentication = serde_json::from_str(&state_record.state_json)
        .map_err(|e| anyhow!("Failed to deserialize auth state: {e}"))?;
    let Ok(auth_credential) = serde_json::from_str::<PublicKeyCredential>(credential_json) else {
        info!("passkey login: refused, malformed credential");
        return Ok(None);
    };

    let cred_id_bytes = match webauthn.identify_discoverable_authentication(&auth_credential) {
        Ok((_user_handle, cred_id_bytes)) => cred_id_bytes,
        Err(e) => {
            info!("passkey login: refused, can't identify the credential: {e}");
            return Ok(None);
        }
    };
    let cred_id_str = URL_SAFE_NO_PAD.encode(cred_id_bytes);
    let Some(stored) = app.db().get_webauthn_credential(&cred_id_str).await? else {
        info!("passkey login: refused, unknown credential {cred_id_str}");
        return Ok(None);
    };

    let mut passkey: Passkey = serde_json::from_str(&stored.passkey_json)
        .map_err(|e| anyhow!("Failed to deserialize stored passkey: {e}"))?;

    let auth_result = match webauthn.finish_discoverable_authentication_v2(
        &auth_credential,
        auth_state,
        &passkey,
    ) {
        Ok(result) => result,
        Err(e) => {
            info!("passkey login: refused, credential {cred_id_str} doesn't verify: {e}");
            return Ok(None);
        }
    };

    // Always record last_used_at on a successful login. The counter bump is
    // conditional (needs_update() only fires when the signature counter
    // advanced), but most platform/synced passkeys keep the counter at 0 and
    // never report needs_update(), so gating the whole write on it would
    // leave last_used_at perpetually unset for the common case.
    if auth_result.needs_update() {
        passkey.update_credential(&auth_result);
    }
    let updated_json = serde_json::to_string(&passkey)
        .map_err(|e| anyhow!("Failed to serialize updated passkey: {e}"))?;
    let _ = app
        .db()
        .update_webauthn_credential(
            &cred_id_str,
            db::WebauthnCredentialUpdate::TouchLastUsed {
                passkey_json: updated_json,
            },
        )
        .await;

    match one(app.db().get_users(&[&stored.user_id]).await?) {
        Some(user) if user.enabled => {}
        _ => {
            info!(
                "passkey login: refused, user disabled or missing id={}",
                stored.user_id
            );
            return Ok(None);
        }
    }

    let token = auth::issue_user_token(app, &stored.user_id).await?;
    info!(
        "Passkey login for user_id={} cred_id={}",
        stored.user_id, cred_id_str
    );
    Ok(Some(token))
}

/// A user's passkeys, for that user only. `FORBIDDEN` for anyone else, a
/// superuser included, rather than an empty list, which would look like an
/// answer.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    user_id: &str,
) -> Result<Vec<db::WebauthnCredential>> {
    let user = signed_in(who)?;
    if user.id != user_id {
        return Err(ApiError::forbidden("Cannot view another user's passkeys").into());
    }
    Ok(app.db().list_webauthn_credentials_by_user(user_id).await?)
}

/// Rename one of the caller's own passkeys.
pub async fn rename(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    name: &str,
) -> Result<db::WebauthnCredential> {
    let cred = own_passkey(app, *who, id).await?;

    let trimmed = name.trim().to_string();
    if trimmed.is_empty() {
        return Err(anyhow!("Name cannot be empty"));
    }

    app.db()
        .update_webauthn_credential(id, db::WebauthnCredentialUpdate::Rename(trimmed.clone()))
        .await?;

    Ok(db::WebauthnCredential {
        name: trimmed,
        ..cred
    })
}

/// Delete one of the caller's own passkeys.
pub async fn delete(app: &(impl HasDb + Sync), who: Writer<'_>, id: &str) -> Result<()> {
    own_passkey(app, *who, id).await?;
    app.db().delete_webauthn_credential(id).await?;
    Ok(())
}

/// One of the caller's passkeys. Someone else's reports the same "not found"
/// as a nonexistent one, so this can't be used to probe who owns a guessed
/// credential id.
async fn own_passkey(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::WebauthnCredential> {
    let user_id = signed_in(who)?.id;

    let cred = app
        .db()
        .get_webauthn_credential(id)
        .await?
        .ok_or_else(|| anyhow!("Passkey not found"))?;
    if cred.user_id != user_id {
        return Err(anyhow!("Passkey not found"));
    }
    Ok(cred)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sanitized fixture, hand-constructed (not captured from a real device) to
    /// match `webauthn-rs` 0.5.5's `Passkey` serde shape exactly — every field
    /// name and enum variant string below was read straight out of that crate's
    /// source (`interface.rs`, `webauthn-rs-proto`), not guessed. Key bytes are
    /// zeroed. This test exists to catch a `webauthn-rs` serde format change
    /// during a future library upgrade — if deserialization breaks here, stored
    /// passkeys in DynamoDB are at risk of the same break.
    const PASSKEY_JSON_V0_5: &str = r#"{"cred":{"cred_id":"AAAAAAAAAAAAAAAAAAAAAAAAAAAA","cred":{"type_":"ES256","key":{"EC_EC2":{"curve":"SECP256R1","x":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","y":"BAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}}},"counter":0,"transports":null,"user_verified":true,"backup_eligible":true,"backup_state":true,"registration_policy":"preferred","extensions":{"cred_protect":"NotRequested","hmac_create_secret":"NotRequested","appid":"NotRequested","cred_props":"Ignored"},"attestation":{"data":"None","metadata":"None"},"attestation_format":"none"}}"#;

    #[test]
    fn passkey_json_round_trips() {
        let passkey: Passkey = serde_json::from_str(PASSKEY_JSON_V0_5).expect(
            "stored passkey JSON must deserialize — format changed after a webauthn-rs upgrade?",
        );
        let reserialized =
            serde_json::to_string(&passkey).expect("passkey must reserialize to JSON");
        let reparsed: Passkey =
            serde_json::from_str(&reserialized).expect("reserialized passkey must round-trip");
        let rereserialized =
            serde_json::to_string(&reparsed).expect("reparsed passkey must reserialize");
        assert_eq!(
            reserialized, rereserialized,
            "passkey JSON must be stable across serde round trips"
        );
    }
}
