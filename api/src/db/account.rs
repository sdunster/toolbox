//! Accounts, shared by every product: instances, memberships, users, and what
//! signs them in (login codes, session tokens, OAuth grants, passkeys and the
//! short-lived state behind them).
//!
//! The [`Instance`] row also carries a few settings that belong to one product
//! (finance settings, brands, household events, broadcast senders). Their types
//! and the setters that write only them live with that product;
//! [`AccountStore::update_instance`] writes the rest.

use super::{
    Brand, BroadcastSender, DEFAULT_PAYMENT_TERMS_DAYS, Error, Handler, HasID, HouseholdEvent,
    NumberFormat, Result,
};
use std::future::Future;

/// A `user` row — the only durable identity Toolbox has. Membership (which
/// instances they belong to, in what role) is step 4's table; nothing here names
/// an instance.
#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub id: String,
    pub email: String,
    pub name: String,
    pub enabled: bool,
    pub created_at: u64,
    /// Absent until the user's first authenticated request. Touched at most once
    /// per minute (see `auth::fetch_update_user_auth_info`) to bound write volume.
    pub access_time: Option<u64>,
    /// Grants admin access to every instance's settings/membership/inbound
    /// addresses via the `Superuser`/`InstanceOwnerOrSuperuser` GraphQL guards —
    /// and, per the house rule in `CLAUDE.md`, **nothing else**: a superuser does
    /// not pass `Member`/`InstanceOwner` and has no implicit ticket access.
    /// Same omit-optional-attributes convention as `Instance::deleted`: only
    /// ever written as `true`; absent means `false`. Grantable only via
    /// `bin/cli.rs`'s `user set-superuser` — no GraphQL mutation constructs
    /// [`UserUpdateShape::SetSuperuser`].
    pub superuser: bool,
}

impl HasID for User {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `user`, seslogin's convention (an enum of named shapes
/// rather than a struct of `Option<T>` fields) — each variant is exactly the
/// attributes one call site needs to touch, so a caller cannot accidentally
/// clobber a field it never meant to change.
#[derive(Clone, Debug, PartialEq)]
pub enum UserUpdateShape<'a> {
    Fields {
        name: &'a str,
        enabled: bool,
    },
    /// Throttled touch of `access_time` on a successful authenticated request;
    /// see [`crate::auth`].
    AccessTime,
    /// Grant (`true`) or revoke (`false`) superuser. `true` SETs the
    /// `superuser` attribute; `false` REMOVEs it — never written as
    /// `Bool(false)`, per the omit-optional-attributes house rule.
    /// **CLI-only**: `bin/cli.rs`'s `user set-superuser` is the only caller
    /// that constructs this — no GraphQL mutation may (see
    /// [`User::superuser`]'s doc comment).
    SetSuperuser(bool),
    /// Change a user's email. The taken-address pre-check (mirroring
    /// [`AccountStore::create_user`]'s caller-side check) is the caller's job —
    /// this variant does not re-check, the same division of labour as
    /// `create_instance`'s slug check.
    SetEmail {
        email: &'a str,
    },
}

/// A pending email login code. Hash key is `email` itself (see `SCHEMA.md`) — at
/// most one outstanding code per address, which is also what makes the 30s
/// resend rate limit a single-row read.
#[derive(Clone, Debug, PartialEq)]
pub struct LoginCode {
    pub email: String,
    pub code_hash: String,
    pub expires_at: u64,
    pub attempts: u64,
    pub last_sent_at: u64,
}

/// A `mtu_{id}.{secret}` session token. Only `token_hash` (sha256 of the full
/// token string) is ever stored — the token itself exists only at issuance, as
/// the string returned by `auth::issue_user_token`. Like [`ApiToken`](super::ApiToken), `id` is
/// embedded in the token, so [`crate::db::AccountStore::get_user_token`] is always a
/// strongly consistent `GetItem` by id, never a GSI lookup.
#[derive(Clone, Debug, PartialEq)]
pub struct UserToken {
    pub id: String,
    pub token_hash: String,
    pub user_id: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub last_used_at: Option<u64>,
}

impl HasID for UserToken {
    fn id(&self) -> &str {
        &self.id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserTokenUpdateShape {
    TouchLastUsed,
}

/// One authorized OAuth client for a user (the MCP interface). Holds both the
/// current access and refresh token hashes — a grant is the unit of revocation, so
/// rotating either token rewrites the same row rather than creating a new one.
/// `expires_at` is the absolute cap (also the DynamoDB TTL attribute):
/// `refresh_expires_at` slides forward on every rotation but never past it.
#[derive(Clone, Debug, PartialEq)]
pub struct OAuthGrant {
    pub id: String,
    pub user_id: String,
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    /// The audience (RFC 8707 `resource`) this grant's tokens are bound to, e.g.
    /// `<base>/mcp`. Checked on every use so a token minted for one audience can't
    /// authenticate against another.
    pub resource: String,
    pub scope: String,
    pub access_token_hash: String,
    pub access_expires_at: u64,
    pub refresh_token_hash: String,
    pub refresh_expires_at: u64,
    pub expires_at: u64,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
    /// The only instances this connection may reach, chosen on the consent
    /// screen. `None` (the attribute absent) is every instance the user
    /// belongs to, now and later; never stored empty. See
    /// [`crate::oauth::limit_auth_info`].
    pub instance_ids: Option<Vec<String>>,
    /// Chosen on the consent screen: the connection can look but not change
    /// anything. Only ever written `true`; absent means read and write.
    pub read_only: bool,
}

impl HasID for OAuthGrant {
    fn id(&self) -> &str {
        &self.id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OAuthGrantUpdateShape {
    /// Refresh-token rotation: replace both secrets, sliding `refresh_expires_at`
    /// forward (capped by the grant's `expires_at` — enforced by the caller in
    /// `oauth.rs`, not here). Compare-and-swap on `expected_refresh_token_hash`, so
    /// of two concurrent refreshes with the same token only one wins; the loser gets
    /// [`Error::NotFound`], the same as a missing grant.
    Rotate {
        expected_refresh_token_hash: String,
        access_token_hash: String,
        access_expires_at: u64,
        refresh_token_hash: String,
        refresh_expires_at: u64,
    },
    TouchLastUsed,
    /// Replace the grant's limits (the user editing them from Settings).
    /// Full replace: `None` removes `instance_ids` (every instance) and
    /// `false` removes `read_only`, never writing an explicit null/false.
    /// Tokens are untouched: limits are read from the row on every verify.
    SetLimits {
        instance_ids: Option<Vec<String>>,
        read_only: bool,
    },
}

/// A registered WebAuthn/passkey credential. `passkey_json` is the serialized
/// `webauthn_rs::prelude::Passkey` — opaque to everything except the
/// `webauthn-rs` crate, and the thing the serialized-fixture regression test in
/// `account::service::passkeys` exists to protect.
#[derive(Clone, Debug, PartialEq)]
pub struct WebauthnCredential {
    /// Credential ID (base64url), also the DynamoDB hash key.
    pub id: String,
    pub user_id: String,
    /// User-supplied label, shown in the settings page.
    pub name: String,
    pub passkey_json: String,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
}

impl HasID for WebauthnCredential {
    fn id(&self) -> &str {
        &self.id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebauthnCredentialUpdate {
    Rename(String),
    /// Always written on a successful login, even when the signature counter
    /// itself did not advance — see the doc comment at the `finish_passkey_login`
    /// call site for why gating this on `needs_update()` would leave
    /// `last_used_at` perpetually unset for most synced passkeys.
    TouchLastUsed {
        passkey_json: String,
    },
}

/// `instance.kind`: which of Toolbox's two separate functions an
/// instance is for. Set at creation (`create_instance`), **immutable after
/// creation** — `updateInstance`/`InstanceUpdateShape` has no way to change
/// it, and there is no CLI command that does either. Per the
/// omit-optional-attributes house rule, `kind` is written to the row only
/// when it isn't `Support`; an absent attribute means `Support`, so every instance
/// created before finance existed needs no migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceKind {
    Support,
    Finance,
    /// A family's personal finances: accounts, imported bank transactions
    /// and their enrichment — see CLAUDE.md's "Household" entry.
    Household,
}

impl InstanceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Support => "support",
            Self::Finance => "finance",
            Self::Household => "household",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "support" => Some(Self::Support),
            "finance" => Some(Self::Finance),
            "household" => Some(Self::Household),
            _ => None,
        }
    }
}

/// An `instance` row — a tenant organisation. Owns zero or more
/// [`InboundAddress`](super::InboundAddress)es and has zero or more [`Membership`]s.
#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub slug: String,
    /// Immutable after creation — see [`InstanceKind`]'s doc comment.
    pub kind: InstanceKind,
    /// Opt-in, default `false`. Gates whether the instance appears in
    /// `publicInstances` and whether `requestSubmitCode` will issue a code for
    /// it. Per the omit-optional-attributes house rule, only ever written as
    /// `true`; `false` is the absence of the attribute. Support-only in
    /// practice (a finance instance is rejected by
    /// [`require_instance_kind`] everywhere this would matter), but the
    /// attribute itself is not kind-gated at the storage layer.
    pub public_submission_enabled: bool,
    pub from_name: String,
    pub signature: String,
    pub created_at: u64,
    /// Soft-delete marker. Same omit convention as
    /// `public_submission_enabled`: present (and `true`) means deleted, absent
    /// means active.
    pub deleted: bool,
    // ── Finance settings (finance instances only; see CLAUDE.md's
    // "Finance" house rule) — every field here is optional and follows the
    // omit-optional-attributes convention. A support instance never has any
    // of these set; nothing enforces that at the storage layer, but every
    // write path that could set them (`updateFinanceSettings`) rejects a
    // support instance first via `require_instance_kind`.
    pub business_name: Option<String>,
    pub business_abn: Option<String>,
    pub business_address: Option<String>,
    pub business_phone: Option<String>,
    pub business_email: Option<String>,
    pub payment_details: Option<String>,
    /// Only ever written `true`; absent (`false`) is the default — an
    /// instance starts not registered for GST. See CLAUDE.md.
    pub gst_registered: bool,
    /// Absent means `"AUD"` — see [`AccountStore::update_instance`]'s
    /// `SetFinanceSettings` doc comment and `validate_currency_code`.
    pub currency: Option<String>,
    /// Days after the issue date an invoice falls due, unless its project
    /// overrides it. Absent means [`DEFAULT_PAYMENT_TERMS_DAYS`] — see
    /// [`Instance::payment_terms_days_or_default`].
    pub payment_terms_days: Option<u32>,
    /// Saved broadcast senders (support instances only) — see
    /// [`BroadcastSender`]. Stored as one JSON string attribute
    /// (`broadcast_senders`), absent when empty.
    pub broadcast_senders: Vec<BroadcastSender>,
    /// Extra brands (finance instances only) — see [`Brand`]. Stored as one
    /// JSON string attribute (`brands`), absent when empty. The instance's
    /// own finance settings are the default brand and are not in here.
    pub brands: Vec<Brand>,
    /// The one-offs transactions can belong to (household instances only) —
    /// see [`HouseholdEvent`]. Stored as one JSON string attribute
    /// (`household_events`), absent when empty.
    pub household_events: Vec<HouseholdEvent>,
    /// How invoice and credit-note numbers print (finance instances only).
    pub number_format: NumberFormat,
}

impl Instance {
    /// This instance's currency code, defaulting to `"AUD"` when unset — the
    /// one place that default is decided, shared by the GraphQL resolver and
    /// anything else (the finance snapshot builder, in a later PR) that
    /// needs the effective code rather than the raw optional attribute.
    pub fn currency_or_default(&self) -> &str {
        self.currency.as_deref().unwrap_or("AUD")
    }

    /// This instance's default payment terms, in days — the one place the
    /// [`DEFAULT_PAYMENT_TERMS_DAYS`] fallback is applied.
    pub fn payment_terms_days_or_default(&self) -> u32 {
        self.payment_terms_days
            .unwrap_or(DEFAULT_PAYMENT_TERMS_DAYS)
    }
}

impl HasID for Instance {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `instance`. `Fields` never touches `deleted` (soft-delete
/// is its own variant, since it's a presence-marker attribute per the house
/// rule, not a plain field overwrite) or `kind` (immutable after creation —
/// see [`InstanceKind`]'s doc comment).
#[derive(Clone, Debug, PartialEq)]
pub enum InstanceUpdateShape<'a> {
    Fields {
        name: &'a str,
        from_name: &'a str,
        signature: &'a str,
        public_submission_enabled: bool,
    },
    /// Soft-delete (`true`) or restore (`false`) an instance. `true` sets the
    /// `deleted` attribute; `false` removes it — never written as `Bool(false)`,
    /// per the omit-optional-attributes house rule.
    SetDeleted(bool),
    /// Full-replace of every finance-settings attribute —
    /// `updateFinanceSettings`'s write path. Each `Option<&str>` field is
    /// `Some` to `SET` (after the caller has trimmed and length-checked it)
    /// or `None` to `REMOVE` — the caller (`finance::service::settings::update`)
    /// turns an empty/blank input string into `None` before this is built, so
    /// this variant itself does no trimming. `gst_registered` is the one
    /// plain `bool`: `true` `SET`s the attribute, `false` `REMOVE`s it, per
    /// the omit-optional-attributes house rule (it is only ever written
    /// `true`). Never touches `kind`, `name`, or any other non-finance
    /// field.
    SetFinanceSettings {
        business_name: Option<&'a str>,
        business_abn: Option<&'a str>,
        business_address: Option<&'a str>,
        business_phone: Option<&'a str>,
        business_email: Option<&'a str>,
        payment_details: Option<&'a str>,
        gst_registered: bool,
        currency: Option<&'a str>,
        /// `None` `REMOVE`s it (back to [`DEFAULT_PAYMENT_TERMS_DAYS`]).
        payment_terms_days: Option<u32>,
    },
    /// `setNumberFormat`'s write: full replace of [`NumberFormat`]'s three
    /// attributes, each `SET` when `Some` and `REMOVE`d when `None` (its
    /// default). The caller maps a default value to `None`.
    SetNumberFormat(&'a NumberFormat),
}

/// Reject an instance whose `kind` isn't the one an operation requires — the
/// one place both directions of the kind-isolation house rule (CLAUDE.md) are
/// checked, so a support-only mutation and a finance-only one can't
/// independently drift on the wording or the check itself.
///
/// Callers that need "not found" semantics (a support-only operation reached
/// with a finance instance id, treated identically to a missing/deleted
/// instance — `addInboundAddress`, `createApiToken`, `submitTicket`/
/// `submitVerifiedTicket`, the requester submit-code flow) fold the kind
/// check into their own `.filter(...)`/`ok_or_else` chain (comparing
/// `instance.kind` directly) rather than calling this and mapping its error;
/// this function is for the other direction — a finance-only operation
/// (projects, `updateFinanceSettings`) rejecting a support instance with a
/// plain validation-style error.
pub fn require_instance_kind(
    instance: &Instance,
    expected: InstanceKind,
) -> std::result::Result<(), String> {
    if instance.kind != expected {
        return Err(format!(
            "instance {} has kind {:?}, expected kind {:?}",
            instance.id,
            instance.kind.as_str(),
            expected.as_str()
        ));
    }
    Ok(())
}

/// `membership.role`: what a user may do in an instance. `Owner` implies every
/// `Agent` permission plus instance settings (inbound addresses, membership).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MembershipRole {
    Owner,
    Agent,
}

impl MembershipRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "owner" => Some(Self::Owner),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// A `membership` row: one user's role in one instance.
#[derive(Clone, Debug, PartialEq)]
pub struct Membership {
    pub id: String,
    pub user_id: String,
    pub instance_id: String,
    pub role: MembershipRole,
    /// This member's staff-notification preferences for this instance — see
    /// [`NotificationSettings`]'s doc comment.
    pub notification_settings: NotificationSettings,
}

impl HasID for Membership {
    fn id(&self) -> &str {
        &self.id
    }
}

/// One member's staff-email-notification preferences for one instance —
/// whether `crate::staff_notify` mails them about a given kind of ticket
/// activity. Each field is stored as an *optional* Bool on the `membership`
/// row (see [`NotificationSettingsPatch`]) — per the omit-optional-attributes
/// house rule, an absent attribute means "use the default", not `false`, so
/// this type's [`Default`] impl is the single source of truth for what those
/// defaults are; `crate::dynamodb`'s hydration and this impl must never
/// disagree. Removing and re-adding a membership drops the row (and with it
/// every attribute here), so a re-added member always starts back at these
/// defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationSettings {
    /// A new ticket is opened in this instance (inbound email or the public
    /// submission form).
    pub new_ticket: bool,
    /// Someone else assigns a ticket to this member.
    pub assigned_to_me: bool,
    /// A ticket assigned to this member receives an "update" (a customer
    /// message, an agent reply, an internal note, or a close/reopen) —
    /// including being unassigned from/reassigned away from this member,
    /// which reuses this same setting (see `crate::staff_notify`'s doc
    /// comment on why assignment changes are covered by *this* setting, not
    /// `assigned_to_me`, for the outgoing member's side of the change).
    pub assigned_to_me_updated: bool,
    /// A ticket with no assignee receives an update.
    pub unassigned_updated: bool,
    /// A ticket assigned to someone else receives an update. Off by default —
    /// unlike the other four, opting into every other agent's ticket traffic
    /// is noisy enough that it should be a deliberate choice.
    pub assigned_to_others_updated: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            new_ticket: true,
            assigned_to_me: true,
            assigned_to_me_updated: true,
            unassigned_updated: true,
            assigned_to_others_updated: false,
        }
    }
}

/// A patch to a subset of [`NotificationSettings`]' fields —
/// `updateNotificationSettings`'s argument shape and
/// [`AccountStore::update_membership_notification_settings`]'s input. `None`
/// means "leave this field alone"; `Some(v)` always writes an explicit
/// `true`/`false` (never a `REMOVE` back to the default — there is no GraphQL
/// path back to "unset", only removing the membership itself resets to
/// defaults, per [`NotificationSettings`]'s doc comment).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotificationSettingsPatch {
    pub new_ticket: Option<bool>,
    pub assigned_to_me: Option<bool>,
    pub assigned_to_me_updated: Option<bool>,
    pub unassigned_updated: Option<bool>,
    pub assigned_to_others_updated: Option<bool>,
}

impl NotificationSettingsPatch {
    /// True when every field is `None` — the caller sent an update with
    /// nothing to change. [`crate::dynamodb::Handler::update_membership_notification_settings`]
    /// treats this as a no-op rather than sending DynamoDB an `UpdateItem`
    /// with an empty `SET` clause.
    pub fn is_empty(&self) -> bool {
        self.new_ticket.is_none()
            && self.assigned_to_me.is_none()
            && self.assigned_to_me_updated.is_none()
            && self.unassigned_updated.is_none()
            && self.assigned_to_others_updated.is_none()
    }

    /// Merge this patch onto `current`, returning the resulting settings —
    /// used to build the response `MembershipInfo` a mutation returns
    /// without a second read of the row it just wrote.
    pub fn merged_onto(&self, current: NotificationSettings) -> NotificationSettings {
        NotificationSettings {
            new_ticket: self.new_ticket.unwrap_or(current.new_ticket),
            assigned_to_me: self.assigned_to_me.unwrap_or(current.assigned_to_me),
            assigned_to_me_updated: self
                .assigned_to_me_updated
                .unwrap_or(current.assigned_to_me_updated),
            unassigned_updated: self
                .unassigned_updated
                .unwrap_or(current.unassigned_updated),
            assigned_to_others_updated: self
                .assigned_to_others_updated
                .unwrap_or(current.assigned_to_others_updated),
        }
    }
}

/// A row in the generic, TTL'd `ephemeral_state` table: a `kind`-namespaced
/// key/value capability store. Backs WebAuthn challenge state (`kind` "reg" /
/// "auth") in this step, and will back the requester submit-token flow's
/// capability token (`kind` "submit_token") in step 4 — the whole reason this is
/// written generically rather than as a WebAuthn-specific table. `payload` is
/// opaque JSON whose shape depends on `kind`.
#[derive(Clone, Debug, PartialEq)]
pub struct EphemeralState {
    pub id: String,
    pub kind: String,
    pub payload: String,
    pub expires_at: u64,
}

/// A WebAuthn registration/login challenge, as a typed view over an
/// `ephemeral_state` row (`kind` "reg" or "auth"). Not a separate table — see
/// [`AccountStore::put_webauthn_state`]'s doc comment for how `user_id` and
/// `state_json` fold into that row's opaque `payload`.
#[derive(Clone, Debug, PartialEq)]
pub struct WebauthnState {
    pub id: String,
    pub kind: String,
    /// Set for registration challenges (so `finishPasskeyRegistration` can check
    /// the challenge belongs to the caller); absent for login challenges, which
    /// are usernameless by design.
    pub user_id: Option<String>,
    /// JSON-serialized `PasskeyRegistration` or `DiscoverableAuthentication`.
    pub state_json: String,
    pub expires_at: u64,
}

/// Resolve an `--instance` argument, which may be a slug or an id, to the
/// instance's **id**.
///
/// Every row that references an instance stores its id. Taking the argument at
/// face value silently writes the slug into `instance_id` instead, which does
/// not fail anywhere: the row is created, the CLI prints it back, and nothing
/// reads it until a resolver tries to load the instance by that id and finds
/// nothing. The visible symptom is an empty instance switcher for a user whose
/// membership plainly exists — a long way from the cause.
///
/// Slug is tried first because that is what an operator types. An argument that
/// matches no slug is treated as an id and checked, so a typo is rejected here
/// rather than persisted.
pub async fn resolve_instance_id(db: &impl Handler, slug_or_id: &str) -> Result<String> {
    if let Some(id) = db.get_instance_id_by_slug(slug_or_id).await? {
        return Ok(id);
    }
    let found = db.get_instances(&[slug_or_id]).await?;
    if found.into_iter().next().flatten().is_some() {
        return Ok(slug_or_id.to_string());
    }
    Err(Error::NotFound(format!(
        "no instance with slug or id {slug_or_id:?}"
    )))
}

/// Addresses under `/app/` that are the web app's own (`APP_OWN` in
/// `web/src/app/appLocation.ts`): an instance with one as its slug couldn't be
/// opened there.
const RESERVED_SLUGS: [&str; 3] = ["settings", "admin", "oauth"];

/// Validate a new instance's slug: lowercase ASCII letters,
/// digits and hyphens only, non-empty, no leading/trailing hyphen, capped at
/// a sane length (DNS-label-sized, since a slug also has to look reasonable
/// in a URL path segment and in a `[#{slug}-{number}]` subject tag), and not
/// one of [`RESERVED_SLUGS`]. Only for creating one: a row that already has such
/// a slug still loads.
///
/// Whether the slug is already *taken* is a
/// separate, deliberately racy pre-check (`get_instance_id_by_slug`; see
/// [`AccountStore::create_instance`]'s doc comment for why). Shared by
/// `bin/cli.rs`'s `instance create` and the `createInstance` GraphQL
/// mutation so the two can never disagree about what counts as a valid
/// slug — the CLI had no format check before this function existed, so this
/// also tightens what `instance create` itself accepts.
pub fn validate_slug(slug: &str) -> std::result::Result<(), String> {
    const MAX_LEN: usize = 63;
    if slug.is_empty() {
        return Err("slug cannot be empty".to_string());
    }
    if slug.len() > MAX_LEN {
        return Err(format!("slug cannot be longer than {MAX_LEN} characters"));
    }
    if !slug
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err("slug may only contain lowercase letters, digits, and hyphens".to_string());
    }
    if slug.starts_with('-') || slug.ends_with('-') {
        return Err("slug cannot start or end with a hyphen".to_string());
    }
    if RESERVED_SLUGS.contains(&slug) {
        return Err(format!(
            "slug {slug:?} is reserved: the web app uses that address itself"
        ));
    }
    Ok(())
}

/// Trim, lowercase, and shape-check a user's email address (exactly one `@`,
/// non-empty local and domain parts). The one normalizer for every entry point
/// that writes or looks up a `user.email` or a `login_code` key — run it once at
/// the boundary and use the result for every read and write after, which is
/// what makes user-email matching case-insensitive. See `SCHEMA.md`'s `user`
/// table for the invariant. Kept separate from
/// [`crate::recipients::normalize_ticket_email`] so either can change without
/// the other following.
pub fn normalize_user_email(raw: &str) -> std::result::Result<String, String> {
    let email = raw.trim().to_lowercase();
    let Some((local, domain)) = email.split_once('@') else {
        return Err(format!(
            "{raw:?} is not a valid email address (missing '@')"
        ));
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err(format!("{raw:?} is not a valid email address"));
    }
    Ok(email)
}

/// Storage for [accounts](self), shared by every product.
pub trait AccountStore: Sync {
    // ── instance ──────────────────────────────────────────────────────────
    fn get_instances<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Instance>>>> + Send;
    /// Resolve a slug to its instance id via `slug-index`, collapsed through
    /// [`at_most_one`](super::at_most_one). Slug uniqueness is enforced at the application layer
    /// (DynamoDB only enforces uniqueness on the primary key) — see
    /// [`AccountStore::create_instance`]'s doc comment and `SCHEMA.md`'s known-issues
    /// register for the race this leaves open.
    fn get_instance_id_by_slug(
        &self,
        slug: &str,
    ) -> impl Future<Output = Result<Option<String>>> + Send;
    /// Create an instance. Callers (the GraphQL layer, the CLI) are expected to
    /// call [`AccountStore::get_instance_id_by_slug`] first and reject a taken slug
    /// before calling this — this method itself does not re-check, so a
    /// concurrent pair of callers that both pass that pre-check can still both
    /// succeed here, leaving two instances that share a slug. That race is
    /// documented (not fixed) in `SCHEMA.md`'s known-issues register: instance
    /// creation is a rare, operator/admin-driven action (CLI bootstrap, or
    /// the superuser-only `createInstance` GraphQL mutation), not a
    /// high-concurrency user-facing path, so the explicit pre-check plus a
    /// documented race was chosen over a deterministic-id-from-slug scheme
    /// (which would break if a slug is ever renamed, since `id` is the stable
    /// foreign key every other table references).
    fn create_instance(
        &self,
        name: &str,
        slug: &str,
        from_name: &str,
        signature: &str,
        public_submission_enabled: bool,
        kind: InstanceKind,
    ) -> impl Future<Output = Result<Instance>> + Send;
    fn update_instance(
        &self,
        id: &str,
        change: InstanceUpdateShape<'_>,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Every instance, active and deleted alike (callers filter as needed) — a
    /// base-table scan, not a query. Fine at this table's scale: instances are
    /// tenant organisations, created by an operator via the CLI, not a
    /// high-cardinality user-generated table.
    fn list_instances(&self) -> impl Future<Output = Result<Vec<Instance>>> + Send;

    // ── membership ────────────────────────────────────────────────────────
    fn create_membership(
        &self,
        user_id: &str,
        instance_id: &str,
        role: MembershipRole,
    ) -> impl Future<Output = Result<Membership>> + Send;
    fn delete_membership(&self, id: &str) -> impl Future<Output = Result<()>> + Send;
    /// Change an existing membership's role in place. Added for the
    /// superuser-only `setMemberRole` GraphQL mutation, which needs to
    /// change a role without disturbing the membership's `id` (a
    /// delete-then-recreate would work too, but churns the row's identity
    /// for no reason and briefly leaves the user with no membership row at
    /// all if the create half failed).
    fn update_membership_role(
        &self,
        id: &str,
        role: MembershipRole,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Apply a [`NotificationSettingsPatch`] to a membership row —
    /// `updateNotificationSettings`'s write path. Only the fields the patch
    /// sets are touched (`SET`, never `REMOVE`); an empty patch
    /// (`NotificationSettingsPatch::is_empty`) is a no-op that sends no
    /// `UpdateItem` at all, matching the house rule against a call with an
    /// empty update expression.
    fn update_membership_notification_settings(
        &self,
        id: &str,
        patch: &NotificationSettingsPatch,
    ) -> impl Future<Output = Result<()>> + Send;
    fn list_memberships_by_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<Membership>>> + Send;
    fn list_memberships_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<Membership>>> + Send;

    // ── user ──────────────────────────────────────────────────────────────
    fn get_users<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<User>>>> + Send;
    /// Resolve an email to its user id via `email-index`, collapsed through
    /// [`at_most_one`](super::at_most_one) — unlike seslogin's raw `Vec<String>`, callers here get a
    /// single answer directly, since every call site immediately wants "the one
    /// user with this email, if any" rather than the raw index hits.
    ///
    /// **Callers must pass an already-normalized email** ([`normalize_user_email`]
    /// — trimmed, lowercase). This method matches exactly what it's given; it
    /// does no normalization of its own, so a caller that skips
    /// `normalize_user_email` will silently fail to find a user whose email
    /// differs only in case or surrounding whitespace.
    fn get_user_id_by_email(
        &self,
        email: &str,
    ) -> impl Future<Output = Result<Option<String>>> + Send;
    fn create_user(&self, email: &str, name: &str) -> impl Future<Output = Result<User>> + Send;
    /// Every user — a base-table scan, not a query, for the same reason as
    /// [`AccountStore::list_instances`]: `user` has no listing GSI (only
    /// `email-index`, for the login path), and this table's cardinality is a
    /// handful of team members, not a user-generated table. Backs
    /// `bin/cli.rs`'s `user list`.
    fn list_users(&self) -> impl Future<Output = Result<Vec<User>>> + Send;
    fn update_user(
        &self,
        id: &str,
        change: UserUpdateShape<'_>,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── login_code ────────────────────────────────────────────────────────
    /// Store a new code for `email`, in place of any other and with no attempts
    /// made. `false`, storing nothing, when one was already sent less than
    /// `min_interval` seconds before `now`: checked by the write itself, so of
    /// several requests at once only one stores a code.
    fn put_login_code(
        &self,
        email: &str,
        code_hash: &str,
        expires_at: u64,
        now: u64,
        min_interval: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Count an attempt at `email`'s code and return the code it was made at.
    /// `None`, counting nothing, when there is no code, it has expired or it has
    /// had `max_attempts`. One conditional write, so however many attempts
    /// arrive at once, no more than `max_attempts` of them see the code.
    fn count_login_code_attempt(
        &self,
        email: &str,
        now: u64,
        max_attempts: u64,
    ) -> impl Future<Output = Result<Option<LoginCode>>> + Send;
    /// Use up `email`'s code, if it is still the one hashing to `code_hash`.
    /// `true` for exactly one caller.
    fn take_login_code(
        &self,
        email: &str,
        code_hash: &str,
    ) -> impl Future<Output = Result<bool>> + Send;

    // ── user_token ────────────────────────────────────────────────────────
    fn create_user_token(
        &self,
        id: &str,
        token_hash: &str,
        user_id: &str,
        expires_at: u64,
    ) -> impl Future<Output = Result<UserToken>> + Send;
    fn get_user_token(&self, id: &str) -> impl Future<Output = Result<Option<UserToken>>> + Send;
    fn update_user_token(
        &self,
        id: &str,
        change: UserTokenUpdateShape,
    ) -> impl Future<Output = Result<()>> + Send;
    fn delete_user_token(&self, id: &str) -> impl Future<Output = Result<()>> + Send;

    // ── oauth_grant ───────────────────────────────────────────────────────
    /// Caller supplies the id (and every other field) — unlike
    /// `create_user_token`, the id is embedded in the tokens `oauth::mint_grant`
    /// builds, so it must exist before the row does.
    fn create_oauth_grant(&self, grant: &OAuthGrant) -> impl Future<Output = Result<()>> + Send;
    /// Strongly consistent `GetItem` — a just-minted token must authenticate on
    /// its first use, and a just-revoked one must stop working immediately.
    fn get_oauth_grant(&self, id: &str) -> impl Future<Output = Result<Option<OAuthGrant>>> + Send;
    fn update_oauth_grant(
        &self,
        id: &str,
        change: OAuthGrantUpdateShape,
    ) -> impl Future<Output = Result<()>> + Send;
    fn delete_oauth_grant(&self, id: &str) -> impl Future<Output = Result<()>> + Send;
    /// Backs the "connected apps" list: every grant a user has authorized.
    fn list_oauth_grants_by_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<OAuthGrant>>> + Send;

    // ── webauthn_credential ───────────────────────────────────────────────
    fn create_webauthn_credential(
        &self,
        id: &str,
        user_id: &str,
        name: &str,
        passkey_json: &str,
    ) -> impl Future<Output = Result<WebauthnCredential>> + Send;
    fn get_webauthn_credential(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<WebauthnCredential>>> + Send;
    fn list_webauthn_credentials_by_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<WebauthnCredential>>> + Send;
    fn count_webauthn_credentials_by_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<usize>> + Send;
    fn update_webauthn_credential(
        &self,
        id: &str,
        change: WebauthnCredentialUpdate,
    ) -> impl Future<Output = Result<()>> + Send;
    fn delete_webauthn_credential(&self, id: &str) -> impl Future<Output = Result<()>> + Send;

    // ── ephemeral_state (generic) ────────────────────────────────────────────
    /// Upsert a record into the `ephemeral_state` table (overwrites any existing
    /// item with the same `id`).
    fn put_ephemeral_state(
        &self,
        id: &str,
        kind: &str,
        payload: &str,
        expires_at: u64,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_ephemeral_state(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<EphemeralState>>> + Send;
    fn delete_ephemeral_state(&self, id: &str) -> impl Future<Output = Result<()>> + Send;
    /// [`put_ephemeral_state`](Self::put_ephemeral_state), if the row's payload
    /// is still `was` (`None`: if there is no row). `false`, writing nothing,
    /// when it isn't.
    fn replace_ephemeral_state(
        &self,
        was: Option<&str>,
        id: &str,
        kind: &str,
        payload: &str,
        expires_at: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Use up a row, if its payload is still `payload`. `true` for exactly one
    /// caller.
    fn take_ephemeral_state(
        &self,
        id: &str,
        payload: &str,
    ) -> impl Future<Output = Result<bool>> + Send;

    // ── WebAuthn challenge state (a typed view over ephemeral_state) ─────────
    /// `kind` is `"reg"` or `"auth"`; `user_id` and `state_json` are folded into
    /// the `ephemeral_state` row's opaque JSON `payload` (see
    /// [`WebauthnState`]'s doc comment) rather than becoming attributes of their
    /// own — the table stays generic so step 4's requester submit token can reuse
    /// it without the schema accreting WebAuthn-specific columns.
    fn put_webauthn_state(
        &self,
        id: &str,
        kind: &str,
        user_id: Option<&str>,
        state_json: &str,
        expires_at: u64,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_webauthn_state(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<WebauthnState>>> + Send;
    fn delete_webauthn_state(&self, id: &str) -> impl Future<Output = Result<()>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_slug_accepts_a_normal_slug() {
        assert!(validate_slug("acme-support").is_ok());
        assert!(validate_slug("a1").is_ok());
    }

    #[test]
    fn validate_slug_rejects_empty() {
        assert!(validate_slug("").is_err());
    }

    #[test]
    fn validate_slug_rejects_the_apps_own_addresses() {
        for slug in ["settings", "admin", "oauth"] {
            let refusal = validate_slug(slug).unwrap_err();
            assert!(refusal.contains(slug), "{refusal}");
        }
        // A section's name is fine: the web app tells the two apart.
        for slug in ["tickets", "household", "admin-team"] {
            assert!(validate_slug(slug).is_ok(), "{slug}");
        }
    }

    #[test]
    fn validate_slug_rejects_uppercase() {
        assert!(validate_slug("Acme").is_err());
    }

    #[test]
    fn validate_slug_rejects_leading_or_trailing_hyphen() {
        assert!(validate_slug("-acme").is_err());
        assert!(validate_slug("acme-").is_err());
    }

    #[test]
    fn validate_slug_rejects_invalid_characters() {
        assert!(validate_slug("acme_support").is_err());
        assert!(validate_slug("acme.support").is_err());
        assert!(validate_slug("acme support").is_err());
    }

    #[test]
    fn validate_slug_rejects_too_long() {
        let slug = "a".repeat(64);
        assert!(validate_slug(&slug).is_err());
        let ok = "a".repeat(63);
        assert!(validate_slug(&ok).is_ok());
    }

    #[test]
    fn normalize_user_email_trims_and_lowercases() {
        assert_eq!(
            normalize_user_email("  Bob@Example.com ").unwrap(),
            "bob@example.com"
        );
    }

    #[test]
    fn normalize_user_email_rejects_malformed_addresses() {
        for bad in ["", "   ", "bob", "@example.com", "bob@", "a@b@c"] {
            assert!(
                normalize_user_email(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn notification_settings_defaults_match_the_documented_table() {
        let d = NotificationSettings::default();
        assert!(d.new_ticket);
        assert!(d.assigned_to_me);
        assert!(d.assigned_to_me_updated);
        assert!(d.unassigned_updated);
        assert!(
            !d.assigned_to_others_updated,
            "off by default — noisy otherwise"
        );
    }

    #[test]
    fn notification_settings_patch_empty_patch_changes_nothing() {
        let current = NotificationSettings::default();
        let patch = NotificationSettingsPatch::default();
        assert!(patch.is_empty());
        assert_eq!(patch.merged_onto(current), current);
    }

    #[test]
    fn notification_settings_patch_merges_only_set_fields() {
        let current = NotificationSettings::default();
        let patch = NotificationSettingsPatch {
            assigned_to_others_updated: Some(true),
            new_ticket: Some(false),
            ..Default::default()
        };
        assert!(!patch.is_empty());
        let merged = patch.merged_onto(current);
        assert!(!merged.new_ticket);
        assert!(merged.assigned_to_others_updated);
        // Untouched fields keep the current value.
        assert_eq!(merged.assigned_to_me, current.assigned_to_me);
        assert_eq!(
            merged.assigned_to_me_updated,
            current.assigned_to_me_updated
        );
        assert_eq!(merged.unassigned_updated, current.unassigned_updated);
    }

    #[test]
    fn instance_kind_as_str_parse_round_trips() {
        for kind in [InstanceKind::Support, InstanceKind::Finance] {
            assert_eq!(InstanceKind::parse(kind.as_str()), Some(kind));
        }
    }

    #[test]
    fn instance_kind_parse_rejects_garbage() {
        assert_eq!(InstanceKind::parse("Support"), None);
        assert_eq!(InstanceKind::parse(""), None);
        assert_eq!(InstanceKind::parse("bogus"), None);
    }

    #[test]
    fn require_instance_kind_accepts_a_matching_kind() {
        let instance = Instance {
            id: "inst1".into(),
            name: "Test".into(),
            slug: "test".into(),
            kind: InstanceKind::Finance,
            public_submission_enabled: false,
            from_name: String::new(),
            signature: String::new(),
            created_at: 0,
            deleted: false,
            business_name: None,
            business_abn: None,
            business_address: None,
            business_phone: None,
            business_email: None,
            payment_details: None,
            gst_registered: false,
            currency: None,
            payment_terms_days: None,
            broadcast_senders: Vec::new(),
            brands: Vec::new(),
            household_events: Vec::new(),
            number_format: NumberFormat::default(),
        };
        assert!(require_instance_kind(&instance, InstanceKind::Finance).is_ok());
        assert!(require_instance_kind(&instance, InstanceKind::Support).is_err());
    }

    #[test]
    fn currency_or_default_falls_back_to_aud() {
        let mut instance = Instance {
            id: "inst1".into(),
            name: "Test".into(),
            slug: "test".into(),
            kind: InstanceKind::Finance,
            public_submission_enabled: false,
            from_name: String::new(),
            signature: String::new(),
            created_at: 0,
            deleted: false,
            business_name: None,
            business_abn: None,
            business_address: None,
            business_phone: None,
            business_email: None,
            payment_details: None,
            gst_registered: false,
            currency: None,
            payment_terms_days: None,
            broadcast_senders: Vec::new(),
            brands: Vec::new(),
            household_events: Vec::new(),
            number_format: NumberFormat::default(),
        };
        assert_eq!(instance.currency_or_default(), "AUD");
        instance.currency = Some("USD".to_string());
        assert_eq!(instance.currency_or_default(), "USD");
    }
}
