//! `MutationRoot`. Finance, support and most household mutations only convert
//! their input and call their product's `service`. Household receipts,
//! provisional transactions and investments call their own module here, and
//! signing in, passkeys, users, instances, members and OAuth are implemented
//! in this one. The sign-in and passkey blocks were ported from seslogin's
//! `graphql/mutations.rs`, trimmed to Toolbox's principals — no kiosk
//! sessions.

use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use async_graphql::{Context, ID, Object, SimpleObject};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tracing::{info, warn};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::auth::{
    self, AuthInfo, LOGIN_CODE_DIGITS, LOGIN_CODE_MAX_ATTEMPTS, LOGIN_CODE_RATE_LIMIT_S,
};
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance::service::{
    clients, credit_notes, documents, expenses, invoices, items, payments, projects, reports,
    settings,
};
use crate::household::service as household;
use crate::mail::Handler as _;
use crate::support::service::{broadcasts, settings as support_settings, submit, tickets};

use super::auth::{AuthGuard, AuthRequirement, actor};
use super::finance::{
    CreditNote, CreditNoteInput, RecordPaymentInput, ReportBasisType, SendDocumentInput,
};
use super::household::{
    FxImportResult, HouseholdAccount, HouseholdAccountInput, HouseholdBalanceCheck,
    HouseholdConflict, HouseholdConflictResolution, HouseholdEnrichmentConfirmation,
    HouseholdEnrichmentProposal, HouseholdEnrichmentResult, HouseholdEvent,
    HouseholdFinanceLinkKind, HouseholdImportResult, HouseholdLinkKind, HouseholdLinkResult,
    HouseholdMerchant, HouseholdPerson, HouseholdPersonInput, HouseholdRule, HouseholdRuleInput,
    HouseholdRulesApplied, HouseholdSplitInput, HouseholdTransaction, id_strings, into_all,
};
use super::household_portfolio::{
    HouseholdHoldingEventInput, HouseholdHoldingInfo, HouseholdHoldingInput,
    HouseholdNewHoldingEventInput, HouseholdPriceInput,
};
use super::household_provisional as hp;
use super::household_receipts::{
    HouseholdItemGroupInput, HouseholdItemSplitResult, HouseholdReceipt,
    HouseholdReceiptDetailsInput, HouseholdReceiptItemInput, HouseholdReceiptUpload,
};
use super::query::{
    ApiTokenInfo, BillableItem, BillableItemInput, BrandInput, Broadcast, Client, ClientInput,
    CreateProjectInput, CreatedApiToken, Expense, ExpenseInput, FinanceSettingsInput,
    InboundAddressInfo, Instance, InstanceKindType, Invoice, MembershipInfo, MembershipRoleType,
    NotificationSettingsInput, PasskeyInfo, Project, SaveBroadcastDraftInput, SendBroadcastInput,
    Ticket, TicketMessage, TicketStatusType, UpdateProjectInput, User,
};

/// Passkeys a single user may register. Matches seslogin's cap; re-checked after
/// the WebAuthn ceremony completes (see `finish_passkey_registration`) to close
/// the race between the pre-check and the write.
const MAX_PASSKEYS_PER_USER: usize = 10;
fn sha256_hex(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// The calling `AuthInfo::User`'s id, or a `Forbidden` error for anything else
/// (no credentials, or a `Requester` capability token — passkeys belong to
/// users, not to the public submit flow).
fn require_user_id(ctx: &Context<'_>) -> Result<String> {
    Ok(actor(ctx).require_user()?.id.to_string())
}

pub struct MutationRoot<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync> {
    pub(super) app: Arc<A>,
}

#[derive(SimpleObject)]
struct PasskeyChallenge {
    challenge_id: String,
    options_json: String,
}

/// A presigned upload slot for `createAttachmentUpload`: `key` is what the
/// client later passes back in `replyToTicket(attachmentKeys:)`;
/// `uploadUrl` is a short-lived presigned PUT the client uploads the file's
/// bytes to directly (never through this API).
#[derive(SimpleObject)]
struct AttachmentUpload {
    key: String,
    upload_url: String,
}

/// `submitVerifiedTicket`'s result — deliberately narrow, not `Ticket<A>`:
/// an integration token has no business reading back ticket internals
/// (assignee, messages, internal notes) through nested fields just because
/// it opened the ticket. `subject_tag` is the `[#{slug}-{number}]` tag
/// `outbound::tag_subject` stamps on every outbound message for this
/// ticket, handed back so the caller can recognize its own ticket in a
/// downstream inbox without a second query.
#[derive(SimpleObject)]
struct SubmittedTicket {
    id: ID,
    number: i64,
    subject_tag: String,
}

/// `createBroadcastAssetUpload`'s result: PUT the file's bytes to
/// `uploadUrl` (with the same `Content-Type`, and exactly the declared
/// size), then reference it as `url` — its permanent public address.
#[derive(SimpleObject)]
struct BroadcastAssetUpload {
    upload_url: String,
    url: String,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> MutationRoot<A> {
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
        let user_id = require_user_id(ctx)?;
        let instance_ids = match instance_ids {
            None => None,
            Some(ids) => {
                let user = actor(ctx).require_user()?;
                let chosen: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
                Some(
                    crate::oauth::validate_grant_instances(&chosen, user.memberships)
                        .map_err(|e| anyhow!(e))?,
                )
            }
        };

        let registration = crate::oauth::client_id_key_from_env()
            .and_then(|key| crate::oauth::decode_client_id(&key, &client_id))
            .ok_or_else(|| anyhow!("Unknown or invalid client"))?;
        if !registration
            .redirect_uris
            .iter()
            .any(|u| u == &redirect_uri)
        {
            return Err(anyhow!("redirect_uri is not registered for this client"));
        }
        if code_challenge_method != "S256" {
            return Err(anyhow!("code_challenge_method must be S256"));
        }
        // RFC 7636 S256 challenges are exactly the base64url (no padding)
        // encoding of a 32-byte SHA-256 digest: always 43 characters.
        if code_challenge.len() != 43
            || !code_challenge
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(anyhow!(
                "code_challenge does not look like a valid S256 challenge"
            ));
        }
        if let Some(scope) = &scope
            && scope != crate::oauth::DEFAULT_SCOPE
        {
            return Err(anyhow!("Unsupported scope: {scope:?}"));
        }

        let now = crate::clock::now_sec();
        let code = crate::nonce::generate_nonce(32);
        let payload = crate::oauth_http::AuthCodePayload {
            user_id,
            client_id: client_id.clone(),
            client_name: registration.client_name,
            redirect_uri: redirect_uri.clone(),
            code_challenge,
            scope,
            resource,
            instance_ids,
            read_only: read_only.unwrap_or(false),
        };
        let payload_json =
            serde_json::to_string(&payload).context("serializing authorization code payload")?;
        self.app
            .db()
            .put_ephemeral_state(
                &crate::oauth_http::oauth_code_state_id(&auth::hash_token(&code)),
                crate::oauth_http::OAUTH_CODE_STATE_KIND,
                &payload_json,
                now + crate::oauth_http::OAUTH_CODE_TTL_S,
            )
            .await?;

        let mut url = url::Url::parse(&redirect_uri)
            .map_err(|_| anyhow!("redirect_uri is not a valid URL"))?;
        url.query_pairs_mut().append_pair("code", &code);
        if let Some(state) = &state {
            url.query_pairs_mut().append_pair("state", state);
        }
        Ok(url.to_string())
    }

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
        let email = match db::normalize_user_email(&email) {
            Ok(e) => e,
            Err(e) => {
                info!("request_auth_code: malformed email: {e}");
                return true;
            }
        };

        let remote_ip = ctx
            .data_opt::<super::ClientIp>()
            .and_then(|ip| ip.0.as_deref());
        match crate::turnstile::verify(turnstile_token.as_deref(), remote_ip).await {
            Ok(true) => {}
            Ok(false) => {
                info!("Turnstile challenge failed for request_auth_code");
                return true;
            }
            Err(e) => {
                warn!("Turnstile error in request_auth_code: {:#}", e);
                return true;
            }
        }

        let user_id = match self.app.db().get_user_id_by_email(&email).await {
            Ok(Some(id)) => id,
            Ok(None) => return true,
            Err(e) => {
                warn!("DB error looking up user in request_auth_code: {:#}", e);
                return true;
            }
        };

        match self.app.db().get_users(&[&user_id]).await {
            Ok(users) => match users.into_iter().next().flatten() {
                Some(user) if user.enabled => {}
                _ => {
                    info!("request_auth_code: user disabled or missing id={}", user_id);
                    return true;
                }
            },
            Err(e) => {
                warn!(
                    "DB error checking user enabled in request_auth_code: {:#}",
                    e
                );
                return true;
            }
        }

        let now = crate::clock::now_sec();

        // Rate limit: at most one code per LOGIN_CODE_RATE_LIMIT_S per email.
        if let Ok(Some(existing)) = self.app.db().get_login_code(&email).await
            && now < existing.last_sent_at + LOGIN_CODE_RATE_LIMIT_S
        {
            info!("Rate limit hit for request_auth_code email={}", email);
            return true;
        }

        let code = crate::nonce::generate_code(LOGIN_CODE_DIGITS);

        // Log only in debug builds, so a code never reaches a production log.
        #[cfg(debug_assertions)]
        info!("Email login code for email={}: {}", email, code);

        let code_hash = sha256_hex(&code);
        let expires_at = crate::expire::ExpirePolicy::LoginCode.expires_at(now);

        if let Err(e) = self
            .app
            .db()
            .put_login_code(&email, &code_hash, expires_at, now)
            .await
        {
            warn!("Failed to store login code: {:#}", e);
            return true;
        }

        let subject = "Your Toolbox login code";
        let body = format!(
            "Your login code is: {code}\n\n\
             This code expires in 10 minutes. Do not share it.\n\n\
             If you did not request this code, you can ignore this email."
        );

        info!(user_id = %user_id, "Sending login code to {}", email);
        if let Err(e) = self
            .app
            .mail()
            .send_plain_text(&email, subject, &body)
            .await
        {
            warn!("Failed to send login code email to {}: {:#}", email, e);
        }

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
        let email = match db::normalize_user_email(&email) {
            Ok(e) => e,
            Err(e) => {
                info!("verify_auth_code: malformed email: {e}");
                return None;
            }
        };
        let now = crate::clock::now_sec();

        let record = match self.app.db().get_login_code(&email).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                info!("verify_auth_code: no code for email={}", email);
                return None;
            }
            Err(e) => {
                warn!("DB error in verify_auth_code: {:#}", e);
                return None;
            }
        };

        if now >= record.expires_at {
            let _ = self.app.db().delete_login_code(&email).await;
            info!("verify_auth_code: expired code for email={}", email);
            return None;
        }

        if record.attempts >= LOGIN_CODE_MAX_ATTEMPTS {
            let _ = self.app.db().delete_login_code(&email).await;
            info!("verify_auth_code: too many attempts for email={}", email);
            return None;
        }

        // Count this attempt *before* comparing — a burst of guesses still burns
        // down toward LOGIN_CODE_MAX_ATTEMPTS even if every one of them errors out
        // some other way before reaching the comparison below.
        let _ = self.app.db().increment_login_code_attempts(&email).await;

        let expected_hash = sha256_hex(&code);
        if record.code_hash != expected_hash {
            info!("verify_auth_code: wrong code for email={}", email);
            return None;
        }

        let _ = self.app.db().delete_login_code(&email).await;

        let user_id = match self.app.db().get_user_id_by_email(&email).await {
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

        match self.app.db().get_users(&[&user_id]).await {
            Ok(users) => match users.into_iter().next().flatten() {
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

        match auth::issue_user_token(&*self.app, &user_id).await {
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

    /// Request a public-submit-form email verification code for `(slug,
    /// email)`. **Always returns `true`**, same anti-enumeration rationale as
    /// [`Self::request_auth_code`] — a bad Turnstile token, an unresolvable
    /// slug, and an instance with public submission disabled are all
    /// indistinguishable from the outside. The code itself is stored in
    /// `ephemeral_state` under `kind: "submit_code"` — never in `login_code`;
    /// see `auth::SUBMIT_CODE_STATE_KIND`'s doc comment for why that
    /// separation is load-bearing, not incidental.
    async fn request_submit_code(
        &self,
        ctx: &Context<'_>,
        slug: String,
        email: String,
        turnstile_token: Option<String>,
    ) -> bool {
        let remote_ip = ctx
            .data_opt::<super::ClientIp>()
            .and_then(|ip| ip.0.as_deref());
        submit::request_code(
            &*self.app,
            &slug,
            &email,
            turnstile_token.as_deref(),
            remote_ip,
        )
        .await;
        true
    }

    /// Verify a public-submit-form code and return a short-lived (15 minute)
    /// capability token scoped to exactly `(email, instance_id)` on success —
    /// authorised for `submitTicket` alone, never anything a real user
    /// session can do. **Returns `null` on every failure path**, mirroring
    /// [`Self::verify_auth_code`]. Reads and writes `ephemeral_state` under
    /// `kind: "submit_code"` exclusively — never `login_code` — which is what
    /// makes it structurally impossible for a code minted by
    /// [`Self::request_auth_code`] to be accepted here, or vice versa; see
    /// `tests/submit_code_dynamodb_local.rs` for the regression tests.
    async fn verify_submit_code(
        &self,
        slug: String,
        email: String,
        code: String,
    ) -> Option<String> {
        submit::verify_code(&*self.app, &slug, &email, &code).await
    }

    /// Send a broadcast email from a support instance: one copy per
    /// recipient, each addressed to that recipient alone, from an address on
    /// one of the instance's own domains. **Sends customer email that cannot
    /// be unsent.** See CLAUDE.md's "Broadcasts" entry and `crate::broadcast`
    /// for the rules, chiefly: a reply opens a *new* ticket for its sender —
    /// one per reply, never a shared one — because a broadcast carries no
    /// reply tag, no stored Message-ID and no `[#slug-n]` subject.
    ///
    /// **Owner-only — not superuser.** Mass mail from an instance's domain is
    /// both a reputation risk (owner, like `addInboundAddress`) and customer
    /// communication whose replies become tickets (the ticket side of the
    /// superuser boundary). A finance, deleted or missing instance is
    /// `NOT_FOUND`, per the kind-isolation rule.
    ///
    /// **Queues, doesn't send.** Everything is validated (and one copy
    /// test-built) here; suppressed addresses (`crate::suppression`) are recorded
    /// `SUPPRESSED`; the row is written with every other recipient `PENDING`
    /// and the first batch is queued for the worker, which sends
    /// `broadcast::BATCH_SIZE` recipients every `broadcast::BATCH_INTERVAL_SECS`
    /// (`crate::broadcast_send`). The result comes back `inProgress`. If the
    /// batch can't be queued, the pending recipients are recorded `FAILED`
    /// and the mutation fails — nothing has been sent.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn send_broadcast(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: SendBroadcastInput,
    ) -> Result<Broadcast<A>> {
        let row = broadcasts::send(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Broadcast::new(row))
    }

    /// Save a broadcast draft — create one (`input.id` absent) or replace
    /// one's content. **Sends nothing.** A draft is how an HTML broadcast is
    /// built up: paste or upload the HTML, upload each image it reports
    /// missing (`createBroadcastAssetUpload`, then save again with
    /// `assetUrls`), send yourself a test (`sendBroadcastTest`), and only
    /// then send it (`sendBroadcastDraft`). See CLAUDE.md's "Broadcasts".
    ///
    /// Validated like `sendBroadcast` (`broadcast::validate` with
    /// `Purpose::Draft`), except the recipient list may be empty and images
    /// may be missing — `Broadcast.missingAssets` lists them. Saving clears
    /// `lastTestSentAt`: that test no longer shows what would go out. Same
    /// owner-only guard and `NOT_FOUND` posture as `sendBroadcast`; a draft
    /// sent in the meantime is `CONFLICT`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn save_broadcast_draft(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: SaveBroadcastDraftInput,
    ) -> Result<Broadcast<A>> {
        let row = broadcasts::save_draft(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Broadcast::new(row))
    }

    /// Send a test copy of a saved draft to `to` (at most 5 addresses, the
    /// owner's own, typically) — built exactly as the real copies will be,
    /// subject prefixed `[TEST]`. **Sends email**, but only to `to`: never
    /// to the draft's recipients, never recorded as one of them, and not
    /// tagged for delivery tracking. A draft with missing images is refused,
    /// and so is a suppressed test address (`CONFLICT`, naming it — pick
    /// another). Sending is this mutation's whole effect, so a send failure
    /// fails it. Records `lastTestSentAt`. Same guard and posture as
    /// `saveBroadcastDraft`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn send_broadcast_test(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        broadcast_id: ID,
        to: Vec<String>,
    ) -> Result<Broadcast<A>> {
        let row = broadcasts::send_test(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            broadcast_id.as_str(),
            &to,
        )
        .await?;
        Ok(Broadcast::new(row))
    }

    /// Send a saved draft for real: the same as `sendBroadcast` from here
    /// on (one copy per recipient, queued and sent in paced batches, a
    /// reply opens a new ticket). **Sends customer email that cannot be
    /// unsent.** Re-validated in full first (`Purpose::Send`: at least one
    /// recipient, no missing image). The draft turns into the sent
    /// broadcast in one conditional write, so a second call — a double
    /// click — is `CONFLICT`, never a second send. Same guard and posture as
    /// `saveBroadcastDraft`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn send_broadcast_draft(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        broadcast_id: ID,
    ) -> Result<Broadcast<A>> {
        let row = broadcasts::send_draft(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            broadcast_id.as_str(),
        )
        .await?;
        Ok(Broadcast::new(row))
    }

    /// Delete a draft broadcast. A sent broadcast is a record and can't be
    /// deleted (`CONFLICT`). Same guard and posture as `saveBroadcastDraft`.
    /// Its uploaded images stay where they are — they're write-once.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn delete_broadcast_draft(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        broadcast_id: ID,
    ) -> Result<ID> {
        let id = broadcasts::delete_draft(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            broadcast_id.as_str(),
        )
        .await?;
        Ok(ID(id))
    }

    /// Presign an upload of one image an HTML broadcast shows. The file goes
    /// to the **public** email-assets bucket under
    /// `email-assets/{instance_id}/{random}/{filename}` and is served from the
    /// web app's own origin at `url` — permanently: assets are write-once and
    /// never deleted, so mail already sent keeps rendering. PNG, JPEG, GIF or
    /// WebP, at most 5 MB (`size` is signed into the upload, which must match
    /// it). Same owner-only guard and `NOT_FOUND` posture as `sendBroadcast`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn create_broadcast_asset_upload(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        filename: String,
        content_type: String,
        size: i64,
    ) -> Result<BroadcastAssetUpload> {
        let upload = broadcasts::create_asset_upload(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &filename,
            &content_type,
            size,
        )
        .await?;
        Ok(BroadcastAssetUpload {
            upload_url: upload.upload_url,
            url: upload.url,
        })
    }

    /// Save a From name + address to pick from when drafting a broadcast
    /// (`Instance.broadcastSenders`), e.g. `SES Activity Updates
    /// <updates@seslogin.com>`. Sends nothing. The address must pass the
    /// same check `sendBroadcast` applies to a From address
    /// (`broadcast::validate_sender`); `sendBroadcast` still re-checks it at
    /// send time, so a sender whose domain is later removed is refused then
    /// rather than trusted. Returns the instance, so a client's cached
    /// `broadcastSenders` updates in place.
    ///
    /// Owner-only — not superuser — like `sendBroadcast`, the only thing a
    /// sender is for. A finance, deleted or missing instance is
    /// `NOT_FOUND`; a concurrent change to the list is `CONFLICT`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn add_broadcast_sender(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        name: String,
        address: String,
    ) -> Result<Instance<A>> {
        let row = broadcasts::add_sender(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &name,
            &address,
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Remove a saved broadcast sender. Same guard and `NOT_FOUND`/`CONFLICT`
    /// posture as `addBroadcastSender`; an unknown `senderId` is `NOT_FOUND`.
    /// Past broadcasts are unaffected — each one stores the From it was
    /// actually sent with.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn delete_broadcast_sender(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        sender_id: ID,
    ) -> Result<Instance<A>> {
        let row = broadcasts::delete_sender(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            sender_id.as_str(),
        )
        .await?;
        Ok(Instance::new(row))
    }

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
        let row = support_settings::add_inbound_address(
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
        support_settings::remove_inbound_address(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &address,
        )
        .await?;
        Ok(true)
    }

    // ── Admin (superuser-only) mutations ─────────────────────────────────────
    //
    // Every mutation below is guarded on `AuthRequirement::Superuser` and
    // sends no mail — internal bookkeeping, per CLAUDE.md's "Outbound mail"
    // entry, same as `assignTicket`/the requester/CC edits. None of them
    // grant any ticket access: the superuser boundary (CLAUDE.md) is admin +
    // instance settings only. Granting superuser itself has no mutation at
    // all — see `db::User::superuser`'s doc comment: `bin/cli.rs`'s `user
    // set-superuser` is the only way.

    /// Create a new instance. Superuser-only — instance creation is now also
    /// a web action, not only `bin/cli.rs`'s `instance create`, but stays
    /// gated the same way: an operator-driven, low-frequency action, not a
    /// self-serve one. Slug format (`db::validate_slug`) and the taken-slug
    /// pre-check (`get_instance_id_by_slug`) mirror the CLI's `instance
    /// create` exactly, so the two entry points can never disagree about
    /// what counts as a valid or available slug — see `SCHEMA.md`'s
    /// slug-uniqueness race entry for the pre-check-then-write window this
    /// still leaves open, unchanged by this mutation existing. `fromName`
    /// defaults to `name`, matching the CLI.
    #[allow(clippy::too_many_arguments)]
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn create_instance(
        &self,
        name: String,
        slug: String,
        from_name: Option<String>,
        signature: Option<String>,
        public_submission_enabled: bool,
        #[graphql(default_with = "InstanceKindType::Support")] kind: InstanceKindType,
    ) -> Result<Instance<A>> {
        let name = name.trim();
        if name.is_empty() {
            return Err(anyhow!("name cannot be empty"));
        }
        let slug = slug.trim().to_string();
        db::validate_slug(&slug).map_err(ApiError::forbidden)?;
        if self
            .app
            .db()
            .get_instance_id_by_slug(&slug)
            .await?
            .is_some()
        {
            return Err(ApiError::conflict(format!("slug {slug:?} is already taken")).into());
        }
        let from_name = from_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(name);
        let signature = signature.unwrap_or_default();
        let kind: db::InstanceKind = kind.into();
        if public_submission_enabled && kind != db::InstanceKind::Support {
            return Err(anyhow!(
                "publicSubmissionEnabled only applies to a support instance"
            ));
        }
        let created = self
            .app
            .db()
            .create_instance(
                name,
                &slug,
                from_name,
                &signature,
                public_submission_enabled,
                kind,
            )
            .await?;
        Ok(Instance::new(created))
    }

    /// Update an instance's name/from-name/signature/public-submission
    /// setting (`InstanceUpdateShape::Fields`). Superuser-only. There is no
    /// `slug` argument — slugs are immutable once created (a rename would
    /// break `[#{slug}-{number}]` subject tags already stamped on past
    /// tickets and emailed to requesters). Deleting/restoring is a separate
    /// mutation, [`Self::set_instance_deleted`] — matching
    /// `InstanceUpdateShape` itself treating `deleted` as its own variant.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn update_instance(
        &self,
        id: ID,
        name: String,
        from_name: String,
        signature: String,
        public_submission_enabled: bool,
    ) -> Result<Instance<A>> {
        let name = name.trim();
        if name.is_empty() {
            return Err(anyhow!("name cannot be empty"));
        }
        let current = self
            .app
            .db()
            .get_instances(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", id.as_str()))?;
        if public_submission_enabled && current.kind != db::InstanceKind::Support {
            return Err(anyhow!(
                "publicSubmissionEnabled only applies to a support instance"
            ));
        }
        self.app
            .db()
            .update_instance(
                id.as_str(),
                db::InstanceUpdateShape::Fields {
                    name,
                    from_name: &from_name,
                    signature: &signature,
                    public_submission_enabled,
                },
            )
            .await?;
        Ok(Instance::new(db::Instance {
            name: name.to_string(),
            from_name,
            signature,
            public_submission_enabled,
            ..current
        }))
    }

    /// Soft-delete (`deleted: true`) or restore (`deleted: false`) an
    /// instance — `db::InstanceUpdateShape::SetDeleted`. Superuser-only.
    /// See `SCHEMA.md`'s instance soft-delete section for what `deleted`
    /// now actually hides: the instance drops out of every member's
    /// `memberships` list, `instance(slug)` resolves to `null` for it (both
    /// identically to "not a member"/"no such slug", not an error — no
    /// probing), and inbound mail addressed to it is dropped the same way
    /// mail to no known instance is (logged, no ticket, no mail sent) rather
    /// than continuing to open tickets nobody will ever see. A no-op
    /// transition (already at the requested state) still succeeds, mirroring
    /// `setTicketStatus`'s idempotency.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn set_instance_deleted(&self, id: ID, deleted: bool) -> Result<Instance<A>> {
        let current = self
            .app
            .db()
            .get_instances(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", id.as_str()))?;
        if current.deleted != deleted {
            self.app
                .db()
                .update_instance(id.as_str(), db::InstanceUpdateShape::SetDeleted(deleted))
                .await?;
        }
        Ok(Instance::new(db::Instance { deleted, ..current }))
    }

    /// Create a new user. Does not grant any membership — pair with
    /// [`Self::add_member`], mirroring `bin/cli.rs`'s `user create` +
    /// `member add`. Superuser-only. Rejects an email already in use, the
    /// same pre-check the CLI does. `email` is normalized
    /// ([`db::normalize_user_email`] — trimmed and lowercased) before the
    /// taken-email check and the write, the same normalizer every other
    /// entry point that writes or looks up a user email uses
    /// (`bin/cli.rs`'s `user create`, `request_auth_code`,
    /// `verify_auth_code`), so this can never disagree with any of them
    /// about what "the same address" means. This is what makes an
    /// admin-created account's email case-insensitive for login too.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn create_user(&self, email: String, name: String) -> Result<User<A>> {
        let name = name.trim();
        if name.is_empty() {
            return Err(anyhow!("name cannot be empty"));
        }
        let email = db::normalize_user_email(&email).map_err(|e| anyhow!(e))?;
        let email = email.as_str();
        if self.app.db().get_user_id_by_email(email).await?.is_some() {
            return Err(
                ApiError::conflict(format!("a user with email {email} already exists")).into(),
            );
        }
        let created = self.app.db().create_user(email, name).await?;
        Ok(User::new(created))
    }

    /// Update a user's name, email, and enabled state
    /// (`UserUpdateShape::Fields` plus, when the email changed,
    /// `UserUpdateShape::SetEmail`). Superuser-only. `email` is normalized
    /// ([`db::normalize_user_email`]) before comparison and before the
    /// taken-email pre-check against `get_user_id_by_email`, exactly like
    /// [`Self::create_user`] — since `current.email` is itself always
    /// stored normalized, a request that only changes the case of an
    /// already-lowercase email is a no-op, not a conflict. Rejects
    /// `enabled: false` when `id` names the caller themselves —
    /// self-lockout: `Superuser` authorizes acting on users in general, not
    /// any particular one, so nothing else stops a superuser from disabling
    /// their own account and having no way back in short of another
    /// operator running the CLI.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn update_user(
        &self,
        ctx: &Context<'_>,
        id: ID,
        name: String,
        email: String,
        enabled: bool,
    ) -> Result<User<A>> {
        let caller_id = require_user_id(ctx)?;
        let name = name.trim();
        if name.is_empty() {
            return Err(anyhow!("name cannot be empty"));
        }
        let email = db::normalize_user_email(&email).map_err(|e| anyhow!(e))?;
        let current = self
            .app
            .db()
            .get_users(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("User", id.as_str()))?;
        if !enabled && id.as_str() == caller_id {
            return Err(ApiError::forbidden("Cannot disable your own account").into());
        }
        if email != current.email && self.app.db().get_user_id_by_email(&email).await?.is_some() {
            return Err(
                ApiError::conflict(format!("a user with email {email} already exists")).into(),
            );
        }
        if email != current.email {
            self.app
                .db()
                .update_user(id.as_str(), db::UserUpdateShape::SetEmail { email: &email })
                .await?;
        }
        self.app
            .db()
            .update_user(id.as_str(), db::UserUpdateShape::Fields { name, enabled })
            .await?;
        Ok(User::new(db::User {
            name: name.to_string(),
            email,
            enabled,
            ..current
        }))
    }

    /// **Soft delete.** Disables the user (`enabled = false`, which already
    /// blocks login and every authenticated request — see
    /// `auth::fetch_update_user_auth_info`, which re-checks `enabled` on
    /// every request) and removes every membership they hold. Never a hard
    /// delete: `ticket_message.author_user_id`/`ticket.assignee_user_id`
    /// reference a user by id, so removing the row itself would leave those
    /// references dangling. Superuser-only. Rejects deleting the caller's
    /// own account — same self-lockout reasoning as
    /// [`Self::update_user`]'s doc comment. Written to converge on a retry
    /// after a partial failure: the user is disabled first, then
    /// memberships are deleted one at a time, so a retry that finds the
    /// user already disabled (a prior call's first write succeeded, its
    /// second didn't finish) just re-attempts whatever memberships remain,
    /// rather than failing on an "already disabled" precondition.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn delete_user(&self, ctx: &Context<'_>, id: ID) -> Result<User<A>> {
        let caller_id = require_user_id(ctx)?;
        if id.as_str() == caller_id {
            return Err(ApiError::forbidden("Cannot delete your own account").into());
        }
        let current = self
            .app
            .db()
            .get_users(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("User", id.as_str()))?;
        self.app
            .db()
            .update_user(
                id.as_str(),
                db::UserUpdateShape::Fields {
                    name: &current.name,
                    enabled: false,
                },
            )
            .await?;
        let memberships = self.app.db().list_memberships_by_user(id.as_str()).await?;
        for m in &memberships {
            self.app.db().delete_membership(&m.id).await?;
        }
        Ok(User::new(db::User {
            enabled: false,
            ..current
        }))
    }

    /// Grant `userId` a role in `instanceId`. Superuser-only — the web
    /// counterpart to `bin/cli.rs`'s `member add`. Verifies the instance and
    /// the user both exist, and rejects if a membership already exists
    /// (mirroring the CLI's own pre-check) — use [`Self::set_member_role`]
    /// to change an existing membership's role instead.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn add_member(
        &self,
        instance_id: ID,
        user_id: ID,
        role: MembershipRoleType,
    ) -> Result<Instance<A>> {
        let instance = self
            .app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        let user_exists = self
            .app
            .db()
            .get_users(&[user_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .is_some();
        if !user_exists {
            return Err(ApiError::not_found("User", user_id.as_str()).into());
        }
        let existing = self
            .app
            .db()
            .list_memberships_by_user(user_id.as_str())
            .await?;
        if existing.iter().any(|m| m.instance_id == instance.id) {
            return Err(ApiError::conflict(format!(
                "user {} is already a member of instance {} — use setMemberRole to change the role",
                user_id.as_str(),
                instance_id.as_str()
            ))
            .into());
        }
        self.app
            .db()
            .create_membership(user_id.as_str(), &instance.id, role.into())
            .await?;
        Ok(Instance::new(instance))
    }

    /// Revoke `userId`'s membership in `instanceId`. Superuser-only. A
    /// membership that doesn't exist is reported `NOT_FOUND`, same as a
    /// missing instance — there's no cross-tenant probing concern to hide
    /// behind a uniform "not found" here the way ticket mutations do, since
    /// a superuser can already see every instance/user via `adminInstances`/
    /// `adminUsers`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn remove_member(&self, instance_id: ID, user_id: ID) -> Result<Instance<A>> {
        let instance = self
            .app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        let membership = self
            .app
            .db()
            .list_memberships_by_user(user_id.as_str())
            .await?
            .into_iter()
            .find(|m| m.instance_id == instance.id)
            .ok_or_else(|| {
                ApiError::not_found(
                    "Membership",
                    format!("{}@{}", user_id.as_str(), instance_id.as_str()),
                )
            })?;
        self.app.db().delete_membership(&membership.id).await?;
        Ok(Instance::new(instance))
    }

    /// Change an existing membership's role in place
    /// (`db::Handler::update_membership_role`), rather than a
    /// remove-then-add — see that method's doc comment for why: it keeps
    /// the membership row's own id stable and never leaves a window with no
    /// membership row at all if a second write failed. Superuser-only.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn set_member_role(
        &self,
        instance_id: ID,
        user_id: ID,
        role: MembershipRoleType,
    ) -> Result<Instance<A>> {
        let instance = self
            .app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        let membership = self
            .app
            .db()
            .list_memberships_by_user(user_id.as_str())
            .await?
            .into_iter()
            .find(|m| m.instance_id == instance.id)
            .ok_or_else(|| {
                ApiError::not_found(
                    "Membership",
                    format!("{}@{}", user_id.as_str(), instance_id.as_str()),
                )
            })?;
        self.app
            .db()
            .update_membership_role(&membership.id, role.into())
            .await?;
        Ok(Instance::new(instance))
    }

    // ── API token management ─────────────────────────────────────────────────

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
        let new = support_settings::create_api_token(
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
        let row = support_settings::update_api_token(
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
        support_settings::delete_api_token(&*self.app, actor(ctx).writer()?, id.as_str()).await?;
        Ok(true)
    }

    // ── Ticket mutations ─────────────────────────────────────────────────────

    /// Open a new ticket from the public submit form. **Requester-token
    /// only** — the instance and the requester's email come from the token
    /// (`AuthInfo::Requester`), never from an argument, so this can't be used
    /// to open a ticket in someone else's name or in an instance the token
    /// wasn't scoped to. The requester's own submission becomes the ticket's
    /// first message, stored as `kind: INBOUND` with `fromEmail` set (never
    /// `authorUserId` — no staff member wrote it).
    ///
    /// Sends the requester a brief acknowledgement — with the `Reply-To`
    /// thread already wired up, so the web form's result lands in their
    /// inbox ready to reply to. **Best-effort**: see
    /// `send_system_notification`'s doc comment for why a failure here is
    /// logged, not surfaced — the ticket itself is the primary effect and
    /// already exists by the time this runs; failing the mutation over it
    /// would risk a duplicate submission on retry.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Requester)")]
    async fn submit_ticket(
        &self,
        ctx: &Context<'_>,
        subject: String,
        body: String,
    ) -> Result<Ticket<A>> {
        let row = submit::submit(&*self.app, actor(ctx).writer()?, &subject, &body).await?;
        Ok(Ticket::new(row))
    }

    /// Open a new ticket with a **caller-supplied, trusted** list of
    /// requester (`to`) and CC (`cc`) addresses — the integration-token
    /// counterpart to `submitTicket`. `AuthRequirement::ApiToken` means the
    /// instance comes from the token, never an argument (same reasoning as
    /// `submitTicket`'s `Requester` token), but unlike `submitTicket` the
    /// *addresses* are also taken on the caller's word rather than proven by
    /// an email-verification code — that is the entire point of this
    /// mutation, and why an `mta_` token is instance-owner-or-superuser
    /// minted rather than self-service: whoever holds one can open a ticket
    /// claiming to be any address they name. An external service that has
    /// already verified its own users' addresses (a customer portal behind
    /// its own login, say) is the intended caller.
    ///
    /// `to[0]` is treated as the submitter for the first message's
    /// `fromEmail` — with a caller-supplied list rather than
    /// `submitTicket`'s always-exactly-one-address token, some convention is
    /// needed, and "the primary requester is whichever address the caller
    /// listed first" is the least surprising one available. `to`/`cc` are
    /// normalized ([`normalize_ticket_email`]), deduped, and capped at
    /// [`MAX_VERIFIED_TICKET_RECIPIENTS`] by
    /// [`normalize_verified_recipients`] before anything is written; an
    /// address matching one of this instance's own inbound addresses is
    /// rejected outright (`outbound::is_own_address`) rather than silently
    /// dropped — silently dropping it (the way `build_outbound` treats
    /// `To`/`Cc`) could leave a ticket whose requester is itself, or whose
    /// acknowledgement has nowhere left to go.
    ///
    /// Sends the same best-effort acknowledgement `submitTicket` does (see
    /// `send_system_notification`'s doc comment for the best-effort
    /// reasoning) to every `to`/`cc` address, and the same best-effort
    /// `NewTicket` staff notice, attributed to `to[0]` — there is no user or
    /// requester identity to attribute it to otherwise.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::ApiToken)")]
    async fn submit_verified_ticket(
        &self,
        ctx: &Context<'_>,
        subject: String,
        body: String,
        to: Vec<String>,
        #[graphql(default_with = "Vec::new()")] cc: Vec<String>,
    ) -> Result<SubmittedTicket> {
        let input = submit::VerifiedTicketInput {
            subject,
            body,
            to,
            cc,
        };
        let opened = submit::submit_verified(&*self.app, actor(ctx).writer()?, input).await?;
        Ok(SubmittedTicket {
            id: ID(opened.ticket.id),
            number: opened.ticket.number as i64,
            subject_tag: opened.subject_tag,
        })
    }

    /// Mint a presigned S3 PUT into `pending/{instance_id}/{nanoid}/{filename}`
    /// for an agent to upload an attachment to, ahead of attaching it to a
    /// reply with `replyToTicket(attachmentKeys:)`. Member-only, using the
    /// same per-ticket authorization as every other ticket mutation (the
    /// `ticketId` argument exists only to derive — and check membership of
    /// — the owning instance; the key itself is instance-scoped, not
    /// ticket-scoped, since the upload happens before any message row
    /// exists to scope it to). The upload is not attached to anything until
    /// `replyToTicket` moves it; an upload that's never attached expires out
    /// of `pending/` on its own (see the build plan's `s3_mail.tf` sketch —
    /// a 1-day lifecycle rule on that prefix).
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn create_attachment_upload(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        filename: String,
        content_type: String,
    ) -> Result<AttachmentUpload> {
        let upload = tickets::create_attachment_upload(
            &*self.app,
            actor(ctx).writer()?,
            ticket_id.as_str(),
            &filename,
            &content_type,
        )
        .await?;
        Ok(AttachmentUpload {
            key: upload.key,
            upload_url: upload.upload_url,
        })
    }

    /// Reply to a ticket as a member (agent/owner): persists the reply
    /// (`kind: REPLY`), bumps the ticket's activity, builds the outbound
    /// RFC 5322 message (`crate::outbound`) and sends it via
    /// `crate::mail::Handler::send_raw`, then stamps the returned message id
    /// onto the row so a further reply — from either side — threads
    /// correctly.
    ///
    /// `attachmentKeys`, when given, are `pending/…` keys returned by prior
    /// `createAttachmentUpload` calls. Each is validated with
    /// `inbound::attachments::is_pending_key_for_instance` against *this*
    /// ticket's instance before being moved into place — a caller cannot
    /// attach an arbitrary S3 key, including another instance's pending
    /// upload, this way. Moved (and the message row's `attachments`
    /// stamped) *before* the send is attempted, so a send failure still
    /// leaves a fully-formed, attachment-bearing row behind — consistent
    /// with the "the row survives" reasoning below. **Not embedded in the
    /// outbound MIME message itself** — that would mean fetching every
    /// attachment's bytes back out of storage and re-encoding them into the
    /// raw message on every reply, which is a real feature but a separate
    /// one from wiring up storage/move/record; deferred rather than
    /// half-built here. The stored attachment is still visible (and
    /// downloadable) in the thread view either way.
    ///
    /// **On a send failure, this mutation returns `Err` — but the
    /// `ticket_message` row it already created is *not* rolled back.**
    /// What the agent typed is the durable record of what they tried to
    /// say; a transient SES/network failure shouldn't erase it and force a
    /// retype. But the caller must be told delivery didn't happen — a
    /// silent success here would let an agent believe a customer received a
    /// reply that never left the building — so the failure surfaces as a
    /// mutation error rather than a quietly-`null` `rfcMessageId` on an
    /// otherwise-successful response. The persisted-but-unsent row (no
    /// `rfcMessageId`) doubles as the audit trail an operator needs to spot
    /// and retry a failed send. Contrast `submit_ticket`'s acknowledgement
    /// and `set_ticket_status`'s notice, both best-effort: those mutations'
    /// primary effect already succeeded by the time mail is attempted, so a
    /// failure there is logged, not surfaced.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn reply_to_ticket(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        body: String,
        attachment_keys: Option<Vec<String>>,
    ) -> Result<TicketMessage<A>> {
        let keys = attachment_keys.unwrap_or_default();
        let row = tickets::reply(
            &*self.app,
            actor(ctx).writer()?,
            ticket_id.as_str(),
            &body,
            &keys,
        )
        .await?;
        Ok(TicketMessage::new(row))
    }

    /// Add an internal note to a ticket. Member-only, same per-ticket
    /// authorization as every other ticket mutation. Stored as `kind: NOTE`,
    /// which `Ticket.messages` filters out for anyone but a member of this
    /// ticket's instance — see that field's doc comment. **Never emailed,
    /// now or ever**: this mutation never calls `send_system_notification`
    /// or `mail::Handler::send_raw`, unlike `submit_ticket` (an
    /// acknowledgement), `set_ticket_status` (a close/reopen notice), and
    /// `reply_to_ticket` (the `REPLY` itself) — pinned by
    /// `tests/outbound_mail_dynamodb_local.rs`'s
    /// `internal_note_sends_no_mail`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn add_internal_note(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        body: String,
    ) -> Result<TicketMessage<A>> {
        let row =
            tickets::add_note(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &body).await?;
        Ok(TicketMessage::new(row))
    }

    /// Change a ticket's status — `OPEN`/`CLOSED`/`DELETED`. Deleting and
    /// restoring a ticket are just this mutation with `DELETED`/`OPEN`: see
    /// `db::TicketUpdateShape::SetStatusAndAssignee`'s doc comment for why
    /// that one variant, not a bespoke delete/restore code path, is what
    /// keeps the three composite marker attributes consistent. A no-op
    /// transition (already at the requested status) still succeeds, returning
    /// the ticket unchanged, rather than erroring — idempotent by design
    /// (and, since it returns before reaching the mail step below, sends no
    /// notice either).
    ///
    /// A close or a reopen (including restoring a deleted ticket) mails
    /// requesters/CCs a brief notice — see `outbound::status_notice_body`.
    /// Deleting one does not: see that function's doc comment. The same
    /// "not into `DELETED`" carve-out applies to the best-effort staff
    /// notice below.
    ///
    /// `quiet: true` ("close quietly" in the web app) suppresses that
    /// customer notice — for a ticket the customer doesn't need to hear about
    /// (spam that isn't worth deleting, a thread that already ended with a
    /// "thanks"). It affects customer mail only: the staff notice is sent
    /// exactly as it would be otherwise.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn set_ticket_status(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        status: TicketStatusType,
        #[graphql(default)] quiet: bool,
    ) -> Result<Ticket<A>> {
        let row = tickets::set_status(
            &*self.app,
            actor(ctx).writer()?,
            ticket_id.as_str(),
            status.into(),
            quiet,
        )
        .await?;
        Ok(Ticket::new(row))
    }

    /// Assign (or, with `userId: null`, unassign) a ticket. The target user,
    /// when assigning, must themselves be a member of this ticket's
    /// instance — assigning to an outsider would be silently useless (they
    /// could never see it via the "assigned to me" filter, which is itself
    /// instance-scoped). **Sends no customer mail**: which agent owns a
    /// ticket is internal bookkeeping the requester has no reason to be
    /// notified about — see the "Outbound mail" entry in `CLAUDE.md`. It
    /// *does* send a best-effort staff notice, but only to the new and
    /// previous assignee (never the rest of the team) — see
    /// `staff_notify`'s module doc — and only when the assignee actually
    /// changes (a self-assign, or reassigning to the current assignee,
    /// notifies nobody).
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn assign_ticket(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        user_id: Option<ID>,
    ) -> Result<Ticket<A>> {
        let assignee = user_id.as_ref().map(|id| id.as_str());
        let row = tickets::assign(
            &*self.app,
            actor(ctx).writer()?,
            ticket_id.as_str(),
            assignee,
        )
        .await?;
        Ok(Ticket::new(row))
    }

    /// Add a requester (a "To" recipient) to a ticket. **Sends no mail at
    /// all** — customer or staff — see `CLAUDE.md`'s "Outbound mail" and
    /// "Staff notifications" entries; unlike `assignTicket` (which does send
    /// a staff notice), who's on a ticket's requester/CC list is internal
    /// bookkeeping nobody is notified about.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn add_ticket_requester(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        email: String,
    ) -> Result<Ticket<A>> {
        let row =
            tickets::add_requester(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &email)
                .await?;
        Ok(Ticket::new(row))
    }

    /// Remove a requester from a ticket. Refuses to remove the last one — a
    /// ticket must always have someone to reply to. **Sends no mail at
    /// all** — see [`Self::add_ticket_requester`]'s doc comment.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn remove_ticket_requester(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        email: String,
    ) -> Result<Ticket<A>> {
        let row =
            tickets::remove_requester(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &email)
                .await?;
        Ok(Ticket::new(row))
    }

    /// Add a CC recipient to a ticket. **Sends no mail at all** — see
    /// [`Self::add_ticket_requester`]'s doc comment.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn add_ticket_cc(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        email: String,
    ) -> Result<Ticket<A>> {
        let row =
            tickets::add_cc(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &email).await?;
        Ok(Ticket::new(row))
    }

    /// Remove a CC recipient from a ticket. Unlike requesters, CCs may go to
    /// zero — there is no "must keep at least one" rule for them.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn remove_ticket_cc(
        &self,
        ctx: &Context<'_>,
        ticket_id: ID,
        email: String,
    ) -> Result<Ticket<A>> {
        let row = tickets::remove_cc(&*self.app, actor(ctx).writer()?, ticket_id.as_str(), &email)
            .await?;
        Ok(Ticket::new(row))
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
        let (membership, instance) = support_settings::update_notification_settings(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            settings.into(),
        )
        .await?;
        Ok(MembershipInfo::new(membership, Instance::new(instance)))
    }

    /// Revoke the calling token, if there is one to revoke (a `Requester`
    /// capability token, or an impersonated dev-auth session, has none — this is
    /// still a harmless `true` for either).
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn logout(&self, ctx: &Context<'_>) -> Result<bool> {
        if let Some(AuthInfo::User {
            token_id: Some(token_id),
            ..
        }) = ctx.data_opt::<AuthInfo>()
        {
            self.app.db().delete_user_token(token_id).await?;
        }
        Ok(true)
    }

    // ── Passkey (WebAuthn) mutations ─────────────────────────────────────────

    /// Start passkey registration for the authenticated user. Returns a JSON
    /// challenge to pass to the browser's WebAuthn API.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn begin_passkey_registration(&self, ctx: &Context<'_>) -> Result<PasskeyChallenge> {
        use webauthn_rs::prelude::*;

        let user_id = require_user_id(ctx)?;

        let count = self
            .app
            .db()
            .count_webauthn_credentials_by_user(&user_id)
            .await?;
        if count >= MAX_PASSKEYS_PER_USER {
            return Err(anyhow!(
                "Maximum of {MAX_PASSKEYS_PER_USER} passkeys allowed"
            ));
        }

        let existing = self
            .app
            .db()
            .list_webauthn_credentials_by_user(&user_id)
            .await?;

        let webauthn = ctx.data_unchecked::<Arc<Webauthn>>();

        // The user handle stays tied to the (immutable) user id so a passkey
        // keeps working if the user's email changes. Only the display name —
        // what the OS/password manager shows — uses the email.
        let user_uuid = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, user_id.as_bytes());
        let display_name = self
            .app
            .db()
            .get_users(&[&user_id])
            .await?
            .into_iter()
            .next()
            .flatten()
            .map(|u| u.email)
            .unwrap_or_else(|| user_id.clone());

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

        let (ccr, reg_state) = webauthn.start_passkey_registration(
            user_uuid,
            &display_name,
            &display_name,
            exclude,
        )?;

        // Force the credential to be discoverable (a resident key). webauthn-rs's
        // registration options don't expose a builder knob for the modern
        // `residentKey` field (only the legacy `requireResidentKey` boolean), so
        // inject `residentKey: "required"` into the options JSON before handing
        // it to the browser. A platform authenticator makes a credential
        // discoverable by default, but a security key may not unless asked — and
        // a non-discoverable credential can't be used by `beginPasskeyLogin`'s
        // usernameless flow. `finish_passkey_registration` doesn't validate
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

        self.app
            .db()
            .put_webauthn_state(
                &challenge_id,
                "reg",
                Some(&user_id),
                &state_json,
                expires_at,
            )
            .await?;

        Ok(PasskeyChallenge {
            challenge_id,
            options_json,
        })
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
        use webauthn_rs::prelude::*;

        let user_id = require_user_id(ctx)?;

        let state_record = self
            .app
            .db()
            .get_webauthn_state(&challenge_id)
            .await?
            .ok_or_else(|| anyhow!("Registration challenge not found or expired"))?;

        if state_record.kind != "reg" {
            return Err(anyhow!("Invalid challenge kind"));
        }
        if state_record.user_id.as_deref() != Some(user_id.as_str()) {
            return Err(anyhow!("Challenge belongs to a different user"));
        }

        let now = crate::clock::now_sec();
        if now >= state_record.expires_at {
            let _ = self.app.db().delete_webauthn_state(&challenge_id).await;
            return Err(anyhow!("Registration challenge expired"));
        }

        let reg_state: PasskeyRegistration = serde_json::from_str(&state_record.state_json)
            .map_err(|e| anyhow!("Failed to deserialize registration state: {e}"))?;
        let reg_credential: RegisterPublicKeyCredential = serde_json::from_str(&credential_json)
            .map_err(|e| anyhow!("Failed to parse credential: {e}"))?;

        let webauthn = ctx.data_unchecked::<Arc<Webauthn>>();
        let passkey = webauthn
            .finish_passkey_registration(&reg_credential, &reg_state)
            .map_err(|e| anyhow!("Passkey registration failed: {e}"))?;

        // Re-check the cap to guard against a race with a second concurrent
        // registration from the same user.
        let count = self
            .app
            .db()
            .count_webauthn_credentials_by_user(&user_id)
            .await?;
        if count >= MAX_PASSKEYS_PER_USER {
            let _ = self.app.db().delete_webauthn_state(&challenge_id).await;
            return Err(anyhow!(
                "Maximum of {MAX_PASSKEYS_PER_USER} passkeys allowed"
            ));
        }

        let cred_id = URL_SAFE_NO_PAD.encode(passkey.cred_id().as_slice());
        let passkey_json = serde_json::to_string(&passkey)
            .map_err(|e| anyhow!("Failed to serialize passkey: {e}"))?;

        let cred = self
            .app
            .db()
            .create_webauthn_credential(&cred_id, &user_id, &name, &passkey_json)
            .await?;

        let _ = self.app.db().delete_webauthn_state(&challenge_id).await;

        info!(
            "Passkey registered for user_id={} cred_id={}",
            user_id, cred_id
        );

        Ok(cred.into())
    }

    /// Start a discoverable passkey login (no username required). Returns a JSON
    /// challenge to pass to the browser's WebAuthn API.
    async fn begin_passkey_login(&self, ctx: &Context<'_>) -> Result<PasskeyChallenge> {
        use webauthn_rs::prelude::*;

        let webauthn = ctx.data_unchecked::<Arc<Webauthn>>();
        let (rcr, auth_state) = webauthn
            .start_discoverable_authentication()
            .map_err(|e| anyhow!("Failed to start passkey login: {e}"))?;

        let options_json = serde_json::to_string(&rcr.public_key)
            .map_err(|e| anyhow!("Failed to serialize login options: {e}"))?;
        let state_json = serde_json::to_string(&auth_state)
            .map_err(|e| anyhow!("Failed to serialize auth state: {e}"))?;

        let challenge_id = nanoid::nanoid!(32);
        let expires_at = crate::expire::ExpirePolicy::WebauthnChallenge.from_now();

        self.app
            .db()
            .put_webauthn_state(&challenge_id, "auth", None, &state_json, expires_at)
            .await?;

        Ok(PasskeyChallenge {
            challenge_id,
            options_json,
        })
    }

    /// Finish passkey login: verify the browser response and return an opaque
    /// `mtu_` token. `Ok(None)` for anything that means "this credential doesn't
    /// authenticate" (expired challenge, unknown credential, disabled user) — an
    /// `Err` is reserved for the request itself being malformed.
    async fn finish_passkey_login(
        &self,
        ctx: &Context<'_>,
        challenge_id: String,
        credential_json: String,
    ) -> Result<Option<String>> {
        use webauthn_rs::prelude::*;

        let state_record = self
            .app
            .db()
            .get_webauthn_state(&challenge_id)
            .await?
            .ok_or_else(|| anyhow!("Login challenge not found or expired"))?;

        if state_record.kind != "auth" {
            return Err(anyhow!("Invalid challenge kind"));
        }

        let now = crate::clock::now_sec();
        if now >= state_record.expires_at {
            let _ = self.app.db().delete_webauthn_state(&challenge_id).await;
            return Ok(None);
        }

        let auth_state: DiscoverableAuthentication = serde_json::from_str(&state_record.state_json)
            .map_err(|e| anyhow!("Failed to deserialize auth state: {e}"))?;
        let auth_credential: PublicKeyCredential = serde_json::from_str(&credential_json)
            .map_err(|_| anyhow!("Failed to parse credential"))?;

        let webauthn = ctx.data_unchecked::<Arc<Webauthn>>();
        let (_user_handle, cred_id_bytes) = webauthn
            .identify_discoverable_authentication(&auth_credential)
            .map_err(|e| anyhow!("Failed to identify credential: {e}"))?;

        let cred_id_str = URL_SAFE_NO_PAD.encode(cred_id_bytes);
        let stored = match self.app.db().get_webauthn_credential(&cred_id_str).await? {
            Some(c) => c,
            None => {
                info!("finish_passkey_login: unknown credential {}", cred_id_str);
                let _ = self.app.db().delete_webauthn_state(&challenge_id).await;
                return Ok(None);
            }
        };

        let mut passkey: Passkey = serde_json::from_str(&stored.passkey_json)
            .map_err(|e| anyhow!("Failed to deserialize stored passkey: {e}"))?;

        let auth_result = webauthn
            .finish_discoverable_authentication_v2(&auth_credential, auth_state, &passkey)
            .map_err(|e| anyhow!("Passkey authentication failed: {e}"))?;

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
        let _ = self
            .app
            .db()
            .update_webauthn_credential(
                &cred_id_str,
                db::WebauthnCredentialUpdate::TouchLastUsed {
                    passkey_json: updated_json,
                },
            )
            .await;

        let _ = self.app.db().delete_webauthn_state(&challenge_id).await;

        match self
            .app
            .db()
            .get_users(&[&stored.user_id])
            .await?
            .into_iter()
            .next()
            .flatten()
        {
            Some(user) if user.enabled => {}
            _ => {
                info!(
                    "finish_passkey_login: user disabled or missing id={}",
                    stored.user_id
                );
                return Ok(None);
            }
        }

        let token = auth::issue_user_token(&*self.app, &stored.user_id).await?;
        info!(
            "Passkey login for user_id={} cred_id={}",
            stored.user_id, cred_id_str
        );
        Ok(Some(token))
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
        let user_id = require_user_id(ctx)?;

        let cred = self
            .app
            .db()
            .get_webauthn_credential(&id)
            .await?
            .ok_or_else(|| anyhow!("Passkey not found"))?;
        if cred.user_id != user_id {
            return Err(anyhow!("Passkey not found"));
        }

        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err(anyhow!("Name cannot be empty"));
        }

        self.app
            .db()
            .update_webauthn_credential(&id, db::WebauthnCredentialUpdate::Rename(trimmed.clone()))
            .await?;

        Ok(PasskeyInfo {
            id: cred.id,
            name: trimmed,
            created_at: cred.created_at as i64,
            last_used_at: cred.last_used_at.map(|t| t as i64),
        })
    }

    /// Delete one of the authenticated user's passkeys. Same ownership-hiding
    /// "not found" as [`Self::rename_passkey`].
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn delete_passkey(&self, ctx: &Context<'_>, id: String) -> Result<bool> {
        let user_id = require_user_id(ctx)?;

        let cred = self
            .app
            .db()
            .get_webauthn_credential(&id)
            .await?
            .ok_or_else(|| anyhow!("Passkey not found"))?;
        if cred.user_id != user_id {
            return Err(anyhow!("Passkey not found"));
        }

        self.app.db().delete_webauthn_credential(&id).await?;
        Ok(true)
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
        let user_id = require_user_id(ctx)?;

        let grant = self
            .app
            .db()
            .get_oauth_grant(&id)
            .await?
            .ok_or_else(|| anyhow!("OAuth grant not found"))?;
        if grant.user_id != user_id {
            return Err(anyhow!("OAuth grant not found"));
        }

        self.app.db().delete_oauth_grant(&id).await?;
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
    ) -> Result<crate::graphql::OAuthGrant> {
        let user_id = require_user_id(ctx)?;

        let mut grant = self
            .app
            .db()
            .get_oauth_grant(&id)
            .await?
            .ok_or_else(|| anyhow!("OAuth grant not found"))?;
        if grant.user_id != user_id {
            return Err(anyhow!("OAuth grant not found"));
        }

        let instance_ids = match instance_ids {
            None => None,
            Some(ids) => {
                let user = actor(ctx).require_user()?;
                let chosen: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
                Some(
                    crate::oauth::validate_grant_instances(&chosen, user.memberships)
                        .map_err(|e| anyhow!(e))?,
                )
            }
        };

        self.app
            .db()
            .update_oauth_grant(
                &id,
                db::OAuthGrantUpdateShape::SetLimits {
                    instance_ids: instance_ids.clone(),
                    read_only,
                },
            )
            .await?;
        grant.instance_ids = instance_ids;
        grant.read_only = read_only;
        Ok(crate::graphql::OAuthGrant::new(grant))
    }

    // ── Finance settings ────────────────────────────────────────────────────

    /// Full-replace a finance instance's seller settings/payment footer —
    /// `InstanceUpdateShape::SetFinanceSettings`. Owner-or-superuser, the
    /// same posture as `addInboundAddress`/`createApiToken`: this is
    /// instance settings, not something a plain agent can change. Rejects a
    /// support instance (`db::require_instance_kind`) — see CLAUDE.md's
    /// "Finance" house rule.
    ///
    /// Every string field in `input` is trimmed; a blank result after
    /// trimming `REMOVE`s the corresponding attribute rather than writing an
    /// empty string, per the omit-optional-attributes house rule — this is a
    /// full replace, so a field the caller leaves blank is explicitly
    /// cleared, not left alone. `gstRegistered` is written `true` or
    /// `REMOVE`d — see `db::Instance::gst_registered`'s doc comment.
    /// `currency` follows the same blank-means-absent rule (absent defaults
    /// to `"AUD"` — `db::Instance::currency_or_default`); a non-blank value
    /// must be 3 uppercase ASCII letters (`db::validate_currency_code`).
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn update_finance_settings(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: FinanceSettingsInput,
    ) -> Result<Instance<A>> {
        let row = settings::update(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Add a brand — another name this finance instance issues under
    /// (e.g. a registered business name beside the owner's legal name).
    /// Owner-or-superuser, like `updateFinanceSettings`: brands are
    /// instance settings. At most `db::MAX_BRANDS`. Returns the instance,
    /// so a client's cached `brands` updates in place. See CLAUDE.md's
    /// "Brands" entry.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn add_brand(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: BrandInput,
    ) -> Result<Instance<A>> {
        let row = settings::add_brand(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Full-replace a brand, including `archived` (default `false`). An
    /// archived brand can't be chosen for a new project or expense but
    /// still appears in filters; there is no delete. The default brand
    /// (`"default"`) is the instance's finance settings — change it with
    /// `updateFinanceSettings`. Changing a brand changes drafts and
    /// future invoices, never a finalized one.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn update_brand(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        brand_id: ID,
        input: BrandInput,
        #[graphql(default)] archived: bool,
    ) -> Result<Instance<A>> {
        let row = settings::update_brand(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            brand_id.as_str(),
            input.into(),
            archived,
        )
        .await?;
        Ok(Instance::new(row))
    }

    // ── Household ─────────────────────────────────────────────────────────────

    /// Add a person to a household instance. Member; refuses another kind of
    /// instance. See `HouseholdPersonInput`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_person(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: HouseholdPersonInput,
    ) -> Result<HouseholdPerson<A>> {
        Ok(HouseholdPerson::new(
            household::people::create(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &input.into(),
            )
            .await?,
        ))
    }

    /// Full-replace a household person, including `archived` (default
    /// `false`). There is no delete. `NOT_FOUND` for missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_person(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: HouseholdPersonInput,
        #[graphql(default)] archived: bool,
    ) -> Result<HouseholdPerson<A>> {
        Ok(HouseholdPerson::new(
            household::people::update(
                &*self.app,
                actor(ctx).writer()?,
                id.as_str(),
                &input.into(),
                archived,
            )
            .await?,
        ))
    }

    /// Add an account to a household instance. Member; refuses another kind
    /// of instance. See `HouseholdAccountInput`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_account(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: HouseholdAccountInput,
    ) -> Result<HouseholdAccount<A>> {
        Ok(HouseholdAccount::new(
            household::accounts::create(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &input.into(),
            )
            .await?,
        ))
    }

    /// Full-replace a household account. There is no delete; set
    /// `closedOn` instead. `NOT_FOUND` for missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_account(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: HouseholdAccountInput,
    ) -> Result<HouseholdAccount<A>> {
        Ok(HouseholdAccount::new(
            household::accounts::update(
                &*self.app,
                actor(ctx).writer()?,
                id.as_str(),
                &input.into(),
            )
            .await?,
        ))
    }

    /// Load AUD/USD exchange rates into a household instance from the
    /// Reserve Bank of Australia's table F11.1 CSV (`csv` is the file's text).
    /// Idempotent: a date already loaded is overwritten. Owner only (a plain
    /// agent can read rates but not load them); refuses another kind of
    /// instance and a file that doesn't parse, writing nothing.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(instance_id.to_string()))")]
    async fn import_household_fx_rates(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        csv: String,
    ) -> Result<FxImportResult> {
        Ok(
            household::fx::import(&*self.app, actor(ctx).writer()?, instance_id.as_str(), &csv)
                .await?
                .into(),
        )
    }

    /// Import one bank export (`content` is the file's text; only NAB CSV so
    /// far) into a household account. Checks everything first — the file's
    /// account number against the account's, and its running balance — and
    /// refuses a file that fails, writing nothing. Safe to repeat: the same
    /// file again reports `alreadyImported` (or finishes an interrupted
    /// import), and transactions already there from an overlapping file are
    /// skipped. Any member; `NOT_FOUND` for an account that's missing or not
    /// yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn import_household_statement(
        &self,
        ctx: &Context<'_>,
        account_id: ID,
        filename: String,
        content: String,
    ) -> Result<HouseholdImportResult> {
        Ok(household::imports::import(
            &*self.app,
            actor(ctx).writer()?,
            account_id.as_str(),
            &filename,
            &content,
        )
        .await?
        .into())
    }

    /// Resolve an import conflict: `IGNORE` keeps the stored transactions
    /// (and drops any held rows), `INSERT` adds the held rows beside them,
    /// `SUPERSEDE` adds the held rows and supersedes the stored ones (kept,
    /// but hidden from every listing). Nothing is deleted. One-way: a
    /// resolved conflict can't be reopened. Any member; `NOT_FOUND` for a
    /// conflict that's missing or not yours, `CONFLICT` if already resolved.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn resolve_household_conflict(
        &self,
        ctx: &Context<'_>,
        id: ID,
        resolution: HouseholdConflictResolution,
    ) -> Result<HouseholdConflict<A>> {
        Ok(HouseholdConflict::new(
            household::imports::resolve_conflict(
                &*self.app,
                actor(ctx).writer()?,
                id.as_str(),
                resolution.into(),
            )
            .await?,
        ))
    }

    /// Add a merchant to a household instance. Names are unique in the
    /// household, ignoring case. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_merchant(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        name: String,
    ) -> Result<HouseholdMerchant> {
        Ok(household::merchants::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &name,
        )
        .await?
        .into())
    }

    /// Rename a merchant. Any member; `NOT_FOUND` for one that's missing or
    /// not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_merchant(
        &self,
        ctx: &Context<'_>,
        id: ID,
        name: String,
    ) -> Result<HouseholdMerchant> {
        Ok(
            household::merchants::rename(&*self.app, actor(ctx).writer()?, id.as_str(), &name)
                .await?
                .into(),
        )
    }

    /// Add an event — a one-off (a trip, a build) transactions can belong
    /// to, so it can be left out of baseline spending. A transaction's
    /// `eventId` names one. Names are unique in the household, ignoring
    /// case; `description` says what belongs (dates, places, kinds of
    /// transaction). Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_event(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        name: String,
        description: Option<String>,
    ) -> Result<HouseholdEvent> {
        Ok(household::events::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &name,
            description.as_deref(),
        )
        .await?
        .into())
    }

    /// Change an event's name, description and whether it is archived.
    /// Only what is given changes; a blank `description` removes it. An
    /// archived event is hidden and can't be given to a transaction; those
    /// that have it keep it. There is no delete. Member; `NOT_FOUND` for
    /// an id the household doesn't have.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn update_household_event(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        id: ID,
        name: Option<String>,
        description: Option<String>,
        archived: Option<bool>,
    ) -> Result<HouseholdEvent> {
        Ok(household::events::update(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            id.as_str(),
            name.as_deref(),
            description.as_deref(),
            archived,
        )
        .await?
        .into())
    }

    /// Add a rule: transactions matching `match` get the values in `set`,
    /// as source `RULE`. New imports are enriched by the rules as they
    /// arrive; creating a rule changes no existing transaction —
    /// `applyHouseholdRules` does. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_rule(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: HouseholdRuleInput,
    ) -> Result<HouseholdRule> {
        Ok(household::rules::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &input.into(),
        )
        .await?
        .into())
    }

    /// Replace a rule, whole (`disabled: true` switches it off; there is no
    /// delete). Values it already set on transactions stay. Any member;
    /// `NOT_FOUND` for one that's missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_rule(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: HouseholdRuleInput,
    ) -> Result<HouseholdRule> {
        Ok(
            household::rules::update(&*self.app, actor(ctx).writer()?, id.as_str(), &input.into())
                .await?
                .into(),
        )
    }

    /// Run the enabled rules over every transaction of the instance. A rule
    /// replaces an AI client's unconfirmed value, never one a person set or
    /// confirmed. Safe to repeat; changes at most 300 transactions a call
    /// (`more` says to call again). Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn apply_household_rules(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<HouseholdRulesApplied> {
        Ok(
            household::rules::apply(&*self.app, actor(ctx).writer()?, instance_id.as_str())
                .await?
                .into(),
        )
    }

    /// Propose enrichment for up to 50 transactions (source `LLM`, each with
    /// a 0–100 confidence). The whole batch is validated before anything is
    /// written. A field a person set or confirmed, or that a rule set, is
    /// never overwritten — it comes back in `skipped`. Applied fields are unconfirmed. The bank's
    /// own facts never change. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn propose_household_enrichment(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        proposals: Vec<HouseholdEnrichmentProposal>,
    ) -> Result<Vec<HouseholdEnrichmentResult>> {
        Ok(into_all(
            household::enrichment::propose(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &into_all(proposals),
            )
            .await?,
        ))
    }

    /// Record a person's decision on up to 50 transactions: the values
    /// given are set as theirs, `clear` removes fields, and every other
    /// field already set is confirmed — so a confirmation with only a
    /// `txnId` means "what's there is right". Confirmed fields are never
    /// overwritten by a proposal. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn confirm_household_enrichment(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        confirmations: Vec<HouseholdEnrichmentConfirmation>,
    ) -> Result<Vec<HouseholdEnrichmentResult>> {
        Ok(into_all(
            household::enrichment::confirm(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &into_all(confirmations),
            )
            .await?,
        ))
    }

    /// Flag up to 50 transactions for follow-up: the caller wants to be
    /// asked about them before anything more is decided (`note` says what,
    /// if given; flagging again replaces it). It changes no enrichment value
    /// and confirms nothing — `householdFollowUps` lists them, and
    /// `clearHouseholdFollowUp` takes the flag off. Member; refuses another
    /// kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn flag_household_follow_up(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_ids: Vec<ID>,
        note: Option<String>,
    ) -> Result<Vec<HouseholdTransaction>> {
        Ok(into_all(
            household::review::set_follow_up(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &id_strings(txn_ids),
                true,
                note.as_deref(),
            )
            .await?,
        ))
    }

    /// Take the follow-up flag off up to 50 transactions — the question has
    /// been asked and answered. Nothing else changes. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn clear_household_follow_up(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_ids: Vec<ID>,
    ) -> Result<Vec<HouseholdTransaction>> {
        Ok(into_all(
            household::review::set_follow_up(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &id_strings(txn_ids),
                false,
                None,
            )
            .await?,
        ))
    }

    /// Link the two sides of one transfer between two of the household's
    /// accounts: money out of one, the same amount into the other (in
    /// another currency, any two opposite amounts), at most 14 days apart.
    /// Each then names the other, and both become kind `TRANSFER` (category
    /// `transfer.internal`), so no report counts either as spending or
    /// income. A proposal like `proposeHouseholdEnrichment` (source `LLM`,
    /// unconfirmed, with a 0–100 confidence): confirm it with
    /// `confirmHouseholdEnrichment`. Refused when either side is already
    /// linked to something else, is split, has a refund link, or has a kind
    /// a person or rule set to anything but `TRANSFER`. Linking the same
    /// pair again changes nothing. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn link_household_transfer(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        other_txn_id: ID,
        confidence: i32,
    ) -> Result<HouseholdLinkResult> {
        Ok(household::links::transfer(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            other_txn_id.as_str(),
            confidence,
        )
        .await?
        .into())
    }

    /// Link a refund (money in) to the purchase it gives money back for
    /// (money out, dated on or before it), so a report can net one against
    /// the other. The refund becomes kind `REFUND`; the purchase lists it
    /// in `refundedByTxnIds`. A purchase's refunds in its own currency
    /// can't add up to more than it; one in another currency keeps both
    /// amounts, unchecked. A proposal (source `LLM`, unconfirmed,
    /// with a 0–100 confidence), like `linkHouseholdTransfer`. Member;
    /// refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn link_household_refund(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        refund_txn_id: ID,
        purchase_txn_id: ID,
        confidence: i32,
    ) -> Result<HouseholdLinkResult> {
        Ok(household::links::refund(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            refund_txn_id.as_str(),
            purchase_txn_id.as_str(),
            confidence,
        )
        .await?
        .into())
    }

    /// Remove a link — a person's decision that it was wrong. `TRANSFER`
    /// clears both sides; `REFUND` (name the refund) clears it and its
    /// entry on the purchase. Kinds and categories stay as they are, and
    /// can be changed again once unlinked. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn unlink_household_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        link: HouseholdLinkKind,
    ) -> Result<HouseholdLinkResult> {
        Ok(household::links::unlink(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            link.into(),
        )
        .await?
        .into())
    }

    /// Link one transaction to the record it is the bank's side of in one
    /// of Toolbox's finance instances: `INVOICE_PAYMENT` (money in, against
    /// the finalized invoice `recordId`) or `EXPENSE` (money out, the
    /// expense `recordId`). The caller must be a member of that finance
    /// instance too; a record they can't see is `NOT_FOUND`, like one that
    /// doesn't exist. Only the ids are stored. A proposal (source `LLM`,
    /// unconfirmed, with a 0–100 confidence) that replaces an unconfirmed
    /// link and leaves a confirmed one alone (`skipped`). Changes nothing
    /// in the finance instance. To remove it, `confirmHouseholdEnrichment`
    /// with `clear: [FINANCE]`. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn link_household_finance_record(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        kind: HouseholdFinanceLinkKind,
        record_id: ID,
        confidence: i32,
    ) -> Result<HouseholdEnrichmentResult> {
        Ok(household::links::link_finance_record(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            kind.into(),
            record_id.as_str(),
            confidence,
        )
        .await?
        .into())
    }

    /// Record what one transaction in another currency (a US card used in
    /// Australia) came to in AUD, exactly, as a receipt or purchase
    /// confirmation says: `audCents`, a positive magnitude whatever the
    /// transaction's sign. Reports then use it in place of a figure
    /// converted at the day's rate, and the parts of a split share it in
    /// proportion. A proposal (source `LLM`, unconfirmed, with a 0–100
    /// confidence) that replaces an unconfirmed amount and leaves a
    /// confirmed one alone (`skipped`). To remove it,
    /// `confirmHouseholdEnrichment` with `clear: [AUD_AMOUNT]`. Refuses a
    /// transaction already in AUD. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn set_household_aud_amount(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        aud_cents: i64,
        confidence: i32,
    ) -> Result<HouseholdEnrichmentResult> {
        Ok(household::links::set_aud_amount(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            aud_cents,
            confidence,
        )
        .await?
        .into())
    }

    /// Split one transaction into 2–20 parts that add up to its amount
    /// exactly, each signed like it and carrying the enrichment values that
    /// differ from the transaction's own (a supermarket shop that was part
    /// gift). Replaces an unconfirmed split; a confirmed one is left alone
    /// (`skipped`). A proposal (source `LLM`, unconfirmed, with a 0–100
    /// confidence). To remove a split, `confirmHouseholdEnrichment` with
    /// `clear: [SPLITS]`. A linked transfer can't be split. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn split_household_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        parts: Vec<HouseholdSplitInput>,
        confidence: i32,
    ) -> Result<HouseholdEnrichmentResult> {
        Ok(household::links::split(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            &into_all(parts),
            confidence,
        )
        .await?
        .into())
    }

    /// Mint a presigned PUT for a receipt's file, at
    /// `household-receipts/{instanceId}/{random}/{filename}`. PUT the file
    /// there with the same `Content-Type`, then call
    /// `attachHouseholdReceipt` with the returned key. A PDF, an image
    /// (JPEG, PNG, WebP, GIF, HEIC) or an emailed receipt (text, HTML, the
    /// message); at most 20 MB. `txnId` is optional: the key belongs to the
    /// household, not a transaction, so a file can be uploaded before its
    /// transaction exists (given, it is checked to be a live one). Member;
    /// refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_receipt_upload(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: Option<ID>,
        filename: String,
        content_type: String,
    ) -> Result<HouseholdReceiptUpload> {
        Ok(household::receipts::create_upload(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_ref().map(|t| t.as_str()),
            &filename,
            &content_type,
        )
        .await?
        .into())
    }

    /// Record a receipt on a transaction — imported or provisional: a file
    /// uploaded to a `key` from `createHouseholdReceiptUpload` (with its
    /// `contentType`), what the receipt says (`details`), or both; one of
    /// the two is required. At most 10 a transaction. Refused (`FORBIDDEN`)
    /// for a key outside this household, a file that isn't there yet, or
    /// one over 20 MB. The file is kept for good. Member; refuses another
    /// kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn attach_household_receipt(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        key: Option<String>,
        content_type: Option<String>,
        details: Option<HouseholdReceiptDetailsInput>,
    ) -> Result<HouseholdReceipt> {
        Ok(household::receipts::attach(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            key.as_deref(),
            content_type.as_deref(),
            details.map(Into::into).as_ref(),
        )
        .await?
        .into())
    }

    /// The same in one call for a small file: `contentBase64` is the file
    /// itself, at most 1 MiB decoded — a fallback for a client that can't
    /// PUT to a URL, since every byte sent this way costs the caller. Member;
    /// refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    #[allow(clippy::too_many_arguments)]
    async fn upload_household_receipt(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        filename: String,
        content_type: String,
        content_base64: String,
        details: Option<HouseholdReceiptDetailsInput>,
    ) -> Result<HouseholdReceipt> {
        Ok(household::receipts::upload_inline(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            &filename,
            &content_type,
            &content_base64,
            details.map(Into::into).as_ref(),
        )
        .await?
        .into())
    }

    /// Replace what a receipt says (a full replace: a part left out is
    /// removed). Its total can't change while it has items. Member;
    /// refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn update_household_receipt(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        receipt_id: ID,
        details: HouseholdReceiptDetailsInput,
    ) -> Result<HouseholdReceipt> {
        Ok(household::receipts::update(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            receipt_id.as_str(),
            &details.into(),
        )
        .await?
        .into())
    }

    /// Enter a purchase from its receipt before the bank's export has it:
    /// a **provisional** transaction. It counts as spending like any
    /// other, takes enrichment, a split, a spread and receipts, and is
    /// later matched to its bank transaction
    /// (`matchHouseholdProvisionalTransaction`) or voided. `enrichment`
    /// (with `confidence`) is applied as a proposal. When imported
    /// transactions that could already be this purchase exist, nothing is
    /// created and they are returned as `candidates`, unless
    /// `createAnyway`. The same `sourceRef` twice returns the first.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_provisional_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: hp::HouseholdProvisionalInput,
        enrichment: Option<super::household::HouseholdEnrichmentInput>,
        confidence: Option<i32>,
        #[graphql(default = false)] create_anyway: bool,
    ) -> Result<hp::HouseholdProvisionalCreateResult> {
        Ok(household::provisional::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &input.into(),
            enrichment.map(Into::into).as_ref(),
            confidence,
            create_anyway,
        )
        .await?
        .into())
    }

    /// Match a provisional transaction to the imported one that is its
    /// bank side. The imported one stays and takes the provisional one's
    /// values (except over anything a person set or confirmed) and its
    /// receipts; the provisional one is kept, out of every listing and
    /// total. The amounts must be equal in the same currency unless
    /// `allowAmountDifference` (a tip, a surcharge, another currency) —
    /// the imported amount is the one kept, and a split is scaled to it.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn match_household_provisional_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        provisional_txn_id: ID,
        txn_id: ID,
        confidence: i32,
        #[graphql(default = false)] allow_amount_difference: bool,
    ) -> Result<hp::HouseholdProvisionalMatchResult> {
        Ok(household::provisional::match_to(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            provisional_txn_id.as_str(),
            txn_id.as_str(),
            confidence,
            allow_amount_difference,
        )
        .await?
        .into())
    }

    /// Undo a match — a person's decision that the two aren't the same
    /// purchase. The imported transaction's enrichment goes back to what
    /// it was before the match, the provisional one is open again and the
    /// receipts that came with it return to it. Member; refuses another
    /// kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn unmatch_household_provisional_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        provisional_txn_id: ID,
    ) -> Result<hp::HouseholdProvisionalMatchResult> {
        Ok(household::provisional::unmatch(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            provisional_txn_id.as_str(),
        )
        .await?
        .into())
    }

    /// Correct a provisional transaction in place: its date, amount,
    /// currency, description or account (only what is passed changes; the
    /// currency is never defaulted from the account). Refused for an
    /// imported, matched or voided one. Prefer this to voiding a
    /// transaction entered with a wrong figure — a void is permanent and
    /// keeps the `sourceRef`. Its enrichment, receipts and identity are
    /// untouched, except that a split is scaled to a new amount; an exact
    /// AUD amount or a finance link that the change would contradict
    /// must be cleared first. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn update_household_provisional_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        input: hp::HouseholdProvisionalUpdateInput,
    ) -> Result<HouseholdTransaction> {
        Ok(household::provisional::update(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            &input.into(),
        )
        .await?
        .into())
    }

    /// Give up on a provisional transaction: entered by mistake, or it
    /// never reached the account. It is kept, with its receipts, out of
    /// every listing and total; there is no un-void. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn void_household_provisional_transaction(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        reason: Option<String>,
    ) -> Result<HouseholdTransaction> {
        Ok(household::provisional::void(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            reason.as_deref(),
        )
        .await?
        .into())
    }

    /// Take a receipt off its transaction. Nothing is deleted: the row and
    /// the file are kept, out of every listing and search. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn remove_household_receipt(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        receipt_id: ID,
    ) -> Result<bool> {
        household::receipts::remove(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            receipt_id.as_str(),
        )
        .await?;
        Ok(true)
    }

    /// Replace a receipt's item list: every line that makes up its total,
    /// in order. The lines must add up to `totalCents` exactly (a discount
    /// is a negative line; tax, a tip or a surcharge is a line only when
    /// it is added on top), and that becomes the receipt's total. At most
    /// 200 lines. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn set_household_receipt_items(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        receipt_id: ID,
        items: Vec<HouseholdReceiptItemInput>,
        total_cents: i64,
    ) -> Result<HouseholdReceipt> {
        Ok(household::receipts::set_items(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            receipt_id.as_str(),
            &into_all(items),
            total_cents,
        )
        .await?
        .into())
    }

    /// Split a transaction by the lines of one of its receipts: each group
    /// of lines becomes a part carrying the group's values, and the product
    /// lines no group names become one more part with the transaction's
    /// own. Lines that aren't products (tax, a tip, a discount, shipping)
    /// are shared over the products in proportion unless a group names
    /// them. The parts add up to the transaction's amount exactly; where
    /// the receipt's total differs from it, they are scaled to it only
    /// with `allowScaling`. Otherwise exactly `splitHouseholdTransaction`:
    /// a proposal with a confidence, leaving a confirmed split alone.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    #[allow(clippy::too_many_arguments)]
    async fn split_household_transaction_by_items(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_id: ID,
        receipt_id: ID,
        groups: Vec<HouseholdItemGroupInput>,
        remainder_note: Option<String>,
        #[graphql(default = false)] allow_scaling: bool,
        confidence: i32,
    ) -> Result<HouseholdItemSplitResult> {
        Ok(household::receipts::split_by_items(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            receipt_id.as_str(),
            &into_all(groups),
            remainder_note.as_deref(),
            allow_scaling,
            confidence,
        )
        .await?
        .into())
    }

    /// Record an account's closing balance on a day, as a statement shows
    /// it (`balanceCents` signed from the account's perspective: money owed
    /// is negative), and report whether the imported transactions agree.
    /// One per account per day — recording the day again replaces it. Not in
    /// the future. Any member; `NOT_FOUND` for an account that's missing or
    /// not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn record_household_balance(
        &self,
        ctx: &Context<'_>,
        account_id: ID,
        date: String,
        balance_cents: i64,
        note: Option<String>,
    ) -> Result<HouseholdBalanceCheck> {
        Ok(household::balances::record(
            &*self.app,
            actor(ctx).writer()?,
            account_id.as_str(),
            &date,
            balance_cents,
            note.as_deref(),
        )
        .await?
        .into())
    }

    /// Delete a recorded balance (a mistyped amount or day); returns its id.
    /// Transactions are untouched. Any member; `NOT_FOUND` for one that's
    /// missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn remove_household_balance_check(&self, ctx: &Context<'_>, id: ID) -> Result<ID> {
        Ok(ID(household::balances::remove(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
        )
        .await?))
    }

    // ── Household investments ─────────────────────────────────────────────────

    /// Add a holding: one security owned by one person, or jointly in equal
    /// shares. It starts empty; `addHouseholdHoldingEvents` records its
    /// history. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_holding(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: HouseholdHoldingInput,
    ) -> Result<HouseholdHoldingInfo> {
        Ok(household::portfolio::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &input.into(),
        )
        .await?
        .into())
    }

    /// Change a holding's details (a full replace). Its owners and currency
    /// are fixed once it has a history. Any member; `NOT_FOUND` for one
    /// that's missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_holding(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: HouseholdHoldingInput,
    ) -> Result<HouseholdHoldingInfo> {
        Ok(household::portfolio::update(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            &input.into(),
        )
        .await?
        .into())
    }

    /// Delete a holding with no history; `CONFLICT` for one that has any.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn delete_household_holding(&self, ctx: &Context<'_>, id: ID) -> Result<ID> {
        Ok(ID(household::portfolio::delete(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
        )
        .await?))
    }

    /// Record buys, sales, splits, residency changes, returns of capital and
    /// dividends — up to 50, on any of the household's holdings, all or
    /// nothing. Refused when a history wouldn't work out (more sold than
    /// held on that day), or when the same entry is already there unless
    /// `allowDuplicates`. Returns the holdings changed. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn add_household_holding_events(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        events: Vec<HouseholdNewHoldingEventInput>,
        #[graphql(default = false)] allow_duplicates: bool,
    ) -> Result<Vec<HouseholdHoldingInfo>> {
        Ok(into_all(
            household::portfolio::add_events(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &into_all(events),
                allow_duplicates,
            )
            .await?,
        ))
    }

    /// Correct an entry (a full replace). Everything after it is worked out
    /// again; refused when that no longer adds up.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_holding_event(
        &self,
        ctx: &Context<'_>,
        holding_id: ID,
        event_id: ID,
        event: HouseholdHoldingEventInput,
    ) -> Result<HouseholdHoldingInfo> {
        Ok(household::portfolio::update_event(
            &*self.app,
            actor(ctx).writer()?,
            holding_id.as_str(),
            event_id.as_str(),
            &event.into(),
        )
        .await?
        .into())
    }

    /// Remove an entry made by mistake; refused when what follows needs it.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn remove_household_holding_event(
        &self,
        ctx: &Context<'_>,
        holding_id: ID,
        event_id: ID,
    ) -> Result<HouseholdHoldingInfo> {
        Ok(household::portfolio::remove_event(
            &*self.app,
            actor(ctx).writer()?,
            holding_id.as_str(),
            event_id.as_str(),
        )
        .await?
        .into())
    }

    /// Record current prices by symbol, each for every holding of it.
    /// Toolbox fetches none itself. A price older than the one recorded is
    /// ignored. Returns the holdings changed. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn set_household_prices(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        prices: Vec<HouseholdPriceInput>,
    ) -> Result<Vec<HouseholdHoldingInfo>> {
        Ok(into_all(
            household::portfolio::set_prices(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &into_all(prices),
            )
            .await?,
        ))
    }

    /// One financial year of `householdInvestmentTaxYear` as an `.xlsx` for
    /// an accountant: a summary per person over every gain, dividend, parcel
    /// held at 30 June and entry of the year. Returns a presigned link. A
    /// mutation, like `downloadTaxWorkbook`, because it stores the file
    /// (under `exports/`, expired after a day). Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn download_household_investment_workbook(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        financial_year: i32,
        person_id: Option<ID>,
    ) -> Result<String> {
        household::portfolio::workbook(
            &*self.app,
            actor(ctx),
            instance_id.as_str(),
            financial_year,
            person_id.as_ref().map(|p| p.as_str()),
        )
        .await
    }

    // ── Clients ───────────────────────────────────────────────────────────────

    /// Create a client in a finance instance. Member, like `createProject`;
    /// rejects a support instance. See `ClientInput`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_client(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: ClientInput,
    ) -> Result<Client<A>> {
        let row = clients::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Client::new(row))
    }

    /// Update a client — full replace, including `archived`. Id-only,
    /// authorised like `updateProject` (`NOT_FOUND` for missing or not
    /// yours). A change reaches its projects' drafts; a finalized invoice
    /// froze its bill-to.
    async fn update_client(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: ClientInput,
        #[graphql(default)] archived: bool,
    ) -> Result<Client<A>> {
        let row = clients::update(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            input.into(),
            archived,
        )
        .await?;
        Ok(Client::new(row))
    }

    // ── Projects ──────────────────────────────────────────────────────────────

    /// Create a project in a finance instance. Member (owner or agent) —
    /// managing projects/items/draft invoices is day-to-day work, not an
    /// owner-only setting, per CLAUDE.md's "Finance" house rule. Rejects a
    /// support instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_project(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: CreateProjectInput,
    ) -> Result<Project<A>> {
        let row = projects::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Project::new(row))
    }

    /// Update a project — full replace, including `archived`. Takes only
    /// `id`; the instance it belongs to is a fact of the record, so
    /// authorization happens in the body after fetching the row (mirroring
    /// `require_ticket_member`) rather than a static `#[graphql(guard)]`. A
    /// project that doesn't exist, or whose instance the caller isn't a
    /// member of, is `NOT_FOUND` either way — no probing.
    async fn update_project(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: UpdateProjectInput,
    ) -> Result<Project<A>> {
        let archived = input.archived;
        let row = projects::update(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            input.into(),
            archived,
        )
        .await?;
        Ok(Project::new(row))
    }

    // ── Billable items ────────────────────────────────────────────────────────

    /// Record a billable item against a project. Any member of the project's
    /// (finance) instance — authorised through the project, like
    /// `updateProject`: `NOT_FOUND` for a missing project and a non-member
    /// alike, and a superuser without a membership is a non-member. An
    /// archived project takes no new items (un-archive it first). See
    /// `BillableItemInput` for the validation rules.
    async fn create_billable_item(
        &self,
        ctx: &Context<'_>,
        project_id: ID,
        input: BillableItemInput,
    ) -> Result<BillableItem<A>> {
        let row = items::create(
            &*self.app,
            actor(ctx).writer()?,
            project_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(BillableItem::new(row))
    }

    /// Full-replace a billable item's date/description/quantity/unit price.
    /// Id-only, authorised like `updateProject` (`NOT_FOUND` for missing or
    /// not yours). An unbilled item is a plain conditional update, unchanged
    /// from before invoices existed. An item on a *draft* invoice stays
    /// editable — the write also bumps that invoice's `version` in the same
    /// transaction (`db::Handler::update_billable_item`), conditioned on it
    /// still being a draft. An item on a *finalized* invoice is refused —
    /// checked up front here for a clear message, and again atomically in
    /// the write's condition, so a concurrent finalize is never silently
    /// edited around.
    async fn update_billable_item(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: BillableItemInput,
    ) -> Result<BillableItem<A>> {
        let (item, invoice) =
            items::update(&*self.app, actor(ctx).writer()?, id.as_str(), input.into()).await?;
        Ok(match invoice {
            // Its known parent invoice — see `BillableItem`'s
            // `parent_invoice` doc comment.
            Some(invoice) => BillableItem::with_parent_invoice(item, invoice),
            None => BillableItem::new(item),
        })
    }

    /// Delete a billable item, returning its id (for the client's store).
    /// Unbilled only, regardless of the item's invoice's own status — see
    /// CLAUDE.md's "Finance" house rule. Deleting an item `rebillExpense`
    /// made frees its expense to be re-billed again (same transaction).
    async fn delete_billable_item(&self, ctx: &Context<'_>, id: ID) -> Result<ID> {
        let id = items::delete(&*self.app, actor(ctx).writer()?, id.as_str()).await?;
        Ok(ID(id))
    }

    // ── Expenses ──────────────────────────────────────────────────────────────

    /// Record an expense in a finance instance, optionally against one
    /// of its projects. Any member (owner or agent); superusers without a
    /// membership get nothing. Rejects a support instance. See
    /// `ExpenseInput` for which fields a purchase and a vehicle trip take.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_expense(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: ExpenseInput,
    ) -> Result<Expense<A>> {
        let row = expenses::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Expense::new(row))
    }

    /// Full-replace an expense — including its category (a purchase can
    /// become a trip and vice versa) and its project (omit `projectId` to
    /// detach it). Id-only, `NOT_FOUND` for missing or not yours. A trip's
    /// rate is looked up again from its (possibly new) date.
    async fn update_expense(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: ExpenseInput,
    ) -> Result<Expense<A>> {
        let row =
            expenses::update(&*self.app, actor(ctx).writer()?, id.as_str(), input.into()).await?;
        Ok(Expense::new(row))
    }

    /// Delete an expense, returning its id. Refused (`CONFLICT`) while it
    /// is re-billed — delete the billable item `rebillExpense` made first.
    async fn delete_expense(&self, ctx: &Context<'_>, id: ID) -> Result<ID> {
        let id = expenses::delete(&*self.app, actor(ctx).writer()?, id.as_str()).await?;
        Ok(ID(id))
    }

    // ── Invoices ──────────────────────────────────────────────────────────────

    /// Create a draft invoice for a project, in one transaction
    /// (`db::Handler::create_invoice`), from the project's unbilled items
    /// (`itemIds`), lines entered directly on it (`newItems`), or both.
    /// Authorised through the project like `createBillableItem` —
    /// `NOT_FOUND` for a missing project or a non-member alike; an archived
    /// project is allowed for `itemIds` alone (you may be finance final
    /// work on a job you've since archived) but takes no `newItems`, like
    /// `createBillableItem`. Every id in `itemIds` must belong to this
    /// project and be currently unbilled (`CONFLICT`/`NOT_FOUND`
    /// otherwise), no duplicates. Each of `newItems` is validated exactly as
    /// `createBillableItem` validates its input (an omitted price takes the
    /// project's default rate) and is created already on this draft — it
    /// never sits in the project's unbilled pool. 1–50 items in all
    /// (`MAX_INVOICE_ITEMS`). `reference` (a PO number, printed in place of
    /// the project's) and `notes` are optional — see `updateInvoiceDetails`.
    #[allow(clippy::too_many_arguments)]
    async fn create_invoice(
        &self,
        ctx: &Context<'_>,
        project_id: ID,
        #[graphql(default)] item_ids: Vec<ID>,
        #[graphql(default)] new_items: Vec<BillableItemInput>,
        reference: Option<String>,
        notes: Option<String>,
    ) -> Result<Invoice<A>> {
        let created = invoices::create(
            &*self.app,
            actor(ctx).writer()?,
            project_id.as_str(),
            invoices::CreateInvoiceInput {
                item_ids: item_ids.into_iter().map(|id| id.0).collect(),
                new_items: new_items.into_iter().map(Into::into).collect(),
                reference,
                notes,
            },
        )
        .await?;
        Ok(Invoice::new(created))
    }

    /// Set a draft's own `reference` (a PO number, printed in place of its
    /// project's) and `notes` (printed above the payment details) — a full
    /// replace: blank or omitted clears one. `CONFLICT` once finalized, or
    /// if it changed concurrently; bumps `version`, so a finalize that read
    /// the draft before this fails rather than freezing stale details.
    async fn update_invoice_details(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        reference: Option<String>,
        notes: Option<String>,
    ) -> Result<Invoice<A>> {
        let invoice = invoices::update_details(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            reference.as_deref(),
            notes.as_deref(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Add to a draft invoice — the project's unbilled items (`itemIds`),
    /// lines entered directly on it (`newItems`), or both — in one
    /// transaction (`db::Handler::add_invoice_items`) that also bumps the
    /// invoice's `version`. `NOT_FOUND`/`CONFLICT` and the `newItems` rules
    /// (validated like `createBillableItem`, refused for an archived
    /// project) are `createInvoice`'s; `CONFLICT` if the invoice is already
    /// finalized, or changed concurrently (a stale `version`).
    async fn add_invoice_items(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        #[graphql(default)] item_ids: Vec<ID>,
        #[graphql(default)] new_items: Vec<BillableItemInput>,
    ) -> Result<Invoice<A>> {
        let item_ids: Vec<String> = item_ids.into_iter().map(|id| id.0).collect();
        let new_items: Vec<items::BillableItemInput> =
            new_items.into_iter().map(Into::into).collect();
        let invoice = invoices::add_items(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            &item_ids,
            &new_items,
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Remove items from a draft invoice, in one transaction
    /// (`db::Handler::remove_invoice_items`) that also bumps the invoice's
    /// `version`. Removing every item (an empty draft) is allowed —
    /// finalizing one is not. `CONFLICT` if the invoice is finalized, an id
    /// isn't currently on it, or the invoice changed concurrently.
    async fn remove_invoice_items(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        item_ids: Vec<ID>,
    ) -> Result<Invoice<A>> {
        let item_ids: Vec<String> = item_ids.into_iter().map(|id| id.0).collect();
        let invoice = invoices::remove_items(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            &item_ids,
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Delete a draft invoice, returning its id. Draft only — a `Delete` on
    /// the invoice plus `REMOVE invoice_id` on each of its items, in one
    /// transaction (`db::Handler::delete_invoice`) conditioned on the
    /// `version` this resolver just read.
    async fn delete_invoice(&self, ctx: &Context<'_>, invoice_id: ID) -> Result<ID> {
        let id = invoices::delete(&*self.app, actor(ctx).writer()?, invoice_id.as_str()).await?;
        Ok(ID(id))
    }

    /// Finalize a draft invoice — CLAUDE.md's "finalize algorithm", steps
    /// 1–6: re-read the items this resolver's `require_invoice_member`
    /// fetch named (consistently, so this sees each item's just-attached
    /// `invoice_id`), read the project and instance (requiring
    /// `businessName` to be set), allocate the next number from the
    /// per-instance counter, build the frozen snapshot, and write it all in
    /// one conditional transaction with the number's reservation row
    /// (`db::Handler::finalize_invoice`). Strictly final — no void, no
    /// un-finalize; only `setInvoicePaid` may touch a finalized invoice
    /// afterward. `CONFLICT` if the draft changed concurrently (a stale
    /// `version`, checked both up front — via the consistent items read —
    /// and in the final write's own condition).
    ///
    /// `issueDate` may be any valid date, past or future — backdating is how
    /// an existing invoice is imported as it was issued. `number`, when given,
    /// replaces step 4's counter allocation with exactly that number — for
    /// importing an invoice under its original number. Owner-only, like
    /// `setNextInvoiceNumber`, since it can move the same counter. Any number
    /// no invoice in the instance already has is accepted, lower than the
    /// counter or not; a used one is `CONFLICT`, and the invoice stays a
    /// draft. A number above the counter moves the counter up to it first,
    /// so automatic numbering never runs into it. The guarantee against a
    /// duplicate is the number's reservation row, written in the same
    /// transaction as the finalize (`db::Handler::finalize_invoice`).
    ///
    /// `dueDate` (`YYYY-MM-DD`, on or after `issueDate`) defaults to
    /// `issueDate` + the project's payment terms (else the instance's, else
    /// 14 days); it is frozen onto the row and printed on the invoice.
    async fn finalize_invoice(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        issue_date: String,
        number: Option<i32>,
        due_date: Option<String>,
    ) -> Result<Invoice<A>> {
        let invoice = invoices::finalize(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            invoices::FinalizeInvoiceInput {
                issue_date,
                number,
                due_date,
            },
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Mark a finalized invoice paid in full on `paidDate` — a shortcut for
    /// `recordInvoicePayment` of its whole remaining balance — or, with
    /// `null`, remove every payment recorded against it. `CONFLICT` on a
    /// draft, when `paidDate` is given but nothing is owed, or if the
    /// invoice changed concurrently.
    async fn set_invoice_paid(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        paid_date: Option<String>,
    ) -> Result<Invoice<A>> {
        let invoice = payments::set_paid(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            paid_date.as_deref(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Record a payment received against a finalized invoice: `amountCents`
    /// (GST-inclusive, > 0, no more than the balance owing) on `date`. When
    /// it settles the balance the invoice becomes PAID, dated by the latest
    /// payment. `CONFLICT` on a draft, an already-settled invoice, or a
    /// concurrent change.
    async fn record_invoice_payment(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        input: RecordPaymentInput,
    ) -> Result<Invoice<A>> {
        let invoice = payments::record(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Remove one recorded payment (a mistake, a bounced transfer). The
    /// invoice goes back to UNPAID if that leaves anything owing.
    /// `NOT_FOUND` for a payment id not on this invoice.
    async fn delete_invoice_payment(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        payment_id: ID,
    ) -> Result<Invoice<A>> {
        let invoice = payments::delete(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            payment_id.as_str(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// **Sends email.** Mail a finalized invoice to the client with its PDF
    /// attached: to `input.to` (default: the project's client email) and
    /// `input.cc`, at most 10 in total, with an optional covering
    /// `message`. Sent from the system sender under the business name, with
    /// `Reply-To` the business email — see `finance::send`. Sending is
    /// this mutation's whole point, so a send failure fails it (nothing is
    /// recorded); on success `sentAt`/`sentTo` are updated. Can be sent
    /// again (a reminder). `CONFLICT` on a draft.
    async fn send_invoice(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        #[graphql(default)] input: SendDocumentInput,
    ) -> Result<Invoice<A>> {
        let invoice = documents::send_invoice(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Invoice::new(invoice))
    }

    /// Download an invoice's PDF: a presigned URL with
    /// `Content-Disposition: attachment; filename="Invoice-{displayNumber}.pdf"`
    /// (`storage::Handler::presign_get_download`, filename sanitised there).
    ///
    /// A draft gets `Invoice-DRAFT.pdf` instead: its live content (what the
    /// preview shows), rendered with "DRAFT" stamped across every page
    /// (`finance::pdf::render_draft_invoice_pdf`) so a copy forwarded to a
    /// client can't pass for an issued invoice. It's rendered afresh on
    /// every call — a draft keeps changing — and stored under
    /// `invoice-drafts/`, which the bucket expires after a day; nothing is
    /// written to the invoice row.
    ///
    /// This is a mutation, not a query, because the *first* call for a
    /// given invoice writes: it renders the frozen `snapshot` (the only input
    /// `finance::pdf::render_invoice_pdf` reads), stores it, and caches the
    /// key on the row (`db::Handler::set_invoice_pdf_key`). Every later call
    /// presigns the cached key. Rendering is deterministic from the snapshot,
    /// so two callers racing the first render each store a correct PDF of
    /// the same invoice — see `finance::pdf`'s doc comment.
    async fn download_invoice_pdf(&self, ctx: &Context<'_>, invoice_id: ID) -> Result<String> {
        documents::download_invoice_pdf(&*self.app, actor(ctx), invoice_id.as_str()).await
    }

    /// The tax-year workbook for a sole trader's accountant: one financial
    /// year (`financialYear` is the year it starts in — `2025` is 1 July
    /// 2025 – 30 June 2026) as an `.xlsx` — a Summary by the lines of the
    /// ATO's Business and professional items schedule, then the sales,
    /// payments, credit notes, debtors, expenses, assets and vehicle km
    /// behind it (`finance::tax_year`, `finance::workbook`). `basis`
    /// (default `CASH`) decides how income is counted. Returns a presigned
    /// download URL.
    ///
    /// Member; a support instance is rejected. Never filtered by brand —
    /// one ABN, one return; rows carry a brand column instead when the
    /// instance has more than one. A mutation, like `downloadInvoicePdf`,
    /// because it writes: the file is rendered afresh on every call and
    /// stored under `exports/`, which the bucket expires after a day.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn download_tax_workbook(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        financial_year: i32,
        #[graphql(default_with = "ReportBasisType::Cash")] basis: ReportBasisType,
    ) -> Result<String> {
        reports::tax_workbook(
            &*self.app,
            actor(ctx),
            instance_id.as_str(),
            financial_year,
            basis.into(),
        )
        .await
    }

    /// **Irreversible.** Issue a credit note (an adjustment note, when the
    /// invoice was a tax invoice) against a finalized invoice: numbered from
    /// its own `CN-` sequence, frozen at once, and never editable or
    /// deletable — the correction for a finalized invoice, which itself can
    /// never change. `input.lines` are GST-exclusive amounts to credit;
    /// omit them to credit the whole invoice (only while nothing has been
    /// credited against it). The credit note's total (with GST, at the
    /// invoice's own GST registration) can't exceed what's left
    /// uncredited. The invoice's balance drops by that total, and if that
    /// settles it, it becomes PAID as of the credit note's date. Any member;
    /// sends no email (see `sendCreditNote`). `CONFLICT` on a draft or a
    /// concurrent change.
    async fn issue_credit_note(
        &self,
        ctx: &Context<'_>,
        invoice_id: ID,
        input: CreditNoteInput,
    ) -> Result<CreditNote<A>> {
        let note = credit_notes::issue(
            &*self.app,
            actor(ctx).writer()?,
            invoice_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(CreditNote::new(note))
    }

    /// Download a credit note's PDF — `downloadInvoicePdf`'s twin: rendered
    /// from the frozen snapshot on first call, cached after.
    async fn download_credit_note_pdf(
        &self,
        ctx: &Context<'_>,
        credit_note_id: ID,
    ) -> Result<String> {
        documents::download_credit_note_pdf(&*self.app, actor(ctx), credit_note_id.as_str()).await
    }

    /// **Sends email.** `sendInvoice` for a credit note: mails it with its
    /// PDF to `input.to` (default: the project's client email) and `cc`.
    async fn send_credit_note(
        &self,
        ctx: &Context<'_>,
        credit_note_id: ID,
        #[graphql(default)] input: SendDocumentInput,
    ) -> Result<CreditNote<A>> {
        let note = documents::send_credit_note(
            &*self.app,
            actor(ctx).writer()?,
            credit_note_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(CreditNote::new(note))
    }

    /// Re-bill an expense to its project's client: create an UNBILLED
    /// billable item for its cost (what was paid less the GST claimed back
    /// — `db::Expense::cost_cents`; the full amount for a business not
    /// registered for GST) plus `markupPercent`
    /// (default 0, at most 1000, 2 dp), dated like the expense, linked to it
    /// so it can't be billed twice. `description` defaults to the
    /// expense's category and supplier. `gstFree` (default `false`) marks
    /// the new line GST-free. Refused for an expense with no project, on an
    /// archived project, or already re-billed (`CONFLICT`). Deleting the
    /// item frees the expense to be re-billed again.
    async fn rebill_expense(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        markup_percent: Option<String>,
        description: Option<String>,
        #[graphql(default)] gst_free: bool,
    ) -> Result<BillableItem<A>> {
        let row = expenses::rebill(
            &*self.app,
            actor(ctx).writer()?,
            expense_id.as_str(),
            expenses::RebillInput {
                markup_percent,
                description,
                gst_free,
            },
        )
        .await?;
        Ok(BillableItem::new(row))
    }

    /// Mint a presigned PUT for an expense's receipt, at
    /// `receipts/{instanceId}/{expenseId}/{random}/{filename}`. Upload the
    /// file there, then call `attachExpenseReceipt` with the returned key.
    async fn create_expense_receipt_upload(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        filename: String,
        content_type: String,
    ) -> Result<AttachmentUpload> {
        let upload = expenses::create_receipt_upload(
            &*self.app,
            actor(ctx).writer()?,
            expense_id.as_str(),
            &filename,
            &content_type,
        )
        .await?;
        Ok(AttachmentUpload {
            key: upload.key,
            upload_url: upload.upload_url,
        })
    }

    /// Attach an uploaded receipt (a key from `createExpenseReceiptUpload`
    /// for this same expense) to the expense, after any earlier ones (at most
    /// `db::MAX_EXPENSE_RECEIPTS`). Refused for a key belonging to another
    /// expense, a file that wasn't uploaded, one over 20 MB, or one already
    /// attached.
    async fn attach_expense_receipt(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        key: String,
        content_type: String,
    ) -> Result<Expense<A>> {
        let row = expenses::attach_receipt(
            &*self.app,
            actor(ctx).writer()?,
            expense_id.as_str(),
            key,
            &content_type,
        )
        .await?;
        Ok(Expense::new(row))
    }

    /// Detach one of an expense's receipts. The file stays in storage, like
    /// every receipt: it may back a tax claim.
    async fn remove_expense_receipt(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        receipt_id: ID,
    ) -> Result<Expense<A>> {
        let row = expenses::remove_receipt(
            &*self.app,
            actor(ctx).writer()?,
            expense_id.as_str(),
            receipt_id.as_str(),
        )
        .await?;
        Ok(Expense::new(row))
    }

    /// A presigned download URL for one of an expense's receipts.
    /// `NOT_FOUND` when it has no such receipt.
    async fn download_expense_receipt(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        receipt_id: ID,
    ) -> Result<String> {
        expenses::download_receipt(
            &*self.app,
            actor(ctx),
            expense_id.as_str(),
            receipt_id.as_str(),
        )
        .await
    }

    /// Owner-or-superuser: set the next invoice number to be assigned by
    /// `finalizeInvoice` (`db::Handler::set_last_invoice_number` writes
    /// `next - 1` to the counter). Forward-only — `CONFLICT` if `next`
    /// would move the counter backward. `next` must be at least 1.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn set_next_invoice_number(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        next: i32,
    ) -> Result<Instance<A>> {
        let row = settings::set_next_invoice_number(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            next,
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Owner-or-superuser: the credit-note counterpart of
    /// `setNextInvoiceNumber` — forward-only, `next` at least 1.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn set_next_credit_note_number(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        next: i32,
    ) -> Result<Instance<A>> {
        let row = settings::set_next_credit_note_number(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            next,
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Owner-or-superuser: how invoice and credit-note numbers print — a
    /// prefix for each (≤ 12 characters of letters, digits, spaces and
    /// `. _ -`; the invoice prefix may be blank, the credit-note one may
    /// not, so the two sequences can't be confused) and a zero-padding
    /// width (`1..=8`). Applies to documents issued from now on: each
    /// document's number is frozen as it was printed.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn set_number_format(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        invoice_prefix: String,
        credit_note_prefix: String,
        padding: i32,
    ) -> Result<Instance<A>> {
        let row = settings::set_number_format(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            settings::NumberFormatInput {
                invoice_prefix,
                credit_note_prefix,
                padding,
            },
        )
        .await?;
        Ok(Instance::new(row))
    }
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
        use webauthn_rs::prelude::Passkey;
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

    #[test]
    fn sha256_hex_is_stable_and_matches_length() {
        let h = sha256_hex("123456");
        assert_eq!(h, sha256_hex("123456"));
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(h, sha256_hex("654321"));
    }
}
