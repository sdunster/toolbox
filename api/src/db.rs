//! The database abstraction: [`Handler`] trait, [`Error`], and the row/paging types
//! every backend and every later domain module builds on.
//!
//! Step 3 (auth) adds `user`, `login_code`, `user_token`, `webauthn_credential`
//! and `ephemeral_state` below; step 4 adds `instance`/`membership`; step 5 adds
//! `ticket`/`ticket_message`/`counter`. Each of those steps grows [`Handler`]
//! with the methods it needs, following the shape of
//! [`crate::dynamodb::Handler`]'s generic infrastructure and
//! [`crate::mockdb::Handler`]'s all-fail mock.

use std::future::Future;
use thiserror::Error;

/// These errors are separated into groups because callers want to handle them
/// differently (e.g. `NotFound` from a lookup is often fine to surface to the user;
/// `Infrastructure` usually isn't).
#[derive(Error, Debug)]
pub enum Error {
    /// Returned when a queried record does not exist.
    #[error("Record not found: {0}")]
    NotFound(String),
    /// Returned when a DB row cannot be deserialized into the expected type.
    #[error("Hydration error: {0}")]
    Hydration(String),
    /// An unexpected error, probably fine to ignore and retry.
    #[error("Infrastructure error: {0}")]
    Infrastructure(String),
    /// Returned when a row violates an expected data-integrity invariant.
    #[error("Data integrity error: {0}")]
    Integrity(String),
    /// Type conversion error, e.g. converting a string ID to an integer.
    #[error("Data type conversion error: {0}")]
    TypeConversion(String),
    #[error("Mutation disabled")]
    MutationDisabled,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Collapse the results of a lookup on an attribute that is *expected* to be unique
/// (but not enforced as unique by the data model) down to at most one row. Returns
/// an [`Error::Integrity`] if more than one row shares the attribute, so callers
/// that assume uniqueness fail loudly rather than silently picking an arbitrary
/// match.
pub fn at_most_one<T>(mut matches: Vec<T>, describe: impl FnOnce() -> String) -> Result<Option<T>> {
    if matches.len() > 1 {
        return Err(Error::Integrity(describe()));
    }
    Ok(matches.pop())
}

/// Implemented by every domain row type so generic helpers like
/// [`crate::dynamodb::Handler::get_records`] can index results by primary key.
pub trait HasID {
    fn id(&self) -> &str;
}

/// Where a table scan left off. Scanning the base table returns a
/// `LastEvaluatedKey` of just the primary key, and every scannable table is
/// hash-keyed on `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanCursor {
    pub last_id: String,
}

/// One page of a table scan.
///
/// Rows are hydrated independently: an `Err` — always [`Error::Hydration`], naming
/// the offending row — is one bad record, not a failed page, so a scan can survey a
/// table end to end and report every problem it finds.
///
/// **`rows` being empty does not mean the scan is finished.** DynamoDB's `Limit`
/// counts items *examined*, and a page can come back empty while more remain. Only
/// `next == None` ends the walk.
#[derive(Debug)]
pub struct ScanPage<T> {
    pub rows: Vec<Result<T>>,
    pub next: Option<ScanCursor>,
}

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
    /// [`Handler::create_user`]'s caller-side check) is the caller's job —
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
/// the string returned by `auth::issue_user_token`. Like [`ApiToken`], `id` is
/// embedded in the token, so [`crate::db::Handler::get_user_token`] is always a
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

/// An instance-scoped integration credential (`mta_{id}.{secret}`) — see
/// `auth::AuthInfo::ApiToken`'s doc comment for what it authorises (exactly
/// `submitVerifiedTicket`, for `instance_id`, and nothing else) and
/// `auth::issue_api_token`/`auth::verify_token`'s `mta_` branch for how it's
/// minted and checked. As with [`UserToken`], `id` is embedded in the token
/// string itself (the
/// house rule in `CLAUDE.md`'s "API tokens" entry: same id-in-token,
/// no-hash-GSI shape as the `+t{ticket_id}.{reply_token}` reply tag), so
/// [`crate::db::Handler::get_api_token`] is always a `GetItem` by id, never a
/// GSI lookup.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiToken {
    pub id: String,
    pub instance_id: String,
    pub name: String,
    /// sha256 of the *full* presented token string (`mta_{id}.{secret}`), not
    /// just the secret half — see `auth::verify_token`'s `mta_` branch. The
    /// secret itself is never stored; it exists in full only at issuance, as
    /// the string `auth::issue_api_token` returns.
    pub token_hash: String,
    /// Always written (never omitted) — unlike most bool flags in this
    /// project, a token's enabled state is a fact every row needs, not a
    /// sometimes-absent marker, so this does not follow the
    /// omit-optional-attributes convention `Instance::deleted`/
    /// `User::superuser` do.
    pub enabled: bool,
    pub created_at: u64,
    pub created_by_user_id: String,
    /// Absent until the token's first use, same throttled-touch convention
    /// as `UserToken::last_used_at`.
    pub last_used_at: Option<u64>,
}

impl HasID for ApiToken {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `api_token` — `updateApiToken`'s write path
/// (`Fields`) and the throttled `last_used_at` touch on successful
/// verification (`TouchLastUsed`), mirroring [`UserTokenUpdateShape`].
#[derive(Clone, Debug, PartialEq)]
pub enum ApiTokenUpdateShape<'a> {
    Fields { name: &'a str, enabled: bool },
    TouchLastUsed,
}

/// Why an address is on the email suppression list — see
/// [`EmailSuppression`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuppressionReason {
    /// SES reported a `Permanent` bounce: the mailbox doesn't exist, or SES
    /// itself refused it because it was already on the account-level
    /// suppression list. A transient bounce (mailbox full, greylisting) is
    /// never recorded.
    HardBounce,
    /// The recipient marked our mail as spam (an ISP feedback-loop report
    /// relayed by SES).
    Complaint,
}

impl SuppressionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HardBounce => "hard_bounce",
            Self::Complaint => "complaint",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "hard_bounce" => Some(Self::HardBounce),
            "complaint" => Some(Self::Complaint),
            _ => None,
        }
    }
}

/// An `email_suppression` row: an address Toolbox has stopped mailing
/// because SES reported a hard bounce or a complaint for it. Recorded by
/// [`crate::suppression::record_feedback`] (the worker Lambda, fed by
/// the configuration set's event destination); consulted before every
/// instance-mail send. Global, not per instance: a dead mailbox is dead for
/// every tenant, and SES's own account-level suppression list is global too.
#[derive(Clone, Debug, PartialEq)]
pub struct EmailSuppression {
    /// The lowercased address — also the DynamoDB hash key (`id`).
    pub email: String,
    /// The *first* reason recorded. Later events for the same address never
    /// overwrite it (see `record_email_suppression`), so a complaint stays a
    /// complaint even after SES starts bouncing the address as suppressed.
    pub reason: SuppressionReason,
    /// SES's diagnostic for the first event (a bounce's SMTP status and
    /// diagnostic code, or a complaint's feedback type), for an operator.
    pub detail: Option<String>,
    pub suppressed_at: u64,
    pub last_event_at: u64,
    pub event_count: u64,
}

impl HasID for EmailSuppression {
    fn id(&self) -> &str {
        &self.email
    }
}

/// A registered WebAuthn/passkey credential. `passkey_json` is the serialized
/// `webauthn_rs::prelude::Passkey` — opaque to everything except the
/// `webauthn-rs` crate, and the thing the serialized-fixture regression test in
/// `graphql::mutations` exists to protect.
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
/// [`InboundAddress`]es and has zero or more [`Membership`]s.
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
    /// Absent means `"AUD"` — see [`Handler::update_instance`]'s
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

/// How a finance instance prints its document numbers: an optional prefix
/// per sequence and a zero-padding width shared by both. Three optional
/// `instance` attributes (`invoice_number_prefix`, `credit_note_number_prefix`,
/// `number_padding`), each absent when at its default. Only the *display*
/// changes — numbers stay integers, unique per instance — and a document's
/// display number is frozen onto its row when it is issued, so changing the
/// format never relabels one already issued.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NumberFormat {
    /// Absent means no prefix (`"042"`).
    pub invoice_prefix: Option<String>,
    /// Absent means [`DEFAULT_CREDIT_NOTE_PREFIX`].
    pub credit_note_prefix: Option<String>,
    /// Absent means [`DEFAULT_NUMBER_PADDING`].
    pub padding: Option<u32>,
}

/// What a credit note's number is prefixed with when the instance sets none.
pub const DEFAULT_CREDIT_NOTE_PREFIX: &str = "CN-";
/// Zero-padding width when the instance sets none (`"042"`).
pub const DEFAULT_NUMBER_PADDING: u32 = 3;
/// Widest zero-padding `setNumberFormat` accepts.
pub const MAX_NUMBER_PADDING: u32 = 8;
/// Longest prefix `setNumberFormat` accepts.
pub const MAX_NUMBER_PREFIX_LEN: usize = 12;

impl NumberFormat {
    pub fn padding_or_default(&self) -> u32 {
        self.padding.unwrap_or(DEFAULT_NUMBER_PADDING)
    }

    pub fn invoice_prefix_or_default(&self) -> &str {
        self.invoice_prefix.as_deref().unwrap_or("")
    }

    pub fn credit_note_prefix_or_default(&self) -> &str {
        self.credit_note_prefix
            .as_deref()
            .unwrap_or(DEFAULT_CREDIT_NOTE_PREFIX)
    }

    /// `"INV-0042"` for prefix `INV-`, padding 4, number 42.
    pub fn invoice(&self, number: u32) -> String {
        let width = self.padding_or_default() as usize;
        format!("{}{number:0width$}", self.invoice_prefix_or_default())
    }

    /// `"CN-001"` by default.
    pub fn credit_note(&self, number: u32) -> String {
        let width = self.padding_or_default() as usize;
        format!("{}{number:0width$}", self.credit_note_prefix_or_default())
    }
}

/// Validate a number prefix: at most [`MAX_NUMBER_PREFIX_LEN`] characters of
/// letters, digits, space, `.`, `_` and `-` — it ends up in a PDF filename,
/// an S3 key and an email subject, so nothing that needs escaping. An empty
/// string is valid (no prefix).
pub fn validate_number_prefix(prefix: &str) -> std::result::Result<(), String> {
    if prefix.chars().count() > MAX_NUMBER_PREFIX_LEN {
        return Err(format!(
            "A number prefix can be at most {MAX_NUMBER_PREFIX_LEN} characters"
        ));
    }
    if !prefix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
    {
        return Err("A number prefix can only use letters, digits, spaces and . _ -".to_string());
    }
    Ok(())
}

/// The id the API gives the default brand — the instance's own finance
/// settings. Never stored: a row with no `brand_id` belongs to it. A stored
/// brand's id is a nanoid, which can't collide with this.
pub const DEFAULT_BRAND_ID: &str = "default";

/// Most extra brands one instance may have.
pub const MAX_BRANDS: usize = 20;

/// Another name the same seller invoices under — e.g. a registered business
/// name alongside the owner's legal name. Same ABN, GST registration,
/// currency and numbering as the instance; only the name and (optionally)
/// contact and payment details differ, each falling back to the instance's
/// when unset. See CLAUDE.md's "Brands" entry. `id` is a nanoid, unique
/// within the instance. There is no delete: `archived` (only ever `true` in
/// the JSON) hides it from pickers but keeps it in filters.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Brand {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_details: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

/// Which brand a listing or report is narrowed to: the default brand (rows
/// with no `brand_id`) or one stored brand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrandFilter<'a> {
    Default,
    Brand(&'a str),
}

impl<'a> BrandFilter<'a> {
    /// `"default"` means [`Self::Default`]; anything else names a brand.
    pub fn from_id(id: &'a str) -> Self {
        if id == DEFAULT_BRAND_ID {
            Self::Default
        } else {
            Self::Brand(id)
        }
    }

    /// Whether a row whose `brand_id` is `row_brand` belongs to this brand.
    pub fn matches(self, row_brand: Option<&str>) -> bool {
        match self {
            Self::Default => row_brand.is_none(),
            Self::Brand(id) => row_brand == Some(id),
        }
    }
}

/// A saved From name + address an owner can pick when drafting a broadcast,
/// e.g. `SES Activity Updates <updates@seslogin.com>`. A convenience only:
/// `sendBroadcast` still takes the address and name it's given and
/// validates them afresh (`broadcast::validate`), so a profile whose domain
/// has since been removed from the instance is refused at send time, not
/// trusted. `id` is a nanoid, unique within the instance — what
/// `deleteBroadcastSender` names.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BroadcastSender {
    pub id: String,
    pub name: String,
    pub address: String,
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

/// Payment terms an invoice gets when neither its project nor its instance
/// sets any.
pub const DEFAULT_PAYMENT_TERMS_DAYS: u32 = 14;

/// Longest payment terms either setting accepts.
pub const MAX_PAYMENT_TERMS_DAYS: u32 = 365;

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
    /// or `None` to `REMOVE` — the caller (`graphql::mutations::update_finance_settings`)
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

/// Validate a currency code: exactly 3 uppercase ASCII letters (e.g. `AUD`,
/// `USD`) — enough to catch a typo without maintaining a real ISO 4217 list,
/// matching how little validation `db::validate_slug` does for the same
/// reason.
pub fn validate_currency_code(code: &str) -> std::result::Result<(), String> {
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(format!(
            "{code:?} is not a valid currency code (must be 3 uppercase letters, e.g. AUD)"
        ));
    }
    Ok(())
}

/// A `client` row — who a finance instance bills: the bill-to identity
/// every invoice for one of its [`Project`]s prints (frozen into the
/// invoice's snapshot at finalization). Finance-only, like projects.
#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub id: String,
    pub instance_id: String,
    pub fields: ClientFields,
    /// Only ever written `true`. An archived client takes no new projects
    /// and is hidden from pickers; there is no delete.
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Every editable `client` attribute — `createClient`'s input and
/// `updateClient`'s full replace (which adds `archived`). Already trimmed
/// and validated; `None` means absent (create) or `REMOVE` (update).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ClientFields {
    pub name: String,
    pub abn: Option<String>,
    /// Multi-line (e.g. a street address across several lines).
    pub address: Option<String>,
    /// Where `sendInvoice`/`sendCreditNote` mail by default.
    pub email: Option<String>,
    /// Overrides [`Instance::payment_terms_days`] for this client's invoices.
    pub payment_terms_days: Option<u32>,
}

impl Client {
    /// The payment terms this client's invoices get: its own override, else
    /// the instance's (which has its own default).
    pub fn payment_terms_days(&self, instance: &Instance) -> u32 {
        self.fields
            .payment_terms_days
            .unwrap_or_else(|| instance.payment_terms_days_or_default())
    }
}

impl HasID for Client {
    fn id(&self) -> &str {
        &self.id
    }
}

// ── Household (household instances only — see CLAUDE.md's "Household") ────

/// What a [`HouseholdPerson`] is: an adult (an account holder, typically) or
/// a child (a beneficiary of spending, never a holder in practice — not
/// enforced).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HouseholdPersonKind {
    Adult,
    Child,
}

impl HouseholdPersonKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adult => "adult",
            Self::Child => "child",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "adult" => Some(Self::Adult),
            "child" => Some(Self::Child),
            _ => None,
        }
    }
}

/// A `household_person` row: someone in the family — an account holder, or
/// who a transaction was for. Never deleted (transactions will reference
/// people); `archived` hides one from pickers.
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdPerson {
    pub id: String,
    pub instance_id: String,
    pub fields: HouseholdPersonFields,
    /// Only ever written `true`.
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Every editable `household_person` attribute. Already trimmed and
/// validated.
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdPersonFields {
    pub name: String,
    pub kind: HouseholdPersonKind,
}

impl HasID for HouseholdPerson {
    fn id(&self) -> &str {
        &self.id
    }
}

/// What kind of account a [`HouseholdAccount`] is. Stored as `account_type`
/// (`type` is a DynamoDB reserved word).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HouseholdAccountType {
    /// An everyday/transaction account.
    Transaction,
    Savings,
    /// An offset account (also see [`HouseholdAccountFields::offsets_account_id`],
    /// which any deposit account may set).
    Offset,
    CreditCard,
    Mortgage,
    /// Any other loan.
    Loan,
    /// A share-trading/brokerage cash account.
    Brokerage,
    Other,
}

impl HouseholdAccountType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transaction => "transaction",
            Self::Savings => "savings",
            Self::Offset => "offset",
            Self::CreditCard => "credit_card",
            Self::Mortgage => "mortgage",
            Self::Loan => "loan",
            Self::Brokerage => "brokerage",
            Self::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "transaction" => Self::Transaction,
            "savings" => Self::Savings,
            "offset" => Self::Offset,
            "credit_card" => Self::CreditCard,
            "mortgage" => Self::Mortgage,
            "loan" => Self::Loan,
            "brokerage" => Self::Brokerage,
            "other" => Self::Other,
            _ => return None,
        })
    }

    /// A loan an offset account can reduce the interest on.
    pub fn is_offsettable_loan(self) -> bool {
        matches!(self, Self::Mortgage | Self::Loan)
    }

    /// A deposit account, which may offset a loan.
    pub fn is_deposit(self) -> bool {
        matches!(self, Self::Transaction | Self::Savings | Self::Offset)
    }
}

/// A `household_account` row: one account at one institution, in one
/// currency. Never deleted (transactions will reference it); `closed_on`
/// marks one that is no longer open.
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdAccount {
    pub id: String,
    pub instance_id: String,
    pub fields: HouseholdAccountFields,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Every editable `household_account` attribute — `createHouseholdAccount`'s
/// input and `updateHouseholdAccount`'s full replace. Already validated
/// (`household::validate_account_fields`); `None`/empty means absent
/// (create) or `REMOVE` (update).
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdAccountFields {
    pub name: String,
    /// Lowercase slug (`nab`, `chase`, `apple`) — what an import's parser is
    /// chosen by.
    pub institution: String,
    pub account_type: HouseholdAccountType,
    /// ISO code (`AUD`, `USD`); amounts on the account are in this currency.
    pub currency: String,
    /// The institution's account number, letters and digits only (spaces
    /// and hyphens stripped). An import checks a file's own account number
    /// against it. Unique within the instance.
    pub account_number: Option<String>,
    /// The last four digits of each card that draws on the account (a
    /// physical card, a wallet's virtual one): what a receipt prints.
    /// A string set (`card_endings`), absent when empty. Unique within the
    /// instance, so an ending names one account.
    pub card_endings: Vec<String>,
    /// Ids of the [`HouseholdPerson`]s who hold it — two for a joint account.
    /// A string set (`holder_person_ids`), absent when empty.
    pub holder_person_ids: Vec<String>,
    /// The loan (another account of this instance, a mortgage or loan) this
    /// deposit account offsets.
    pub offsets_account_id: Option<String>,
    /// `YYYY-MM-DD`.
    pub opened_on: Option<String>,
    /// `YYYY-MM-DD`; present means closed (or no longer used).
    pub closed_on: Option<String>,
    pub notes: Option<String>,
}

impl HasID for HouseholdAccount {
    fn id(&self) -> &str {
        &self.id
    }
}

/// One historical exchange rate to store (`put_household_fx_rates`'s input).
/// Never an `f64`: the rate is kept as published (`rate`) and as integer
/// millionths (`rate_micros`) — see `household::fx`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FxRateInput {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Quote-currency units per 1 base unit, as published (`"0.6828"`).
    pub rate: String,
    /// `rate` × 1,000,000.
    pub rate_micros: u64,
}

/// Where an import batch is: `Importing` from the moment its row is written
/// until every transaction is in, then `Complete`. A batch left `Importing`
/// (a crash, a timeout) is resumed by importing the same file again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportBatchStatus {
    Importing,
    Complete,
}

impl ImportBatchStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Importing => "importing",
            Self::Complete => "complete",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "importing" => Some(Self::Importing),
            "complete" => Some(Self::Complete),
            _ => None,
        }
    }
}

/// Whether an import's balances agree with the transactions either side of
/// it: `Ok`, `Mismatch` (a gap or a duplicate somewhere — see the detail), or
/// `Unchecked` (no balances, or nothing either side to compare with).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconciliationStatus {
    Ok,
    Mismatch,
    Unchecked,
}

impl ReconciliationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Mismatch => "mismatch",
            Self::Unchecked => "unchecked",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ok" => Some(Self::Ok),
            "mismatch" => Some(Self::Mismatch),
            "unchecked" => Some(Self::Unchecked),
            _ => None,
        }
    }
}

/// A row of an export the parser left out, and why (stored on the batch).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportExcludedRow {
    pub line_no: u32,
    pub reason: String,
}

/// A `household_import_batch` row: one bank export, imported into one
/// account. Append-only apart from finishing (`complete_household_import_batch`).
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdImportBatch {
    pub id: String,
    pub instance_id: String,
    pub account_id: String,
    pub filename: String,
    /// Hex sha256 of the file's bytes — the same file twice is one batch.
    pub file_sha256: String,
    /// Where the file's exact bytes are kept (the mail bucket), forever.
    pub s3_key: String,
    pub parser: String,
    pub parser_version: u32,
    /// The file's header row, verbatim (a JSON string attribute).
    pub header: Vec<String>,
    /// `YYYY-MM-DD`: the days this file is authoritative for.
    pub range_start: String,
    pub range_end: String,
    pub status: ImportBatchStatus,
    /// Data rows in the file (excluded ones included).
    pub row_count: u32,
    pub excluded: Vec<ImportExcludedRow>,
    pub opening_balance_cents: Option<i64>,
    pub closing_balance_cents: Option<i64>,
    pub uploaded_by_user_id: Option<String>,
    pub created_at: u64,
    /// Set by `complete_household_import_batch`.
    pub result: Option<ImportBatchResult>,
}

/// What finishing an import records on its batch.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportBatchResult {
    /// Transactions this import wrote.
    pub inserted_count: u32,
    /// Transactions that were already there (an overlapping file, or an
    /// interrupted import resumed).
    pub existing_count: u32,
    /// Conflicts this import raised (`household_conflict`).
    pub conflict_count: u32,
    pub reconciliation: ReconciliationStatus,
    pub reconciliation_detail: Option<String>,
    pub completed_at: u64,
}

impl HasID for HouseholdImportBatch {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A `household_raw_row`: one data row of an imported file, verbatim.
/// `id = {batch_id}#{line_no:06}`; never edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdRawRow {
    pub batch_id: String,
    pub line_no: u32,
    pub cells: Vec<String>,
}

impl HouseholdRawRow {
    pub fn id_for(batch_id: &str, line_no: u32) -> String {
        format!("{batch_id}#{line_no:06}")
    }
}

/// A `household_txn`: one canonical (deduplicated) transaction. The fields
/// here are facts from the bank's export and are never edited; enrichment
/// (category, merchant, links…) will live beside them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdTxn {
    pub id: String,
    pub instance_id: String,
    /// Always set on an imported transaction. On a provisional one, the
    /// account it is expected to be paid from — `None` when whoever entered
    /// it didn't know which; matching it to its bank side settles that.
    pub account_id: Option<String>,
    /// `YYYY-MM-DD`.
    pub posted_date: String,
    /// `{posted_date}#{seq:04}` — the sort key of both listing GSIs; `seq`
    /// orders a day's transactions as they happened.
    pub posted_key: String,
    /// Signed, from the account's perspective, in `currency`.
    pub amount_cents: i64,
    pub currency: String,
    pub raw_description: String,
    pub description_norm: String,
    pub balance_after_cents: Option<i64>,
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub bank_merchant: Option<String>,
    pub fingerprint: String,
    pub fingerprint_version: u32,
    pub occurrence_idx: u32,
    /// The import that first wrote it, and its line in that file.
    pub batch_id: String,
    pub line_no: u32,
    pub created_at: u64,
    /// Set when a conflict's resolution replaced or removed it: kept, but
    /// left out of every listing and comparison.
    pub superseded_at: Option<u64>,
    /// The conflict that did.
    pub superseded_by: Option<String>,
    /// Set on a transaction a person or an AI client entered from a receipt
    /// rather than a bank's export supplying it — see [`ManualTxn`]. `None`
    /// for an imported one.
    pub manual: Option<ManualTxn>,
    /// On an imported transaction: the provisional one that was matched to
    /// it, whose enrichment and receipts it took over.
    pub matched: Option<ProvisionalMatch>,
    /// What the transaction means — the only part of the row that changes
    /// after import (`update_household_txn_enrichment`).
    pub enrichment: TxnEnrichment,
    /// Bumped by every enrichment write; `0` (absent) until the first.
    pub enrichment_version: u32,
}

/// What a transaction is, for reporting: only `Spend` (net of `Refund`)
/// is spending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TxnKind {
    Spend,
    Income,
    /// Money moving between accounts, the household's or not — never
    /// spending or income by itself.
    Transfer,
    Refund,
    Fee,
    Interest,
    /// Buying or selling investments.
    Investment,
    Tax,
    /// A zero-amount line the bank uses for a message (a rate change, a
    /// minimum repayment): kept, counted nowhere.
    Notice,
}

/// Who set an enrichment field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrichmentSource {
    /// A deterministic rule.
    Rule,
    /// Proposed by an AI client over MCP.
    Llm,
    /// A person.
    Human,
}

impl EnrichmentSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Llm => "llm",
            Self::Human => "human",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "rule" => Some(Self::Rule),
            "llm" => Some(Self::Llm),
            "human" => Some(Self::Human),
            _ => None,
        }
    }
}

/// Where one enrichment field's value came from.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FieldProvenance {
    pub source: EnrichmentSource,
    /// 0–100.
    pub confidence: u8,
    /// A person has confirmed it; a proposal never overwrites it.
    pub confirmed: bool,
    /// The `household_rule` that set it, when `source` is `Rule`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
}

/// Enrichment values to set: `None` leaves a field alone. Also what a
/// [`HouseholdRule`] sets, stored as JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EnrichmentPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<TxnKind>,
    /// A canonical category id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merchant_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beneficiary_person_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub essential: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub business: Option<bool>,
    /// A [`HouseholdEvent`]'s id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// See [`TxnEnrichment::legacy_event_name`].
    #[serde(rename = "event", skip_serializing_if = "Option::is_none")]
    pub legacy_event_name: Option<String>,
    /// The days it covers (`household::spread`). Dates once it is on a
    /// transaction or one of its parts; a rule keeps a number of months.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spread: Option<SpreadSpec>,
}

/// The days a payment covers, both inclusive (`YYYY-MM-DD`): what it cost
/// is counted over them, pro rata by day, instead of on the day it was
/// paid. Independent of the posted date — see `household::spread`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TxnSpread {
    pub from: String,
    pub to: String,
}

/// A spread as it is given: the days themselves, or a number of months
/// from the transaction's posted date — forward from it, or back to it
/// when `backward`. `household::spread::resolve` turns either into dates.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum SpreadSpec {
    Dates(TxnSpread),
    Months {
        months: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        backward: bool,
    },
}

impl SpreadSpec {
    /// The dates, when it is given as dates.
    pub fn dates(&self) -> Option<&TxnSpread> {
        match self {
            SpreadSpec::Dates(d) => Some(d),
            SpreadSpec::Months { .. } => None,
        }
    }
}

/// Which transactions a [`HouseholdRule`] applies to: every condition
/// given must hold (`household::rules::matches`). Stored as JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RuleMatch {
    /// Normalised like a transaction's description (uppercase, whitespace
    /// collapsed); matches when the description contains it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description_contains: Option<String>,
    /// The bank's own transaction type, uppercased; exact.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bank_txn_type: Option<String>,
    /// The bank's own category, uppercased; exact.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bank_category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Inclusive bounds on the signed amount (a purchase is negative).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_min_cents: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_max_cents: Option<i64>,
}

/// Every editable `household_rule` attribute, already validated
/// (`household::rules::validate_rule`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdRuleFields {
    pub name: String,
    /// Lower runs first; per field, the first matching rule wins.
    pub priority: i32,
    pub disabled: bool,
    pub matcher: RuleMatch,
    pub set: EnrichmentPatch,
}

/// A `household_rule` row: a deterministic "transactions like this mean
/// that", applied at import and on demand as source `rule`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdRule {
    pub id: String,
    pub instance_id: String,
    pub fields: HouseholdRuleFields,
    pub created_at: u64,
    pub updated_at: u64,
}

impl HasID for HouseholdRule {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A transaction's enrichment, stored as one JSON attribute (`enrichment`,
/// absent while empty). See `household::enrich` for the rules.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TxnEnrichment {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<TxnKind>,
    /// A `household::category` id (`food.groceries`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merchant_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Who it was for; absent means the household.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beneficiary_person_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub essential: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub business: Option<bool>,
    /// The [`HouseholdEvent`] (by id) it belongs to — a one-off such as a
    /// trip or a build — so it can be left out of baseline spending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// Before events had ids, a transaction stored its event's *name* under
    /// `event`. Read (and written back unchanged) so rows and history from
    /// then still load; nothing but `household::event::migrate_names` —
    /// `cli household migrate-events` — looks at it, and no write sets it.
    #[serde(rename = "event", skip_serializing_if = "Option::is_none")]
    pub legacy_event_name: Option<String>,
    /// The days it covers, when that isn't just the day it was paid
    /// (`household::spread`): spending is counted over them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spread: Option<TxnSpread>,
    /// The other side of a transfer between two of the household's accounts
    /// (`household::links`): each side names the other.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_txn_id: Option<String>,
    /// On a refund: the purchase it gives money back for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refund_of_txn_id: Option<String>,
    /// On a purchase: the refunds linked to it. Bookkeeping kept in step
    /// with each refund's `refund_of_txn_id`; it has no provenance of its own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refunded_by_txn_ids: Vec<String>,
    /// The parts a transaction is split into; they sum to its amount.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub splits: Vec<TxnSplit>,
    /// The record in one of Toolbox's finance instances this transaction
    /// is the bank's side of. Ids only — nothing of the record is copied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finance_link: Option<TxnFinanceLink>,
    /// What it came to in AUD, exactly, when the account is in another
    /// currency and a receipt or purchase confirmation says so
    /// (`household::enrich::set_aud_amount`). A magnitude, always positive:
    /// the sign is the transaction's. Used in place of a converted figure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud_cents: Option<i64>,
    /// A person's "ask me about this one" mark (`household::enrich`'s
    /// follow-up functions). Not an enrichment field: it has no provenance,
    /// no proposal sets or clears it, and a confirmation leaves it alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<TxnFollowUp>,
    /// Provenance by field name (`household::enrich::Field::as_str`).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub prov: std::collections::BTreeMap<String, FieldProvenance>,
}

/// A transaction flagged for follow-up: a person wants to be asked about it
/// before anything more is decided.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TxnFollowUp {
    /// What they want to be asked, if they said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub flagged_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flagged_by_user_id: Option<String>,
}

/// What a household transaction is in a finance instance's books.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinanceLinkKind {
    /// Money received against a finalized invoice; `id` is the invoice's.
    InvoicePayment,
    /// The payment of an expense; `id` is the expense's.
    Expense,
}

/// A household transaction's pointer to a finance record
/// (`household::links::link_finance`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TxnFinanceLink {
    /// The finance instance the record is in.
    pub instance_id: String,
    pub kind: FinanceLinkKind,
    /// The invoice's or expense's id.
    pub id: String,
}

/// One part of a split transaction: some of its amount, with the
/// enrichment values that differ from the transaction's own.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TxnSplit {
    /// Signed like the transaction's amount.
    pub amount_cents: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// A value left out is the transaction's own.
    #[serde(flatten)]
    pub values: EnrichmentPatch,
}

/// One transaction's part of [`Handler::update_household_txn_enrichments`].
#[derive(Clone, Debug)]
pub struct TxnEnrichmentWrite {
    pub txn_id: String,
    /// The `enrichment_version` the caller read.
    pub expected_version: u32,
    pub enrichment: TxnEnrichment,
    pub event: HouseholdEnrichmentEvent,
}

impl TxnEnrichment {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Most events one household may have: with [`MAX_HOUSEHOLD_EVENT_DESCRIPTION_LEN`]
/// it keeps the list far inside the 400 KB instance item.
pub const MAX_HOUSEHOLD_EVENTS: usize = 200;
/// Longest event description, in characters.
pub const MAX_HOUSEHOLD_EVENT_DESCRIPTION_LEN: usize = 500;

/// A one-off a household's transactions can belong to (a trip, a build), so
/// it can be left out of baseline spending. A transaction names its event
/// by `id` (`event_id` in its enrichment) — a nanoid, unique within the
/// instance — so the `name` can change; names are unique in the household
/// ignoring case. The `description` is free text saying what belongs —
/// dates, places, the kinds of transaction. There is no delete: `archived`
/// (only ever `true` in the JSON) hides it and stops new transactions being
/// given it. See CLAUDE.md's "Household" entry.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HouseholdEvent {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// A `household_merchant` row: who a transaction was with, under one
/// normalised name however the bank words it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdMerchant {
    pub id: String,
    pub instance_id: String,
    pub name: String,
    pub created_at: u64,
    pub updated_at: u64,
}

impl HasID for HouseholdMerchant {
    fn id(&self) -> &str {
        &self.id
    }
}

/// What an enrichment write was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnrichmentAction {
    Propose,
    Confirm,
    /// A follow-up flag set or cleared; the enrichment values are untouched.
    FollowUp,
    /// A provisional transaction was matched to this one and its values
    /// merged in.
    Match,
    /// That match was undone and the enrichment put back as it was.
    Unmatch,
    /// A provisional transaction's own facts (date, amount, currency,
    /// description, account) were corrected; the enrichment values are
    /// untouched.
    Edit,
}

impl EnrichmentAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Propose => "propose",
            Self::Confirm => "confirm",
            Self::FollowUp => "follow_up",
            Self::Match => "match",
            Self::Unmatch => "unmatch",
            Self::Edit => "edit",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "propose" => Some(Self::Propose),
            "confirm" => Some(Self::Confirm),
            "follow_up" => Some(Self::FollowUp),
            "match" => Some(Self::Match),
            "unmatch" => Some(Self::Unmatch),
            "edit" => Some(Self::Edit),
            _ => None,
        }
    }
}

/// A `household_enrichment_event` row: one change to a transaction's
/// enrichment. Append-only — written in the same transaction as the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdEnrichmentEvent {
    pub id: String,
    pub instance_id: String,
    pub txn_id: String,
    pub created_at: u64,
    pub actor_user_id: Option<String>,
    pub action: EnrichmentAction,
    pub source: EnrichmentSource,
    /// The proposal's confidence (absent for a confirmation).
    pub confidence: Option<u8>,
    /// The fields that changed (`household::enrich::Field::as_str`).
    pub fields: Vec<String>,
    /// The enrichment after the change.
    pub after: TxnEnrichment,
}

impl HouseholdTxn {
    /// The `household_import_key` row reserving this transaction's identity:
    /// its fingerprint in its account for an imported one; for a manual one
    /// the source it was entered from (so the same email or photo read
    /// twice is one transaction), else just its own id.
    pub fn key_id(&self) -> String {
        match &self.manual {
            Some(m) => ManualTxn::key_id(&self.instance_id, m.source_ref.as_deref(), &self.id),
            None => format!(
                "{}#fp#{}#{}",
                self.account_id.as_deref().unwrap_or_default(),
                self.fingerprint,
                self.occurrence_idx
            ),
        }
    }

    /// Entered by hand and still waiting for its bank transaction: counted
    /// as spending like any other until it is matched or voided.
    pub fn is_provisional(&self) -> bool {
        self.manual.is_some() && self.superseded_at.is_none()
    }
}

/// What a manually entered ("provisional") household transaction carries
/// beside the fields every transaction has. It is a row of `household_txn`
/// like an imported one, so enrichment, splits, spreads and reports treat
/// it the same — but it is **not a fact from a bank**: it has no
/// fingerprint, batch or balance, and it is stored under
/// `expected_account_id` (absent when no account was given) rather than
/// `account_id`, which keeps it out of
/// `account_id-posted_key-index` and so out of everything that reasons
/// about what a bank said (overlap, reconciliation, balance checks). While
/// open it carries `provisional_key`, the sparse
/// `instance_id-provisional_key-index` sort key. See CLAUDE.md's
/// "Provisional transactions" entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManualTxn {
    /// What it was entered from — an email's Message-ID, a receipt number —
    /// as the caller gave it. Entering the same one again finds this row.
    pub source_ref: Option<String>,
    pub created_by_user_id: Option<String>,
    /// The imported transaction that took its place (`superseded_at` is set
    /// with it).
    pub matched_txn_id: Option<String>,
    /// Set when it was given up on rather than matched (`superseded_at` is
    /// set with it): entered by mistake, or it never reached the account.
    pub voided_at: Option<u64>,
    pub void_reason: Option<String>,
}

impl ManualTxn {
    pub fn key_id(instance_id: &str, source_ref: Option<&str>, txn_id: &str) -> String {
        use sha2::{Digest, Sha256};
        match source_ref {
            Some(r) => format!(
                "{instance_id}#manual#{}",
                &hex::encode(Sha256::digest(r.as_bytes()))[..32]
            ),
            None => format!("{instance_id}#manual#id#{txn_id}"),
        }
    }
}

/// On an imported transaction: the provisional one matched to it
/// (`household::provisional::merge`). Stored as one JSON attribute
/// (`provisional_match`), removed when the match is undone.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProvisionalMatch {
    pub provisional_txn_id: String,
    /// 0–100: how sure whoever matched them was.
    pub confidence: u8,
    pub matched_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_by_user_id: Option<String>,
    /// The imported transaction's enrichment as it was before the match —
    /// what undoing it puts back.
    #[serde(default)]
    pub before: TxnEnrichment,
}

/// One `match_household_provisional` / `unmatch_household_provisional`:
/// everything a match changes, written in one transaction.
#[derive(Clone, Debug)]
pub struct ProvisionalMatchWrite {
    /// The imported transaction's enrichment write and its history row.
    pub bank: TxnEnrichmentWrite,
    /// What to store on it; `None` removes it (an unmatch).
    pub matched: Option<ProvisionalMatch>,
    pub provisional_txn_id: String,
    /// The provisional's own `posted_key`, put back as its
    /// `provisional_key` by an unmatch.
    pub provisional_posted_key: String,
    /// When the provisional was superseded (a match).
    pub at: u64,
    /// Receipts that change hands: to the imported transaction on a match
    /// (every live one of the provisional's), back to the provisional on
    /// an unmatch (those that came from it).
    pub receipt_ids: Vec<String>,
}

/// One `update_household_provisional`: an open provisional transaction's
/// corrected facts, with the history row that records the edit.
#[derive(Clone, Debug)]
pub struct ProvisionalEditWrite {
    /// The row as it should now be: `posted_date`, `posted_key`,
    /// `amount_cents`, `currency`, descriptions and account. Its
    /// enrichment is the one already stored.
    pub txn: HouseholdTxn,
    /// The `enrichment_version` the caller read; the write bumps it and
    /// appends `event` (action [`EnrichmentAction::Edit`]).
    pub expected_version: u32,
    pub event: HouseholdEnrichmentEvent,
}

impl HasID for HouseholdTxn {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A `household_import_key` row: a uniqueness reservation — either a file
/// (`{account_id}#file#{sha256}` → `batch_id`) or a transaction identity
/// (`{account_id}#fp#{fingerprint}#{occurrence}` → `txn_id`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdImportKey {
    pub id: String,
    pub batch_id: Option<String>,
    pub txn_id: Option<String>,
}

impl HasID for HouseholdImportKey {
    fn id(&self) -> &str {
        &self.id
    }
}

/// What a `household_conflict` is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    /// Transactions stored for a day this file covers aren't in it.
    MissingInExport,
    /// A day's stored transactions and the file's differ both ways — most
    /// often the bank rewording a description. The file's rows are held.
    Changed,
    /// The file's balances don't line up with the account's other
    /// transactions (see the batch's reconciliation).
    BalanceMismatch,
}

impl ConflictKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingInExport => "missing_in_export",
            Self::Changed => "changed",
            Self::BalanceMismatch => "balance_mismatch",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "missing_in_export" => Some(Self::MissingInExport),
            "changed" => Some(Self::Changed),
            "balance_mismatch" => Some(Self::BalanceMismatch),
            _ => None,
        }
    }
}

/// How a conflict was resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictResolution {
    /// Leave the stored transactions as they are; drop the held rows.
    Ignore,
    /// Insert the held rows beside the stored ones.
    Insert,
    /// Insert the held rows (if any) and supersede the stored ones.
    Supersede,
}

impl ConflictResolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ignore => "ignore",
            Self::Insert => "insert",
            Self::Supersede => "supersede",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ignore" => Some(Self::Ignore),
            "insert" => Some(Self::Insert),
            "supersede" => Some(Self::Supersede),
            _ => None,
        }
    }
}

/// A row of an export held back by a conflict, with everything needed to
/// insert it if the conflict is resolved that way.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HeldRow {
    pub line_no: u32,
    pub posted_date: String,
    pub posted_key: String,
    pub amount_cents: i64,
    pub raw_description: String,
    pub description_norm: String,
    pub balance_after_cents: Option<i64>,
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub bank_merchant: Option<String>,
    pub fingerprint: String,
    pub occurrence_idx: u32,
}

/// A `household_conflict`: something an import couldn't settle on its own.
/// Nothing is ever deleted to resolve one — at most superseded.
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdConflict {
    /// `{batch_id}#{posted_date}` or `{batch_id}#balance` — deterministic,
    /// so a resumed import doesn't raise it twice.
    pub id: String,
    pub instance_id: String,
    pub account_id: String,
    pub batch_id: String,
    pub kind: ConflictKind,
    /// The day it's about (absent for a balance mismatch).
    pub posted_date: Option<String>,
    /// Stored transactions the file disagrees with.
    pub existing_txn_ids: Vec<String>,
    /// The file's rows held back.
    pub held: Vec<HeldRow>,
    pub detail: Option<String>,
    pub created_at: u64,
    pub resolution: Option<ConflictResolution>,
    pub resolved_at: Option<u64>,
    pub resolved_by_user_id: Option<String>,
}

impl HasID for HouseholdConflict {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Most receipts one household transaction may carry (removed ones aside).
pub const MAX_HOUSEHOLD_RECEIPTS: usize = 10;
/// Most lines a receipt's item list may have.
pub const MAX_HOUSEHOLD_RECEIPT_ITEMS: usize = 200;

/// A `household_receipt`: the evidence for one household transaction — a
/// file (a photo, a PDF, an emailed receipt) under
/// `household-receipts/{instance_id}/…` in the mail bucket, what it says
/// (`details`), or both. Attached to an imported transaction and a
/// provisional one alike; never deleted (`removed_at` detaches it, and the
/// file stays). See CLAUDE.md's "Receipts" entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdReceipt {
    pub id: String,
    pub instance_id: String,
    /// The transaction it is evidence for — the `txn_id-index` hash key.
    pub txn_id: String,
    pub file: Option<ReceiptFile>,
    pub details: ReceiptDetails,
    /// How many lines its item list has (`household_receipt_item` rows
    /// `{id}#001`…); 0 when none were recorded.
    pub item_count: u32,
    pub created_at: u64,
    pub updated_at: u64,
    pub created_by_user_id: Option<String>,
    /// Set once it was taken off its transaction: kept, but left out of
    /// every listing and search.
    pub removed_at: Option<u64>,
    /// The provisional transaction it arrived on, once that was matched to
    /// its bank transaction and the receipt moved across — where it goes
    /// back to if the match is undone.
    pub origin_txn_id: Option<String>,
}

impl HasID for HouseholdReceipt {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A receipt's stored file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptFile {
    pub s3_key: String,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
}

/// What a receipt says, as whoever read it wrote it down. Every part is
/// optional; an absent one is an absent attribute.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiptDetails {
    /// The receipt transcribed, so a later reader rarely needs the file.
    pub text: Option<String>,
    pub merchant_name: Option<String>,
    /// `YYYY-MM-DD`, the day of the purchase as the receipt has it.
    pub purchased_on: Option<String>,
    /// The receipt's total as printed — a magnitude, positive for a
    /// purchase and a refund alike. Its item list adds up to it exactly.
    pub total_cents: Option<i64>,
    /// ISO code of the receipt's own currency.
    pub currency: Option<String>,
}

/// What one line of a receipt is. Only `Product` lines are what was
/// bought; the rest (tax added on top, a tip, a discount…) are shared out
/// over the products when a transaction is split by its items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReceiptLineKind {
    Product,
    Discount,
    Tax,
    Tip,
    Surcharge,
    Shipping,
    Rounding,
    Other,
}

impl ReceiptLineKind {
    pub const ALL: [Self; 8] = [
        Self::Product,
        Self::Discount,
        Self::Tax,
        Self::Tip,
        Self::Surcharge,
        Self::Shipping,
        Self::Rounding,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Product => "product",
            Self::Discount => "discount",
            Self::Tax => "tax",
            Self::Tip => "tip",
            Self::Surcharge => "surcharge",
            Self::Shipping => "shipping",
            Self::Rounding => "rounding",
            Self::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// A `household_receipt_item`: one line of a receipt's item list. The list
/// is replaced whole (`set_household_receipt_items`) and adds up to the
/// receipt's total. Evidence, not spending: a report reads a transaction's
/// split, never its items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdReceiptItem {
    /// `{receipt_id}#{line:03}`.
    pub id: String,
    pub instance_id: String,
    pub receipt_id: String,
    /// 1-based, in the receipt's order.
    pub line: u32,
    /// `YYYY-MM-DD`: the receipt's purchase date, else its transaction's.
    pub date: String,
    pub kind: ReceiptLineKind,
    pub name: String,
    /// `name` normalised like a transaction's description — what a search
    /// matches against.
    pub name_norm: String,
    /// Hundredths (`150` is 1.5), like a billable item's.
    pub quantity_hundredths: Option<i64>,
    pub unit: Option<String>,
    pub unit_price_cents: Option<i64>,
    /// The line's amount as printed: positive for something charged,
    /// negative for a discount.
    pub amount_cents: i64,
}

impl HouseholdReceiptItem {
    pub fn id_for(receipt_id: &str, line: u32) -> String {
        format!("{receipt_id}#{line:03}")
    }

    /// The `instance_id-date_key-index` sort key.
    pub fn date_key(&self) -> String {
        format!("{}#{}", self.date, self.id)
    }
}

impl HasID for HouseholdReceiptItem {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A `household_balance_check`: the closing balance someone read off a
/// statement for one account on one day. Whether it agrees with the
/// transactions is derived on read (`household::balance::evaluate`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdBalanceCheck {
    /// `{account_id}#{date}` — one per account per day; recording the day
    /// again replaces it.
    pub id: String,
    pub instance_id: String,
    pub account_id: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Signed from the account's perspective (money owed is negative).
    pub balance_cents: i64,
    pub note: Option<String>,
    pub recorded_by_user_id: Option<String>,
    pub created_at: u64,
}

impl HouseholdBalanceCheck {
    pub fn make_id(account_id: &str, date: &str) -> String {
        format!("{account_id}#{date}")
    }
}

impl HasID for HouseholdBalanceCheck {
    fn id(&self) -> &str {
        &self.id
    }
}

/// What one entry in a holding's history did (`household::portfolio` says
/// what each means for the cost base). Amounts are cents of the holding's
/// currency; units are hundred-millionths; unit prices are millionths of
/// the currency's major unit.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HoldingEventDetail {
    Buy {
        units: i64,
        /// Before fees.
        amount_cents: i64,
        fees_cents: i64,
    },
    Sell {
        units: i64,
        /// Before fees.
        amount_cents: i64,
        fees_cents: i64,
        /// The parcels sold; empty means first in, first out.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        parcels: Vec<ParcelPick>,
    },
    /// `old_units` became `new_units` (a consolidation when fewer).
    Split {
        new_units: u32,
        old_units: u32,
        /// The whole holding afterwards, when rounding made it differ.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_after: Option<i64>,
    },
    /// The owners named (all of them when empty) became Australian tax
    /// residents, so are taken to have bought at this price on this day.
    BecameResident {
        unit_price_micros: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        person_ids: Vec<String>,
    },
    /// …stopped being residents: taken to have sold at this price.
    CeasedResident {
        unit_price_micros: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        person_ids: Vec<String>,
    },
    /// Cash paid back out of capital: lowers the cost base.
    ReturnOfCapital { amount_cents: i64 },
    /// A change to the cost base with no cash (an AMIT statement), signed.
    CostBaseAdjustment { amount_cents: i64 },
    Dividend {
        /// Before any tax withheld, franking credits not included.
        amount_cents: i64,
        franked_cents: i64,
        franking_credit_cents: i64,
        tax_withheld_cents: i64,
    },
}

/// Units of one parcel — named by the buy that made it — in a sale.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParcelPick {
    pub buy_event_id: String,
    pub units: i64,
}

/// One entry in a [`HouseholdHolding`]'s history.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HoldingEvent {
    pub id: String,
    /// `YYYY-MM-DD`: for a trade, the contract date.
    pub date: String,
    #[serde(flatten)]
    pub detail: HoldingEventDetail,
    /// Units of the holding's currency per 1 AUD, in millionths, when given;
    /// otherwise the household's loaded rate for the day is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_user_id: Option<String>,
    pub created_at: u64,
}

/// A holding's latest known price.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldingPrice {
    pub date: String,
    pub unit_price_micros: i64,
}

/// The editable fields of a [`HouseholdHolding`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdHoldingFields {
    /// Uppercase, e.g. `VAS.AX`.
    pub symbol: String,
    pub name: String,
    pub currency: String,
    /// One person, or several who own it jointly in equal shares.
    pub owner_person_ids: Vec<String>,
    /// The household account (a brokerage) it is held in, if recorded.
    pub account_id: Option<String>,
    pub notes: Option<String>,
}

/// A `household_holding` row: one security held by one person or jointly,
/// with its whole history. Units, cost base and gains are never stored —
/// `household::portfolio` derives them from `events` on every read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdHolding {
    pub id: String,
    pub instance_id: String,
    pub fields: HouseholdHoldingFields,
    /// Stored as one JSON string attribute, absent when empty.
    pub events: Vec<HoldingEvent>,
    pub price: Option<HoldingPrice>,
    /// Bumped by every write, which is conditioned on it.
    pub version: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

impl HasID for HouseholdHolding {
    fn id(&self) -> &str {
        &self.id
    }
}

/// [`Handler::create_household_import_batch`]'s outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchCreate {
    Created,
    /// The same file was already imported into this account, as this batch.
    Exists(String),
}

/// Which neighbour [`Handler::household_txn_neighbour`] looks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Neighbour {
    /// The latest transaction dated before the date.
    Before,
    /// The earliest transaction dated after the date.
    After,
}

/// A `household_fx_rate` row: one pair's rate on one day of one household
/// instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FxRate {
    pub instance_id: String,
    /// `AUDUSD` — base AUD, quote USD.
    pub pair: String,
    pub date: String,
    pub rate: String,
    pub rate_micros: u64,
    /// Where it came from, e.g. `rba_f11`.
    pub source: String,
    pub imported_at: u64,
}

/// A `project` row — a job a finance instance bills one [`Client`] for.
/// Finance-only: every write path that creates or updates one rejects a
/// support instance via [`require_instance_kind`].
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: String,
    pub instance_id: String,
    /// The [`Client`] its invoices bill. Required. Changing it changes what
    /// its drafts bill; a finalized invoice froze its bill-to.
    pub client_id: String,
    pub name: String,
    /// Printed on its invoices, unless an invoice sets its own.
    pub reference: Option<String>,
    /// The GST-exclusive rate a new billable item on this project gets when
    /// it doesn't name one.
    pub default_unit_price_cents: Option<i64>,
    /// The [`Brand`] this project's invoices go out under; absent means the
    /// default brand (the instance's own settings).
    pub brand_id: Option<String>,
    /// Only ever written `true`; absent (`false`) is the default — same omit
    /// convention as `Instance::deleted`/`Instance::gst_registered`. Archiving
    /// hides a project from the default project list without deleting its
    /// billing history; there is no delete in v1.
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Every editable `project` attribute — `createProject`'s input and
/// `updateProject`'s full replace (which adds `archived`). Already trimmed
/// and validated; `None` means absent (create) or `REMOVE` (update).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ProjectFields {
    pub client_id: String,
    pub name: String,
    pub reference: Option<String>,
    pub default_unit_price_cents: Option<i64>,
    pub brand_id: Option<String>,
}

impl HasID for Project {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `project`. `Fields` is a full replace of every editable
/// attribute (`updateProject`'s write path, including `archived`) — there is
/// no delete in v1, so unlike `ticket`/`instance` there is no separate
/// soft-delete variant.
#[derive(Clone, Debug, PartialEq)]
pub enum ProjectUpdateShape<'a> {
    Fields {
        fields: &'a ProjectFields,
        archived: bool,
    },
}

/// A `billable_item` row — one line of work recorded against a [`Project`],
/// later collected onto an invoice. Money is integer throughout — see
/// `crate::finance::money`.
#[derive(Clone, Debug, PartialEq)]
pub struct BillableItem {
    pub id: String,
    /// Denormalised from the project so the instance-wide listing
    /// (`instance_id-date-index`) needs no join. Never changes: an item can't
    /// move between projects.
    pub instance_id: String,
    pub project_id: String,
    /// `YYYY-MM-DD`, always in exactly that form
    /// (`finance::validate_item_date`) — it is the listing GSIs' sort key,
    /// so the string order must be the date order.
    pub date: String,
    /// Trimmed, non-empty, ≤ 2000 chars, may be multi-line.
    pub description: String,
    /// Quantity × 100: `150` is 1.5. `0 < q ≤ 100_000_000`.
    pub quantity_hundredths: i64,
    /// GST-exclusive, `0 ≤ p ≤ 1_000_000_000`. Always positive for a
    /// discount, whose sign comes from [`Self::discount`].
    pub unit_price_cents: i64,
    /// What the quantity counts (`hrs`, `ea`, `m²`), printed after it.
    /// Never set on a discount. **`unit` is a DynamoDB reserved word** —
    /// aliased `#unit` in any expression.
    pub unit: Option<String>,
    /// A fixed-amount discount line: stored as `kind = "discount"` (absent
    /// for an ordinary charge), always quantity 1 with the discount as its
    /// unit price, and counted negative — see [`Self::amount_cents`].
    pub discount: bool,
    /// The invoice this item is on, if any — absent means unbilled.
    pub invoice_id: Option<String>,
    /// No GST is charged on this line even when the instance is
    /// GST-registered. Only ever written `true`.
    pub gst_free: bool,
    /// The expense this item re-bills, when it was made by `rebillExpense`.
    /// The expense carries the matching `billable_item_id`; both are written
    /// (and, on delete, cleared) in one transaction.
    pub source_expense_id: Option<String>,
    pub created_by_user_id: String,
    pub created_at: u64,
    pub updated_at: u64,
}

impl BillableItem {
    /// The line's signed amount in cents: quantity × unit price (round
    /// half-up), negative for a discount. Never stored, so it can't drift
    /// from its inputs.
    pub fn amount_cents(&self) -> i64 {
        let amount = crate::finance::money::line_amount_cents(
            self.quantity_hundredths,
            self.unit_price_cents,
        );
        if self.discount { -amount } else { amount }
    }
}

impl HasID for BillableItem {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `billable_item`. `Fields` is `updateBillableItem`'s
/// full replace of every editable attribute; `project_id`/`instance_id`/
/// `invoice_id` are never touched here.
#[derive(Clone, Debug, PartialEq)]
pub enum BillableItemUpdateShape<'a> {
    Fields {
        date: &'a str,
        description: &'a str,
        quantity_hundredths: i64,
        unit_price_cents: i64,
        unit: Option<&'a str>,
        discount: bool,
        gst_free: bool,
    },
}

/// A new billable item's fields — `create_billable_item`'s and
/// `rebill_expense`'s input, and the lines `create_invoice`/
/// `add_invoice_items` create directly on a draft.
#[derive(Clone, Debug, PartialEq)]
pub struct NewBillableItem<'a> {
    pub instance_id: &'a str,
    pub project_id: &'a str,
    pub date: &'a str,
    pub description: &'a str,
    pub quantity_hundredths: i64,
    pub unit_price_cents: i64,
    pub unit: Option<&'a str>,
    pub discount: bool,
    pub gst_free: bool,
    pub created_by_user_id: &'a str,
}

/// Which partition a billable-item listing reads: every item in an
/// instance (`instance_id-date-index`) or one project's
/// (`project_id-date-index`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BillableItemScope<'a> {
    Instance(&'a str),
    Project(&'a str),
}

/// The listing filter, applied as a DynamoDB `FilterExpression`:
/// `Unbilled` = `attribute_not_exists(invoice_id)`, `Billed` =
/// `attribute_exists(invoice_id)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BillableItemFilter {
    All,
    Unbilled,
    Billed,
}

/// Keyset cursor for a billable-item listing: `{date}:{id}`, shaped like
/// [`TicketCursor`]. Together with the listing's own scope (which supplies
/// the GSI hash key — `instance_id` or `project_id`), this is everything an
/// `ExclusiveStartKey` on either `*-date-index` needs: table key `id`, GSI
/// hash key, GSI sort key `date`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BillableItemCursor {
    pub date: String,
    pub id: String,
}

/// Forward-only (`first`/`after`), newest `date` first. `limit` is how many
/// matching rows to return at most — the resolver asks for one more than a
/// page to learn whether there's a next page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListBillableItemsPage {
    pub after: Option<BillableItemCursor>,
    pub limit: i32,
}

/// The line of the ATO's *Business and professional items* schedule (the
/// sole trader's business schedule on an individual return) an expense's
/// deduction is reported under. Only the expense labels a small
/// business actually uses are here — no wages, super, foreign-resident
/// withholding or payments to associated persons. Every
/// [`ExpenseCategory`] belongs to exactly one ([`ExpenseCategory::tax_label`]),
/// which is what lets the tax-year workbook total expenses the way the
/// schedule asks for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TaxLabel {
    CostOfSales,
    Contractors,
    LeaseExpenses,
    RentExpenses,
    InterestExpenses,
    MotorVehicle,
    RepairsMaintenance,
    AllOther,
}

impl TaxLabel {
    /// In the schedule's own order.
    pub const ALL: [Self; 8] = [
        Self::CostOfSales,
        Self::Contractors,
        Self::LeaseExpenses,
        Self::RentExpenses,
        Self::InterestExpenses,
        Self::MotorVehicle,
        Self::RepairsMaintenance,
        Self::AllOther,
    ];

    /// The schedule's wording — the same labels as the web app's
    /// `lib/expenses.ts`.
    pub fn label(self) -> &'static str {
        match self {
            Self::CostOfSales => "Cost of sales",
            Self::Contractors => "Contractor, sub-contractor and commission expenses",
            Self::LeaseExpenses => "Lease expenses",
            Self::RentExpenses => "Rent expenses",
            Self::InterestExpenses => "Interest expenses",
            Self::MotorVehicle => "Motor vehicle expenses",
            Self::RepairsMaintenance => "Repairs and maintenance",
            Self::AllOther => "All other expenses",
        }
    }
}

/// `expense.category`: one of a fixed list, built into the code rather than
/// configured per instance so totals stay comparable — see CLAUDE.md's
/// "Expenses" house rule. Stored as [`Self::as_str`]. Organised around the
/// ATO's business schedule: each category reports under exactly one
/// [`TaxLabel`], and the labels that are a single kind of spending are a
/// single category; only "All other expenses" is broken down further,
/// because that's where an accountant still wants to see what's what.
/// [`Self::VehicleKm`] is the one category with a different shape: a
/// cents-per-km trip ([`ExpenseDetail::VehicleKm`]) rather than a purchase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExpenseCategory {
    Materials,
    Subcontractors,
    Lease,
    Rent,
    Interest,
    VehicleFuel,
    VehicleKm,
    RepairsMaintenance,
    ToolsEquipment,
    Travel,
    MealsEntertainment,
    SoftwareSubscriptions,
    PhoneInternet,
    Utilities,
    OfficeSupplies,
    ProfessionalFees,
    Insurance,
    AdvertisingMarketing,
    BankFees,
    Training,
    LicencesMemberships,
    PostageFreight,
    Other,
}

impl ExpenseCategory {
    /// In picker order: grouped by [`TaxLabel`], in the schedule's order.
    pub const ALL: [Self; 23] = [
        Self::Materials,
        Self::Subcontractors,
        Self::Lease,
        Self::Rent,
        Self::Interest,
        Self::VehicleFuel,
        Self::VehicleKm,
        Self::RepairsMaintenance,
        Self::ToolsEquipment,
        Self::Travel,
        Self::MealsEntertainment,
        Self::SoftwareSubscriptions,
        Self::PhoneInternet,
        Self::Utilities,
        Self::OfficeSupplies,
        Self::ProfessionalFees,
        Self::Insurance,
        Self::AdvertisingMarketing,
        Self::BankFees,
        Self::Training,
        Self::LicencesMemberships,
        Self::PostageFreight,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Materials => "materials",
            Self::Subcontractors => "subcontractors",
            Self::Lease => "lease",
            Self::Rent => "rent",
            Self::Interest => "interest",
            Self::VehicleFuel => "vehicle_fuel",
            Self::VehicleKm => "vehicle_km",
            Self::RepairsMaintenance => "repairs_maintenance",
            Self::ToolsEquipment => "tools_equipment",
            Self::Travel => "travel",
            Self::MealsEntertainment => "meals_entertainment",
            Self::SoftwareSubscriptions => "software_subscriptions",
            Self::PhoneInternet => "phone_internet",
            Self::Utilities => "utilities",
            Self::OfficeSupplies => "office_supplies",
            Self::ProfessionalFees => "professional_fees",
            Self::Insurance => "insurance",
            Self::AdvertisingMarketing => "advertising_marketing",
            Self::BankFees => "bank_fees",
            Self::Training => "training",
            Self::LicencesMemberships => "licences_memberships",
            Self::PostageFreight => "postage_freight",
            Self::Other => "other",
        }
    }

    /// The stored string back to a category. `rent_utilities` was split
    /// into [`Self::Rent`] and [`Self::Utilities`]; a row written before
    /// that reads as utilities (the wider of the two), so it still loads.
    pub fn parse(s: &str) -> Option<Self> {
        if s == "rent_utilities" {
            return Some(Self::Utilities);
        }
        Self::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// Where the ATO's business schedule reports it.
    pub fn tax_label(self) -> TaxLabel {
        match self {
            Self::Materials => TaxLabel::CostOfSales,
            Self::Subcontractors => TaxLabel::Contractors,
            Self::Lease => TaxLabel::LeaseExpenses,
            Self::Rent => TaxLabel::RentExpenses,
            Self::Interest => TaxLabel::InterestExpenses,
            Self::VehicleFuel | Self::VehicleKm => TaxLabel::MotorVehicle,
            Self::RepairsMaintenance => TaxLabel::RepairsMaintenance,
            Self::ToolsEquipment
            | Self::Travel
            | Self::MealsEntertainment
            | Self::SoftwareSubscriptions
            | Self::PhoneInternet
            | Self::Utilities
            | Self::OfficeSupplies
            | Self::ProfessionalFees
            | Self::Insurance
            | Self::AdvertisingMarketing
            | Self::BankFees
            | Self::Training
            | Self::LicencesMemberships
            | Self::PostageFreight
            | Self::Other => TaxLabel::AllOther,
        }
    }

    /// What the CSV export and a re-billed line call it — the same labels
    /// as the web app's `lib/expenses.ts`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Materials => "Stock & materials for sale",
            Self::Subcontractors => "Contractors & subcontractors",
            Self::Lease => "Equipment & vehicle leases",
            Self::Rent => "Rent",
            Self::Interest => "Interest",
            Self::VehicleFuel => "Vehicle running costs",
            Self::VehicleKm => "Vehicle trip (cents per km)",
            Self::RepairsMaintenance => "Repairs & maintenance",
            Self::ToolsEquipment => "Small tools & equipment",
            Self::Travel => "Travel",
            Self::MealsEntertainment => "Meals & entertainment",
            Self::SoftwareSubscriptions => "Software & subscriptions",
            Self::PhoneInternet => "Phone & internet",
            Self::Utilities => "Utilities",
            Self::OfficeSupplies => "Office supplies",
            Self::ProfessionalFees => "Professional fees",
            Self::Insurance => "Insurance",
            Self::AdvertisingMarketing => "Advertising & marketing",
            Self::BankFees => "Bank & merchant fees",
            Self::Training => "Training & education",
            Self::LicencesMemberships => "Licences & memberships",
            Self::PostageFreight => "Postage & freight",
            Self::Other => "Other",
        }
    }
}

/// The shape-specific half of an expense. Which variant a row has is
/// decided by its category — [`ExpenseCategory::VehicleKm`] is always a
/// `VehicleKm`, every other category a `Purchase` — enforced by
/// `finance::expense::validate_expense_input`, the one constructor every
/// write path goes through.
#[derive(Clone, Debug, PartialEq)]
pub enum ExpenseDetail {
    /// Something bought, from a receipt.
    Purchase {
        supplier: String,
        /// GST-inclusive — what was actually paid. Stored as `total_cents`.
        total_cents: i64,
        /// The GST included in `total_cents`; absent for a GST-free purchase.
        gst_cents: Option<i64>,
        /// The share of the purchase that was for the business, `1..=99`;
        /// `None` (absent) means wholly for the business. Scales both the
        /// amount the reports count and the GST they claim.
        business_use_percent: Option<u32>,
        /// The GST was paid but can't be claimed back (entertainment, or
        /// bought before GST registration). Only ever written `true`.
        gst_not_claimable: bool,
        /// A depreciating asset — something durable (a laptop, a tool, a
        /// desk), not a running cost. Kept out of the expense totals: the
        /// accountant decides whether it's written off at once or
        /// depreciated, from the tax-year workbook's assets list. A capital
        /// purchase (G10) on the BAS. Stored as `asset`, only ever written
        /// `true`.
        asset: bool,
    },
    /// A business trip claimed by the ATO's cents-per-km method. Carries no
    /// GST. The amount is derived, never stored —
    /// [`crate::finance::vehicle::trip_amount_cents`].
    VehicleKm {
        distance_tenths_km: i64,
        /// Looked up from the ATO table by the trip's date at write time
        /// and stored, so a later table change never alters a saved trip.
        rate_cents_per_km: i64,
    },
}

/// Every editable attribute of an expense — `createExpense`'s input and
/// `updateExpense`'s full replace.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpenseFields {
    /// Optional — an expense need not belong to a project. Absent from the
    /// row (never `Null`) when unset, which is what keeps it out of the
    /// sparse `project_id-date-index`.
    pub project_id: Option<String>,
    /// `YYYY-MM-DD`, canonical — the listing GSIs' sort key, like
    /// `BillableItem::date`.
    pub date: String,
    pub category: ExpenseCategory,
    /// Optional for a purchase; required (the trip's business purpose) for
    /// a vehicle trip.
    pub description: Option<String>,
    pub detail: ExpenseDetail,
    /// The [`Brand`] this expense counts toward; absent means the default
    /// brand. Set directly, since an expense need not have a project.
    pub brand_id: Option<String>,
}

/// An `expense` row — money a finance instance spent, optionally against
/// one of its [`Project`]s. Never linked to an invoice.
#[derive(Clone, Debug, PartialEq)]
pub struct Expense {
    pub id: String,
    pub instance_id: String,
    pub fields: ExpenseFields,
    /// The billable item `rebillExpense` made from this expense, if any —
    /// set and cleared only together with that item's `source_expense_id`.
    /// An expense that has been re-billed can't be deleted.
    pub billable_item_id: Option<String>,
    /// Uploaded receipt files, oldest first, at most
    /// [`MAX_EXPENSE_RECEIPTS`]. Stored as one JSON string attribute
    /// (`receipts`), absent when empty.
    pub receipts: Vec<ExpenseReceipt>,
    /// Whoever logged it — for a vehicle trip, also whose 5,000 km running
    /// total it counts toward.
    pub created_by_user_id: String,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Most receipt files one expense may carry.
pub const MAX_EXPENSE_RECEIPTS: usize = 10;

/// A receipt file attached to an expense — stored under
/// `receipts/{instance_id}/{expense_id}/…` in the mail bucket. `id` is a
/// nanoid, unique within the expense — what `removeExpenseReceipt` names.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExpenseReceipt {
    pub id: String,
    pub s3_key: String,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
    pub uploaded_at: u64,
}

impl Expense {
    /// The GST included in what was paid: a purchase's `gst_cents`, or zero
    /// for a GST-free purchase and for every vehicle trip.
    pub fn gst_cents(&self) -> i64 {
        match &self.fields.detail {
            ExpenseDetail::Purchase { gst_cents, .. } => gst_cents.unwrap_or(0),
            ExpenseDetail::VehicleKm { .. } => 0,
        }
    }

    /// What the expense cost before GST.
    pub fn amount_ex_gst_cents(&self) -> i64 {
        self.total_cents() - self.gst_cents()
    }

    /// What the expense cost, in cents: the GST-inclusive amount paid for a
    /// purchase, or distance × rate for a trip.
    pub fn total_cents(&self) -> i64 {
        match &self.fields.detail {
            ExpenseDetail::Purchase { total_cents, .. } => *total_cents,
            ExpenseDetail::VehicleKm {
                distance_tenths_km,
                rate_cents_per_km,
            } => {
                crate::finance::vehicle::trip_amount_cents(*distance_tenths_km, *rate_cents_per_km)
            }
        }
    }

    /// The business share, `1..=100` — always 100 for a vehicle trip (its
    /// distance is already only the business kilometres).
    pub fn business_use_percent(&self) -> u32 {
        match &self.fields.detail {
            ExpenseDetail::Purchase {
                business_use_percent,
                ..
            } => business_use_percent.unwrap_or(100),
            ExpenseDetail::VehicleKm { .. } => 100,
        }
    }

    /// The business share of [`Self::total_cents`], rounded half-up.
    pub fn business_total_cents(&self) -> i64 {
        crate::finance::report::apportion(
            self.total_cents(),
            i64::from(self.business_use_percent()),
            100,
        )
    }

    /// The GST the business can claim back: none when the instance isn't
    /// registered for GST (`gst_registered`, [`Instance::gst_registered`])
    /// or the GST is marked not claimable, else the business share of
    /// [`Self::gst_cents`], rounded half-up.
    pub fn claimable_gst_cents(&self, gst_registered: bool) -> i64 {
        match &self.fields.detail {
            _ if !gst_registered => 0,
            ExpenseDetail::Purchase {
                gst_not_claimable: true,
                ..
            } => 0,
            _ => crate::finance::report::apportion(
                self.gst_cents(),
                i64::from(self.business_use_percent()),
                100,
            ),
        }
    }

    /// What the expense really cost the business: what was paid, less the
    /// GST claimed back on the BAS. That's the ex-GST amount for a
    /// GST-registered business's ordinary purchase, but the full amount
    /// when the business isn't registered or the GST can't be claimed
    /// (entertainment) — GST that never comes back is part of the cost.
    /// What re-billing passes on and what a project's expenses total.
    pub fn cost_cents(&self, gst_registered: bool) -> i64 {
        self.total_cents() - self.claimable_gst_cents(gst_registered)
    }

    /// The income-tax deduction: the business share of what was paid,
    /// less the GST claimed back on the BAS (claiming it twice would be
    /// double-dipping). For a business that isn't registered for GST that's
    /// the business share of the GST-inclusive amount; for a vehicle trip,
    /// distance × rate.
    ///
    /// For an [asset](Self::is_asset) it's the business share of its cost:
    /// what the accountant writes off or depreciates, not necessarily this
    /// year's deduction.
    pub fn deductible_cents(&self, gst_registered: bool) -> i64 {
        self.business_total_cents() - self.claimable_gst_cents(gst_registered)
    }

    /// Whether this purchase is a depreciating asset — see
    /// [`ExpenseDetail::Purchase::asset`]. Never true for a trip.
    pub fn is_asset(&self) -> bool {
        matches!(
            self.fields.detail,
            ExpenseDetail::Purchase { asset: true, .. }
        )
    }

    /// Whether this is a cents-per-km vehicle trip rather than a purchase.
    pub fn is_vehicle_trip(&self) -> bool {
        matches!(self.fields.detail, ExpenseDetail::VehicleKm { .. })
    }
}

impl HasID for Expense {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Which partition an expense listing reads — mirrors
/// [`BillableItemScope`]. `Project` reads the sparse
/// `project_id-date-index`, so an expense with no project never appears
/// in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpenseScope<'a> {
    Instance(&'a str),
    Project(&'a str),
}

/// Keyset cursor for an expense listing: `{date}:{id}` — the same shape,
/// for the same reason, as [`BillableItemCursor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpenseCursor {
    pub date: String,
    pub id: String,
}

/// Forward-only (`first`/`after`), newest `date` first — mirrors
/// [`ListBillableItemsPage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListExpensesPage {
    pub after: Option<ExpenseCursor>,
    pub limit: i32,
}

/// `invoice.status`. **Strictly one-way**: `Finalized` never reverts to
/// `Draft` — no void, no un-finalize, per CLAUDE.md's "Finance" house
/// rule. Afterward a finalized invoice only takes payments, credit notes
/// and sends, none of which change what it prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvoiceStatus {
    Draft,
    Finalized,
}

impl InvoiceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Finalized => "finalized",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "draft" => Some(Self::Draft),
            "finalized" => Some(Self::Finalized),
            _ => None,
        }
    }
}

/// An `invoice` row — a project's billable items collected for billing. See
/// CLAUDE.md's "Finance" house rule for the domain rules this shape
/// exists to support: `item_ids`/`version` back the transactional attach/
/// detach/finalize machinery in [`Handler`]'s `invoice` methods; everything
/// from `number` onward is `None` until [`Handler::finalize_invoice`] sets
/// it, once, forever.
#[derive(Clone, Debug, PartialEq)]
pub struct Invoice {
    pub id: String,
    pub instance_id: String,
    pub project_id: String,
    pub status: InvoiceStatus,
    /// Optimistic-concurrency counter. Bumped by every write that touches
    /// `item_ids` (`create_invoice`/`add_invoice_items`/
    /// `remove_invoice_items`) and by [`Handler::update_billable_item`] when
    /// editing an item that sits on this (draft) invoice — so a concurrent
    /// `finalize_invoice`, which conditions on the version it read, fails
    /// cleanly rather than freezing a snapshot that's already stale.
    pub version: u64,
    /// The authoritative set of items on this invoice. Absent (empty)
    /// attribute is a String Set's only way to be "empty" — see the
    /// omit-optional-attributes house rule.
    pub item_ids: Vec<String>,
    pub created_by_user_id: String,
    pub created_at: u64,
    pub updated_at: u64,
    /// The listing GSIs' sort key — see [`invoice_list_key`] and
    /// [`draft_list_key`]. Set when the draft is created and replaced at
    /// finalization, so lists run in issue-date order however the invoices
    /// were entered.
    pub list_key: String,
    /// A PO number or reference for this invoice alone, printed in place of
    /// its project's `reference`. Editable only on a draft.
    pub reference: Option<String>,
    /// Free text printed above the payment details. Editable only on a
    /// draft.
    pub notes: Option<String>,
    /// Assigned once, at finalization, from the per-instance
    /// `last_invoice_number` counter or an owner's explicit choice. Absent
    /// for a draft.
    pub number: Option<u32>,
    /// `number` as printed, in the instance's [`NumberFormat`] at
    /// finalization — frozen with the snapshot, so a later format change
    /// never relabels it. Absent for a draft.
    pub display_number: Option<String>,
    /// `YYYY-MM-DD`. Absent for a draft; set once, at finalization, never
    /// changed afterward.
    pub issue_date: Option<String>,
    /// Frozen JSON (`finance::snapshot::InvoiceSnapshot`) of everything the invoice prints — set once, at finalization.
    /// Absent for a draft, whose printable content is instead built live
    /// (`finance::snapshot::build_snapshot`) from the project/instance/
    /// items as they stand right now.
    pub snapshot: Option<String>,
    /// Denormalised from the snapshot so listing/sorting never needs to
    /// parse JSON. Absent for a draft.
    pub total_cents: Option<i64>,
    pub finalized_at: Option<u64>,
    pub finalized_by_user_id: Option<String>,
    /// `YYYY-MM-DD` the balance reached zero (by payments, credit notes or
    /// both — `finance::ledger::settled_date`); absent while anything is
    /// owed. Never printed on the invoice itself.
    pub settled_date: Option<String>,
    /// The S3 key of this invoice's rendered PDF, once
    /// `downloadInvoicePdf` has rendered it for the first time. Absent for
    /// a draft, and absent for a finalized invoice that has never been
    /// downloaded. Set exactly once, by [`Handler::set_invoice_pdf_key`] —
    /// rendering is deterministic from the frozen `snapshot`, so a
    /// concurrent double-render just overwrites this with the same key and
    /// identical bytes, never a real race. After a renderer change, `cli
    /// invoice regenerate-pdf` re-renders the object at this key in place.
    pub pdf_s3_key: Option<String>,
    /// `YYYY-MM-DD`. Absent for a draft; set once, at finalization (from
    /// `finalizeInvoice`'s `dueDate`, else issue date + the project's or
    /// instance's payment terms), and frozen into the snapshot too.
    pub due_date: Option<String>,
    /// GST in `total_cents`, denormalised from the snapshot like
    /// `total_cents` so reports never parse JSON. Absent for a draft.
    pub gst_cents: Option<i64>,
    /// Payments recorded against this (finalized) invoice, oldest first.
    /// Stored as one JSON string attribute (`payments`), absent when empty.
    pub payments: Vec<InvoicePayment>,
    /// Sum of every credit note issued against this invoice (GST-inclusive),
    /// and the GST part of it. Absent (zero) until the first credit note;
    /// written only by [`Handler::create_credit_note`]'s transaction.
    pub credited_cents: i64,
    pub credited_gst_cents: i64,
    /// When `sendInvoice` last mailed it, and to whom.
    pub sent_at: Option<u64>,
    pub sent_to: Vec<String>,
    /// The [`Brand`] it goes out under, from its project: written when the
    /// draft is created and again at finalization, after which it never
    /// changes. Absent means the default brand.
    pub brand_id: Option<String>,
}

impl HasID for Invoice {
    fn id(&self) -> &str {
        &self.id
    }
}

/// The `counter` row id that reserves invoice `number` in an instance:
/// `{instance_id}#invoice#{number}`. Written once, by the transaction that
/// finalizes the invoice taking that number, and never removed (finalized
/// invoices are permanent). Shares the table with the per-instance counter
/// rows (whose id is the bare instance id) because both are number
/// allocation; an instance id never contains `#`, so the two can't collide.
pub fn invoice_number_reservation_id(instance_id: &str, number: u32) -> String {
    format!("{instance_id}#invoice#{number}")
}

/// The credit-note counterpart of [`invoice_number_reservation_id`]:
/// `{instance_id}#credit_note#{number}`, written by every credit note's
/// issuing transaction.
pub fn credit_note_number_reservation_id(instance_id: &str, number: u32) -> String {
    format!("{instance_id}#credit_note#{number}")
}

/// The `list_key` of an issued document (a finalized invoice, or any credit
/// note): `{issue_date}#{number:010}`, so a listing read newest-first runs by
/// issue date and, within a day, by number.
pub fn issued_list_key(issue_date: &str, number: u32) -> String {
    format!("{issue_date}#{number:010}")
}

/// A draft invoice's `list_key`: `{created date}#draft#{created_at:012}`. On
/// its creation day it sorts above every invoice issued that day (`d` sorts
/// after the digits), so a new draft shows first.
pub fn draft_list_key(created_at: u64) -> String {
    let date = chrono::DateTime::from_timestamp(i64::try_from(created_at).unwrap_or(0), 0)
        .unwrap_or_default()
        .format("%Y-%m-%d");
    format!("{date}#draft#{created_at:012}")
}

impl Invoice {
    /// Every payment recorded against this invoice, summed.
    pub fn paid_cents(&self) -> i64 {
        self.payments.iter().map(|p| p.amount_cents).sum()
    }

    /// What the client still owes: total − credited − paid. Negative when
    /// more has been paid and credited than was invoiced (a refund is due).
    /// Zero for a draft.
    pub fn balance_cents(&self) -> i64 {
        match self.total_cents {
            Some(total) => total - self.credited_cents - self.paid_cents(),
            None => 0,
        }
    }

    /// Unsettled (no `settled_date`), with a due date before `today`
    /// (`YYYY-MM-DD`). A draft is never overdue.
    pub fn is_overdue(&self, today: &str) -> bool {
        self.status == InvoiceStatus::Finalized
            && self.settled_date.is_none()
            && self.due_date.as_deref().is_some_and(|d| d < today)
    }
}

/// One payment received against an invoice. `id` is a nanoid, unique within
/// the invoice — what `deleteInvoicePayment` names.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InvoicePayment {
    pub id: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// GST-inclusive cents received, > 0.
    pub amount_cents: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub recorded_by_user_id: String,
    pub recorded_at: u64,
}

/// A `credit_note` row — an adjustment note against one finalized invoice.
/// Like an invoice it is numbered (its own `last_credit_note_number`
/// sequence) and its printable content is frozen in `snapshot` at the moment
/// it is issued; unlike an invoice it has no draft stage and can never be
/// changed or deleted. See CLAUDE.md's "Credit notes" house rule.
#[derive(Clone, Debug, PartialEq)]
pub struct CreditNote {
    pub id: String,
    pub instance_id: String,
    pub invoice_id: String,
    /// Denormalised from the invoice so a project's figures need no join.
    pub project_id: String,
    pub number: u32,
    /// `number` as printed (`CN-001`), in the instance's [`NumberFormat`]
    /// at issue — frozen, like an invoice's.
    pub display_number: String,
    /// `YYYY-MM-DD`.
    pub issue_date: String,
    /// [`issued_list_key`] — the listing GSIs' sort key.
    pub list_key: String,
    pub reason: String,
    /// Frozen `finance::snapshot::InvoiceSnapshot` JSON, with its
    /// `credit_note` block set.
    pub snapshot: String,
    pub subtotal_cents: i64,
    pub gst_cents: i64,
    pub total_cents: i64,
    pub created_by_user_id: String,
    pub created_at: u64,
    pub pdf_s3_key: Option<String>,
    pub sent_at: Option<u64>,
    pub sent_to: Vec<String>,
    /// Copied from its invoice's `brand_id`. Absent means the default brand.
    pub brand_id: Option<String>,
}

impl HasID for CreditNote {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A new draft invoice — `create_invoice`'s input.
#[derive(Clone, Debug, PartialEq)]
pub struct NewInvoice<'a> {
    pub instance_id: &'a str,
    pub project_id: &'a str,
    /// Existing unbilled items to attach; see [`Handler::create_invoice`].
    pub item_ids: &'a [String],
    /// Lines entered directly on the draft, created already attached to it;
    /// see [`Handler::create_invoice`]. `item_ids` and `new_items` together
    /// are non-empty.
    pub new_items: &'a [NewBillableItem<'a>],
    pub created_by_user_id: &'a str,
    pub brand_id: Option<&'a str>,
    pub reference: Option<&'a str>,
    pub notes: Option<&'a str>,
}

/// What `finalize_invoice` freezes onto the row.
#[derive(Clone, Debug, PartialEq)]
pub struct FinalizeInvoice<'a> {
    pub number: u32,
    pub display_number: &'a str,
    pub issue_date: &'a str,
    pub due_date: &'a str,
    pub snapshot_json: &'a str,
    pub total_cents: i64,
    pub gst_cents: i64,
    pub finalized_by_user_id: &'a str,
    /// `SET` when `Some`, `REMOVE`d when `None` (the default brand).
    pub brand_id: Option<&'a str>,
}

// ── broadcast ─────────────────────────────────────────────────────────────

/// What happened when a broadcast recipient's copy was handed to the mail
/// provider — written by the worker (`broadcast_send::run_batch`), one
/// recipient at a time (`Suppressed` by `sendBroadcast`, up front).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BroadcastSendStatus {
    /// Not attempted yet — waiting for a later batch.
    Pending,
    /// Claimed by a batch ([`Handler::claim_broadcast_recipient`]) and being
    /// sent. Normally replaced within seconds by `Sent`/`Failed`; one that
    /// stays here was cut short mid-send (a crash or timeout) and is never
    /// retried, because the mail may already have gone out.
    Sending,
    /// Accepted by the provider.
    Sent,
    /// Refused by the provider at send time; see `BroadcastRecipient::error`.
    Failed,
    /// Never sent: the address is on the `email_suppression` list (a past
    /// hard bounce or complaint); `BroadcastRecipient::error` says which.
    Suppressed,
}

impl BroadcastSendStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Suppressed => "suppressed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "sending" => Some(Self::Sending),
            "sent" => Some(Self::Sent),
            "failed" => Some(Self::Failed),
            "suppressed" => Some(Self::Suppressed),
            _ => None,
        }
    }
}

/// What the mail provider reported *after* accepting a message, for one
/// recipient — from SES event publishing (`ses_events`). Recorded for
/// broadcast recipients (`broadcast_events`) and for the recipients of
/// customer-facing ticket mail (`ticket_delivery`), never by the sender
/// itself, so a send-time write and an event write can't overwrite each
/// other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryStatus {
    Delayed,
    Delivered,
    Bounced,
    Rejected,
    Complained,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delayed => "delayed",
            Self::Delivered => "delivered",
            Self::Bounced => "bounced",
            Self::Rejected => "rejected",
            Self::Complained => "complained",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "delayed" => Some(Self::Delayed),
            "delivered" => Some(Self::Delivered),
            "bounced" => Some(Self::Bounced),
            "rejected" => Some(Self::Rejected),
            "complained" => Some(Self::Complained),
            _ => None,
        }
    }

    /// Delivery status only ever moves forward: an update is applied only
    /// when its rank is `>=` the stored one (`delivery_rank`). Events arrive
    /// out of order — a `DeliveryDelay` can land after the final `Bounce` —
    /// and a late, less-final event must not hide the outcome. A complaint
    /// comes after a delivery, so it outranks one.
    pub fn rank(self) -> u8 {
        match self {
            Self::Delayed => 1,
            Self::Delivered => 2,
            Self::Bounced | Self::Rejected => 3,
            Self::Complained => 4,
        }
    }
}

/// One entry in `broadcast.recipients` — a DynamoDB list of maps, updated in
/// place by index (`recipients[i].…`). Every `Option` is omitted from the
/// map when `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BroadcastRecipient {
    pub email: String,
    pub send_status: BroadcastSendStatus,
    /// The provider's message id (`<…@region.amazonses.com>`), once sent.
    pub provider_message_id: Option<String>,
    /// Why the send failed (`Failed`), or why it was skipped (`Suppressed`).
    pub error: Option<String>,
    pub delivery_status: Option<DeliveryStatus>,
    /// Human-readable detail from the provider: the bounce type and
    /// diagnostic code, the complaint feedback type, the reject reason.
    pub delivery_detail: Option<String>,
    pub delivery_updated_at: Option<u64>,
    /// When SES first saw this copy opened / a link in it clicked — see
    /// [`Engagement`]. Independent of `delivery_status`.
    pub first_opened_at: Option<u64>,
    pub first_clicked_at: Option<u64>,
}

impl BroadcastRecipient {
    pub fn pending(email: impl Into<String>) -> Self {
        Self {
            email: email.into(),
            send_status: BroadcastSendStatus::Pending,
            provider_message_id: None,
            error: None,
            delivery_status: None,
            delivery_detail: None,
            delivery_updated_at: None,
            first_opened_at: None,
            first_clicked_at: None,
        }
    }
}

/// A `broadcast` row: one announcement email sent from a support instance to
/// a list of addresses, one copy each. See CLAUDE.md's "Broadcasts" entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Broadcast {
    pub id: String,
    pub instance_id: String,
    pub created_by_user_id: String,
    pub created_at: u64,
    pub from_address: String,
    pub from_name: String,
    pub reply_to: String,
    pub subject: String,
    /// The plain-text body. For an HTML broadcast, the `text/plain`
    /// alternative the owner wrote — empty (and not stored) when they didn't,
    /// in which case one is derived from the HTML at build time
    /// (`broadcast_html::html_to_text`).
    pub body_text: String,
    /// An HTML broadcast's body, already processed by
    /// `broadcast_html::process` (sanitized, images rewritten to their hosted
    /// URLs). `None` for a plain-text broadcast. At most
    /// `broadcast_html::MAX_HTML_BYTES`, so the row stays well inside
    /// DynamoDB's 400 KB item limit alongside every recipient's status.
    pub body_html: Option<String>,
    /// A draft: saved, editable, test-sendable, and not queued — no batch
    /// job exists for it, and every recipient is `pending`. Stored as
    /// `status = "draft"`, absent once sent (and on every broadcast written
    /// before drafts existed). `sendBroadcastDraft` flips it, once.
    pub draft: bool,
    /// When a test copy of this draft was last sent (`sendBroadcastTest`).
    /// Removed whenever the draft is saved again, since that test no longer
    /// shows what would go out.
    pub last_test_sent_at: Option<u64>,
    pub recipients: Vec<BroadcastRecipient>,
    /// The batch chain's position: the `seq` of the next
    /// `queue::Job::BroadcastBatch` expected. A job whose `seq` is below it
    /// is a duplicate delivery and is dropped. Absent (0) on rows written
    /// before background sending existed.
    pub send_seq: u64,
    /// When the next batch is due (epoch seconds). Present exactly while the
    /// broadcast is still sending; removed by the batch that finds nothing
    /// left `Pending`.
    pub next_batch_at: Option<u64>,
}

impl Broadcast {
    /// Still sending — see [`Broadcast::next_batch_at`].
    pub fn in_progress(&self) -> bool {
        self.next_batch_at.is_some()
    }
}

impl HasID for Broadcast {
    fn id(&self) -> &str {
        &self.id
    }
}

/// The send-time half of a recipient's status — see
/// [`Handler::set_broadcast_send_result`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BroadcastSendResult {
    pub status: BroadcastSendStatus,
    pub provider_message_id: Option<String>,
    pub error: Option<String>,
}

/// The provider-reported half of a recipient's status — see
/// [`Handler::set_broadcast_delivery`] and
/// [`Handler::record_message_delivery`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryUpdate {
    pub status: DeliveryStatus,
    pub detail: Option<String>,
    pub at: u64,
}

/// An SES engagement event: the open-tracking pixel loaded, or a tracked
/// link followed. Recorded as the *first* time each happened — kept apart
/// from [`DeliveryStatus`], since a message is opened *after* it is
/// delivered, not instead of it. Approximate by nature: some mail apps load
/// every image up front (Apple Mail Privacy Protection — an "open" nobody
/// read), others block images (a read with no open).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engagement {
    Open,
    Click,
}

impl Engagement {
    /// The attribute recording the first time it happened.
    pub fn first_at_attribute(self) -> &'static str {
        match self {
            Self::Open => "first_opened_at",
            Self::Click => "first_clicked_at",
        }
    }
}

/// One `message_delivery` row: what SES reported for one recipient of one
/// customer-facing ticket message. Keyed `{ses_message_id}#{email}` — SES's
/// own message id, not the `ticket_message` row id, because an event names
/// the SES id and the ticket (by tag) and nothing else, so the write is a
/// plain upsert by primary key — see `ticket_delivery`. Listed per ticket via
/// `ticket_id-index`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageDelivery {
    pub ticket_id: String,
    /// SES's bare message id — the part of `ticket_message.rfc_message_id`
    /// between `<` and `@` ([`ses_message_id_from_rfc`]).
    pub ses_message_id: String,
    /// Lowercased.
    pub email: String,
    pub status: DeliveryStatus,
    pub detail: Option<String>,
    pub updated_at: u64,
}

/// The engagement row of one customer-facing ticket message, keyed by the
/// bare `{ses_message_id}` (no `#email`). Per message, not per recipient: a
/// ticket message goes out as one SES message to every To/Cc address, so
/// they share one tracking pixel and one set of tracked links, and SES can't
/// say which of them opened or clicked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageEngagement {
    pub ticket_id: String,
    pub ses_message_id: String,
    pub first_opened_at: Option<u64>,
    pub first_clicked_at: Option<u64>,
}

/// A `message_delivery` row of either shape — what
/// [`Handler::list_message_deliveries`] returns. An engagement row is the
/// one without an `email`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageDeliveryRow {
    Recipient(MessageDelivery),
    Engagement(MessageEngagement),
}

/// The bare SES message id inside a stored `rfc_message_id`
/// (`<{id}@{region}.amazonses.com>`), or `None` for anything else — an
/// inbound message's own id, say.
pub fn ses_message_id_from_rfc(rfc_message_id: &str) -> Option<&str> {
    let inner = rfc_message_id.trim().strip_prefix('<')?.strip_suffix('>')?;
    let (id, domain) = inner.split_once('@')?;
    (domain.ends_with(".amazonses.com") && !id.is_empty()).then_some(id)
}

/// Which partition a credit-note listing reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreditNoteScope<'a> {
    Instance(&'a str),
    Invoice(&'a str),
}

/// Keyset cursor for a credit-note listing — same shape as [`InvoiceCursor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreditNoteCursor {
    pub list_key: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListCreditNotesPage {
    pub after: Option<CreditNoteCursor>,
    pub limit: i32,
}

/// Which partition an invoice listing reads — mirrors
/// [`BillableItemScope`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvoiceScope<'a> {
    Instance(&'a str),
    Project(&'a str),
}

/// `invoices`' filter. `Unpaid`/`Paid`/`Overdue` all imply `Finalized` — a
/// draft has no paid status. `Overdue` is unpaid with a `due_date` before
/// `today` (`YYYY-MM-DD`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvoiceListFilter {
    All,
    Draft,
    Unpaid,
    Paid,
    Overdue { today: String },
}

/// Keyset cursor for an invoice listing: `{list_key}:{id}`, mirroring
/// [`BillableItemCursor`]/[`TicketCursor`]. A `list_key` never contains `:`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvoiceCursor {
    pub list_key: String,
    pub id: String,
}

/// Forward-only (`first`/`after`), newest `list_key` first — mirrors
/// [`ListBillableItemsPage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListInvoicesPage {
    pub after: Option<InvoiceCursor>,
    pub limit: i32,
}

/// `inbound_address.kind`: whether a row matches one exact address or every
/// address at a domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressKind {
    Exact,
    Wildcard,
}

impl AddressKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Wildcard => "wildcard",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "exact" => Some(Self::Exact),
            "wildcard" => Some(Self::Wildcard),
            _ => None,
        }
    }
}

/// An `inbound_address` row. Hash key is `address` itself (lowercased, or a
/// `*@domain` wildcard) — see `SCHEMA.md` for why: inbound-mail routing
/// (`crate::inbound::routing`) does a direct `GetItem` on the normalized
/// recipient, so making the address the key turns routing into a `GetItem`
/// instead of a `Query`.
#[derive(Clone, Debug, PartialEq)]
pub struct InboundAddress {
    pub address: String,
    pub instance_id: String,
    pub kind: AddressKind,
    pub created_at: u64,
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
/// [`Handler::update_membership_notification_settings`]'s input. `None`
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
/// [`Handler::put_webauthn_state`]'s doc comment for how `user_id` and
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

/// `ticket.status` — the un-composited form of `instance_status`'s suffix. Kept
/// alongside the composite marker attributes because resolvers read `status`
/// directly far more often than they need the composite (see `SCHEMA.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketStatus {
    Open,
    Closed,
    Deleted,
}

impl TicketStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Deleted => "deleted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "open" => Some(Self::Open),
            "closed" => Some(Self::Closed),
            "deleted" => Some(Self::Deleted),
            _ => None,
        }
    }
}

/// The desired state of `ticket`'s three sparse composite marker attributes —
/// `instance_status`, `instance_visible`, `instance_assignee` — for a given
/// `(instance_id, status, assignee_user_id)`. `Some(value)` means the write
/// path must `SET` the attribute to `value`; `None` means it must `REMOVE` it
/// (never write `AttributeValue::Null` — see `CLAUDE.md`'s house rule and
/// `SCHEMA.md`'s "Known issues" callout on why a GSI hash key attribute must
/// be *absent*, not null, for a row to drop out of that index).
///
/// This is the single place that decides what the three markers *should* be.
/// [`crate::dynamodb::Handler::create_ticket`] and its `update_ticket`
/// (`TicketUpdateShape::SetStatusAndAssignee`) both build their `UpdateItem`/
/// `PutItem` calls from this function's output rather than each computing
/// their own — the bug this project is most worried about (per the build
/// plan) is exactly two write paths disagreeing about when a marker should be
/// present, and having only one function decide closes that off structurally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketMarkers {
    /// Always present: `"{instance_id}#{status}"`.
    pub instance_status: String,
    /// `Some("{instance_id}")` unless `status == Deleted`.
    pub instance_visible: Option<String>,
    /// `Some("{instance_id}#{assignee_user_id}")` only when assigned *and*
    /// `status != Deleted` — a deleted ticket carries no assignee marker
    /// regardless of whether `assignee_user_id` was passed, since "assigned
    /// to me" must never surface a deleted ticket.
    pub instance_assignee: Option<String>,
}

pub fn compute_ticket_markers(
    instance_id: &str,
    status: TicketStatus,
    assignee_user_id: Option<&str>,
) -> TicketMarkers {
    let instance_status = format!("{instance_id}#{}", status.as_str());
    if status == TicketStatus::Deleted {
        return TicketMarkers {
            instance_status,
            instance_visible: None,
            instance_assignee: None,
        };
    }
    TicketMarkers {
        instance_status,
        instance_visible: Some(instance_id.to_string()),
        instance_assignee: assignee_user_id.map(|uid| format!("{instance_id}#{uid}")),
    }
}

/// The `[#{slug}-{number}]` subject tag inbound-mail threading (step 7) looks
/// for, and outbound mail (step 6) stamps onto every `Subject:` header. Pure
/// and unit-tested here since both later steps depend on this exact format
/// staying stable.
pub fn ticket_subject_tag(slug: &str, number: u64) -> String {
    format!("[#{slug}-{number}]")
}

/// A `ticket` row. See `SCHEMA.md` for the full attribute-by-attribute
/// rationale, especially the three composite marker attributes
/// (`instance_status`/`instance_visible`/`instance_assignee`), which are
/// *not* fields of this struct — they exist purely as sparse GSI keys and are
/// recomputed from `status`/`assignee_user_id` by [`compute_ticket_markers`]
/// whenever a write needs them, never stored/read as ordinary data here.
#[derive(Clone, Debug, PartialEq)]
pub struct Ticket {
    pub id: String,
    pub instance_id: String,
    /// Per-instance sequential number, allocated once via
    /// [`Handler::increment_ticket_counter`]'s atomic `ADD` — never
    /// read-then-written. See `SCHEMA.md`'s "Known issues" register.
    pub number: u64,
    pub subject: String,
    pub status: TicketStatus,
    pub requester_emails: Vec<String>,
    pub cc_emails: Vec<String>,
    pub assignee_user_id: Option<String>,
    /// Opaque 16-char token embedded in outbound `Reply-To` as `+t{reply_token}`
    /// (step 6) and read back out of an inbound `+tag` recipient (step 7) for
    /// threading. Minted once at creation, never rotated.
    pub reply_token: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub last_activity_at: u64,
    /// Denormalised: true once any message on this ticket carries an
    /// attachment. Exists so a list row can show a paperclip without reading
    /// every message of every ticket on the page — which is one extra query
    /// per row, on the screen agents look at most. Never cleared: an
    /// attachment that existed is a fact about the thread's history.
    pub has_attachments: bool,
}

impl HasID for Ticket {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `ticket`. **`SetStatusAndAssignee` is the only variant
/// allowed to touch any of the three composite marker attributes**, and it
/// always recomputes all three together (via [`compute_ticket_markers`]) in a
/// single `UpdateItem` — every call site that changes status (open/close/
/// delete/restore) or assignee (assign/unassign) goes through this one
/// variant, passing through whichever of the two it isn't changing. This is
/// deliberate: a write path that updated `instance_status` in one call and
/// `instance_assignee` in a separate one would reintroduce the exact race
/// `SCHEMA.md`'s "Known issues" register warns about (a crash between the two
/// calls leaving the markers inconsistent) — collapsing every marker-affecting
/// write into this single variant makes that structurally impossible.
///
/// The remaining variants never touch the markers, only ordinary fields, and
/// still bump `updated_at`/`last_activity_at` — any write to a ticket counts
/// as activity for the "newest activity first" ordering the listing GSIs use.
#[derive(Clone, Debug, PartialEq)]
pub enum TicketUpdateShape<'a> {
    SetStatusAndAssignee {
        instance_id: &'a str,
        status: TicketStatus,
        /// The *desired* assignee after this write — pass the ticket's
        /// current assignee unchanged for a pure status transition, or the
        /// current status unchanged for a pure assignment change.
        assignee_user_id: Option<&'a str>,
        now: u64,
    },
    AddRequester {
        email: &'a str,
        now: u64,
    },
    RemoveRequester {
        email: &'a str,
        now: u64,
    },
    AddCc {
        email: &'a str,
        now: u64,
    },
    RemoveCc {
        email: &'a str,
        now: u64,
    },
    /// Bump `updated_at`/`last_activity_at` only — a new message (reply/note)
    /// landed on the ticket with no status or assignee change.
    Touch {
        now: u64,
    },
    /// Record that this ticket has at least one attachment somewhere in its
    /// thread. Idempotent, and one-way: see [`Ticket::has_attachments`].
    MarkHasAttachments,
}

/// Keyset pagination cursor for a ticket listing: `{last_activity_at}:{id}`,
/// mirroring seslogin's `PeriodCursor`. `last_activity_at` first (the sort
/// key every listing GSI shares) so ties on it still resolve deterministically
/// via `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketCursor {
    pub last_activity_at: u64,
    pub id: String,
}

/// Which of the three listing GSIs a `list_tickets` call queries, and any
/// extra non-key filter it needs. Maps directly to the four `TicketStatusFilter`
/// values the GraphQL layer exposes:
///
/// - `OPEN`/`CLOSED`/`DELETED` (owner-only, enforced in the resolver, not
///   here) → `Status(_)`, the `instance_status-last_activity_at-index`.
/// - `ALL` → `Visible`, the `instance_visible-last_activity_at-index` (every
///   non-deleted ticket).
/// - `assignedTo` set (regardless of `status`) → `AssignedTo`, the
///   `instance_assignee-last_activity_at-index`, which is itself sparse to
///   assigned + non-deleted tickets; an additional `status` narrows further
///   via a `FilterExpression` (not a key condition — DynamoDB allows only one
///   index per query).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TicketListFilter {
    Status(TicketStatus),
    Visible,
    AssignedTo {
        user_id: String,
        status: Option<TicketStatus>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListTicketsPage {
    pub after: Option<TicketCursor>,
    pub before: Option<TicketCursor>,
    pub limit: i32,
    /// `true` for the default "newest activity first" order.
    pub descending: bool,
}

/// The answer to [`Handler::claim_processed_message`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboundClaim {
    /// This caller holds the claim. The ids are what the ticket (if the
    /// message opens one) and the message row must be created under; they are
    /// the same for every attempt at one SES message.
    Claimed {
        ticket_id: String,
        message_id: String,
    },
    /// Another attempt holds the claim and may still be working.
    InFlight,
    /// The message has already been dealt with.
    Done,
}

/// `ticket_message.kind`. `Note` rows are internal-only: never emailed, and
/// filtered out of any requester-visible resolver (enforced in
/// `graphql::query::Ticket::messages`, not only in the web UI).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketMessageKind {
    Inbound,
    Reply,
    Note,
    System,
}

impl TicketMessageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Reply => "reply",
            Self::Note => "note",
            Self::System => "system",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "inbound" => Some(Self::Inbound),
            "reply" => Some(Self::Reply),
            "note" => Some(Self::Note),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

/// One `ticket_message.attachments` entry — populated by inbound-mail
/// storage and by `replyToTicket`'s `attachmentKeys` (both step 7), via
/// `TicketMessageUpdateShape::SetAttachments`. See `SCHEMA.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub s3_key: String,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
}

/// A `ticket_message` row. See `SCHEMA.md` for the full rationale, especially
/// why `author_user_id`/`from_email` and `body_text`/`body_html` are each
/// mutually-optional-but-usually-one-present pairs rather than a single
/// tagged field.
#[derive(Clone, Debug, PartialEq)]
pub struct TicketMessage {
    pub id: String,
    pub ticket_id: String,
    pub kind: TicketMessageKind,
    /// Present for `reply`/`note`; absent for `inbound`/`system`.
    pub author_user_id: Option<String>,
    /// Present for `inbound`; absent otherwise.
    pub from_email: Option<String>,
    pub to_emails: Vec<String>,
    pub cc_emails: Vec<String>,
    pub body_text: Option<String>,
    pub body_html: Option<String>,
    /// SES's rewritten `Message-ID` once this message is actually sent (step
    /// 6) or the id an inbound message arrived with (step 7). Absent until
    /// [`Handler::update_ticket_message`]'s `SetRfcMessageId` lands it — the
    /// row is always created first (see `graphql::mutations::reply_to_ticket`),
    /// before the send even happens, so this is genuinely absent, not just
    /// unset-by-convention, for a reply that hasn't gone out yet or whose
    /// send failed.
    pub rfc_message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    /// See [`Attachment`]'s doc comment — always empty as of this step.
    pub attachments: Vec<Attachment>,
    /// Present only on `inbound` rows, pointing at the raw MIME in S3 (step 7).
    pub raw_s3_key: Option<String>,
    pub created_at: u64,
}

impl HasID for TicketMessage {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `ticket_message`. Only `rfc_message_id` is ever
/// updated after creation — every other attribute is fixed at
/// [`Handler::create_ticket_message`] time — because it's the one thing
/// that can't be known until *after* the row exists: a reply is persisted
/// first, then sent, then (only on success) stamped with the id SES
/// returned. See `graphql::mutations::reply_to_ticket`'s doc comment for
/// why the row is never rolled back when the send itself fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TicketMessageUpdateShape<'a> {
    SetRfcMessageId {
        rfc_message_id: &'a str,
    },
    /// Stamp the raw MIME's S3 key onto an `inbound` row. Set after the row
    /// is created for the same reason `rfc_message_id` is: the pipeline
    /// creates the row, then stores the raw bytes (or, for the Lambda, has
    /// already relied on SES having stored them, and only needs to record
    /// the key), so this can't be known at `create_ticket_message` time
    /// without reordering the pipeline in a way that would leave a
    /// half-written row on a storage failure.
    SetRawS3Key {
        raw_s3_key: &'a str,
    },
    /// Stamp the final `{s3_key, filename, content_type, size}` list onto a
    /// message once every attachment has been uploaded (inbound) or moved
    /// out of `pending/` (`replyToTicket`) — see [`Attachment`]'s doc
    /// comment. An empty slice `REMOVE`s the attribute per the
    /// omit-optional-attributes house rule.
    SetAttachments {
        attachments: &'a [Attachment],
    },
}

/// `Sync` is required so a `&impl Handler` (including the erased handle returned by
/// [`crate::app::HasDb::db`]) can be held across `.await` inside the `Send` futures
/// the GraphQL/Poem stack builds. Both implementors ([`crate::dynamodb::Handler`],
/// [`crate::mockdb::Handler`]) are already `Sync`.
///
/// Every method here follows the RPITIT style already used by
/// [`crate::mail::Handler`]: `fn foo(&self, ...) -> impl Future<Output = Result<T>> + Send`,
/// not `async_trait`.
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

/// Validate a candidate instance slug's *format*: lowercase ASCII letters,
/// digits and hyphens only, non-empty, no leading/trailing hyphen, capped at
/// a sane length (DNS-label-sized, since a slug also has to look reasonable
/// in a URL path segment and in a `[#{slug}-{number}]` subject tag).
///
/// This checks format only — whether the slug is already *taken* is a
/// separate, deliberately racy pre-check (`get_instance_id_by_slug`; see
/// [`Handler::create_instance`]'s doc comment for why). Shared by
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
    Ok(())
}

/// Trim, lowercase, and shape-check a user's email address (exactly one `@`,
/// non-empty local and domain parts). The one normalizer for every entry point
/// that writes or looks up a `user.email` or a `login_code` key — run it once at
/// the boundary and use the result for every read and write after, which is
/// what makes user-email matching case-insensitive. See `SCHEMA.md`'s `user`
/// table for the invariant. Kept separate from `normalize_ticket_email` in
/// `graphql/mutations.rs` so either can change without the other following.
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

pub trait Handler: Sync {
    // ── instance ──────────────────────────────────────────────────────────
    fn get_instances<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Instance>>>> + Send;
    /// Resolve a slug to its instance id via `slug-index`, collapsed through
    /// [`at_most_one`]. Slug uniqueness is enforced at the application layer
    /// (DynamoDB only enforces uniqueness on the primary key) — see
    /// [`Handler::create_instance`]'s doc comment and `SCHEMA.md`'s known-issues
    /// register for the race this leaves open.
    fn get_instance_id_by_slug(
        &self,
        slug: &str,
    ) -> impl Future<Output = Result<Option<String>>> + Send;
    /// Create an instance. Callers (the GraphQL layer, the CLI) are expected to
    /// call [`Handler::get_instance_id_by_slug`] first and reject a taken slug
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

    // ── inbound_address ──────────────────────────────────────────────────────
    /// `address` must already be normalized (lowercased; `*@domain` for a
    /// wildcard) — see `crate::inbound::routing` for the normalization/
    /// classification logic callers are expected to run first.
    fn create_inbound_address(
        &self,
        address: &str,
        instance_id: &str,
        kind: AddressKind,
    ) -> impl Future<Output = Result<InboundAddress>> + Send;
    fn get_inbound_address(
        &self,
        address: &str,
    ) -> impl Future<Output = Result<Option<InboundAddress>>> + Send;
    fn delete_inbound_address(&self, address: &str) -> impl Future<Output = Result<()>> + Send;
    fn list_inbound_addresses_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<InboundAddress>>> + Send;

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
    /// [`at_most_one`] — unlike seslogin's raw `Vec<String>`, callers here get a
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
    /// [`Handler::list_instances`]: `user` has no listing GSI (only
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
    fn put_login_code(
        &self,
        email: &str,
        code_hash: &str,
        expires_at: u64,
        now: u64,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_login_code(&self, email: &str)
    -> impl Future<Output = Result<Option<LoginCode>>> + Send;
    fn delete_login_code(&self, email: &str) -> impl Future<Output = Result<()>> + Send;
    fn increment_login_code_attempts(&self, email: &str)
    -> impl Future<Output = Result<()>> + Send;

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

    // ── api_token ─────────────────────────────────────────────────────────
    /// `id` is supplied by the caller (`auth::issue_api_token`), not
    /// generated here — unlike every other `create_*` method, which mints
    /// its own id, this one needs to mint the id *first* so it can be
    /// embedded in the returned token string before the row exists. The
    /// `attribute_not_exists(id)` condition guards against the same
    /// astronomically-unlikely nanoid collision `create_instance` documents,
    /// not against a real caller race.
    fn create_api_token(
        &self,
        id: &str,
        instance_id: &str,
        name: &str,
        token_hash: &str,
        created_by_user_id: &str,
    ) -> impl Future<Output = Result<ApiToken>> + Send;
    /// A consistent `GetItem` by id — see [`ApiToken`]'s doc comment for why
    /// this table has no `token_hash` GSI to look up by instead.
    fn get_api_token(&self, id: &str) -> impl Future<Output = Result<Option<ApiToken>>> + Send;
    /// The management list (`Instance.apiTokens`) — every token for one
    /// instance, via `instance_id-index`.
    fn list_api_tokens_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<ApiToken>>> + Send;
    fn update_api_token(
        &self,
        id: &str,
        change: ApiTokenUpdateShape<'_>,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Hard delete — nothing else in the schema references an `api_token`
    /// row, so unlike a ticket or an instance there is no soft-delete
    /// marker to set instead.
    fn delete_api_token(&self, id: &str) -> impl Future<Output = Result<()>> + Send;

    // ── client ────────────────────────────────────────────────────────────
    fn create_client(
        &self,
        instance_id: &str,
        fields: &ClientFields,
    ) -> impl Future<Output = Result<Client>> + Send;
    fn get_clients<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Client>>>> + Send;
    /// Every client of one instance, via `instance_id-index` — unpaginated,
    /// like [`Self::list_projects_by_instance`].
    fn list_clients_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<Client>>> + Send;
    /// Full replace of every editable attribute plus `archived` (`SET` when
    /// `true`, `REMOVE`d when `false`), conditioned on `attribute_exists(id)`.
    fn update_client(
        &self,
        id: &str,
        fields: &ClientFields,
        archived: bool,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── household_person ─────────────────────────────────────────────────
    fn create_household_person(
        &self,
        instance_id: &str,
        fields: &HouseholdPersonFields,
    ) -> impl Future<Output = Result<HouseholdPerson>> + Send;
    fn get_household_people<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdPerson>>>> + Send;
    /// Every person of one instance, via `instance_id-index` — unpaginated:
    /// a family is a handful of rows.
    fn list_household_people_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdPerson>>> + Send;
    /// Full replace plus `archived` (`SET` when `true`, `REMOVE`d when
    /// `false`), conditioned on `attribute_exists(id)`.
    fn update_household_person(
        &self,
        id: &str,
        fields: &HouseholdPersonFields,
        archived: bool,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── household_account ────────────────────────────────────────────────
    fn create_household_account(
        &self,
        instance_id: &str,
        fields: &HouseholdAccountFields,
    ) -> impl Future<Output = Result<HouseholdAccount>> + Send;
    fn get_household_accounts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdAccount>>>> + Send;
    /// Every account of one instance, via `instance_id-index` — unpaginated,
    /// like [`Self::list_household_people_by_instance`].
    fn list_household_accounts_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdAccount>>> + Send;
    /// Full replace, conditioned on `attribute_exists(id)`.
    fn update_household_account(
        &self,
        id: &str,
        fields: &HouseholdAccountFields,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── household imports ────────────────────────────────────────────────
    /// Write a new `Importing` batch and its file reservation
    /// (`{account_id}#file#{sha256}`) in one transaction. `Exists(batch_id)`
    /// when that file was already imported into the account.
    fn create_household_import_batch(
        &self,
        batch: &HouseholdImportBatch,
    ) -> impl Future<Output = Result<BatchCreate>> + Send;
    fn get_household_import_batches<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdImportBatch>>>> + Send;
    /// Every batch of an instance, newest first (`instance_id-created_at-index`).
    fn list_household_import_batches_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdImportBatch>>> + Send;
    /// Mark a batch `Complete` with its result.
    fn complete_household_import_batch(
        &self,
        id: &str,
        result: &ImportBatchResult,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Upsert raw rows (deterministic ids, so a resumed import rewrites the
    /// same rows).
    fn put_household_raw_rows(
        &self,
        rows: &[HouseholdRawRow],
    ) -> impl Future<Output = Result<()>> + Send;
    /// A batch's raw rows in file order (`batch_id-line_no-index`).
    fn list_household_raw_rows(
        &self,
        batch_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdRawRow>>> + Send;
    fn get_household_import_keys<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdImportKey>>>> + Send;
    /// Insert transactions, each with its identity reservation
    /// ([`HouseholdTxn::key_id`]), in one transaction (at most 50). `false`
    /// (nothing written) when any identity is already taken.
    fn insert_household_txns(
        &self,
        txns: &[HouseholdTxn],
    ) -> impl Future<Output = Result<bool>> + Send;
    fn get_household_txns<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdTxn>>>> + Send;
    /// An account's transactions, oldest first, optionally within
    /// `from..=to` (`YYYY-MM-DD`) — `account_id-posted_key-index`. Every
    /// listing includes superseded rows; callers filter.
    fn list_household_txns_by_account(
        &self,
        account_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> impl Future<Output = Result<Vec<HouseholdTxn>>> + Send;
    /// Every account's transactions of an instance, oldest first —
    /// `instance_id-posted_key-index`.
    fn list_household_txns_by_instance(
        &self,
        instance_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> impl Future<Output = Result<Vec<HouseholdTxn>>> + Send;
    /// An instance's transactions with a spread (their own or a split
    /// part's) whose last day is on or after `from` — the sparse
    /// `instance_id-spread_end-index`, eventually consistent. Superseded
    /// rows included; the caller filters, and checks where each starts.
    fn list_household_txns_spread_until(
        &self,
        instance_id: &str,
        from: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdTxn>>> + Send;
    /// An instance's open provisional transactions (entered by hand, not
    /// yet matched or voided), oldest first — the sparse
    /// `instance_id-provisional_key-index`, eventually consistent.
    fn list_household_provisional_txns(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdTxn>>> + Send;
    /// Give up on an open provisional transaction: `superseded_at` and
    /// `voided_at` set, `provisional_key` removed. `false` when it is no
    /// longer open.
    fn void_household_provisional(
        &self,
        id: &str,
        at: u64,
        reason: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Correct an open provisional transaction's date, amount, currency,
    /// description and account, with a history row, conditioned on its
    /// still being open (`provisional_key`) and on `expected_version`.
    /// `false` when either no longer holds.
    fn update_household_provisional(
        &self,
        write: &ProvisionalEditWrite,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Match a provisional transaction to an imported one, all or nothing:
    /// the imported one's enrichment (conditioned on its version, and on
    /// its not being matched or superseded already) with its history row
    /// and `provisional_match`; the provisional superseded (conditioned on
    /// its still being open); and every receipt moved across. `false` when
    /// any condition fails.
    fn match_household_provisional(
        &self,
        write: &ProvisionalMatchWrite,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Undo that, all or nothing: the imported transaction's enrichment put
    /// back with a history row and `provisional_match` removed, the
    /// provisional open again, its receipts returned. `false` when any
    /// condition fails.
    fn unmatch_household_provisional(
        &self,
        write: &ProvisionalMatchWrite,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// The account's nearest non-superseded transaction strictly before or
    /// after `date`.
    fn household_txn_neighbour(
        &self,
        account_id: &str,
        date: &str,
        which: Neighbour,
    ) -> impl Future<Output = Result<Option<HouseholdTxn>>> + Send;

    /// Write conflicts that don't exist yet (a resumed import's are kept as
    /// they are, resolved or not).
    fn put_household_conflicts(
        &self,
        conflicts: &[HouseholdConflict],
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_household_conflicts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdConflict>>>> + Send;
    /// Every conflict of an instance, newest first.
    fn list_household_conflicts_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdConflict>>> + Send;
    /// Resolve an open conflict in one transaction: mark it resolved
    /// (conditioned on it still being open), insert `insert` with their
    /// identity reservations, and supersede `supersede_ids` (conditioned on
    /// not already being superseded). `false` when any condition fails.
    fn resolve_household_conflict(
        &self,
        id: &str,
        resolution: ConflictResolution,
        resolved_by_user_id: Option<&str>,
        insert: &[HouseholdTxn],
        supersede_ids: &[String],
    ) -> impl Future<Output = Result<bool>> + Send;

    // ── household enrichment ─────────────────────────────────────────────
    /// Replace a transaction's enrichment and append `event` to its history,
    /// in one transaction conditioned on `expected_version` (the
    /// `enrichment_version` the caller read). `false` when it has moved on.
    fn update_household_txn_enrichment(
        &self,
        txn_id: &str,
        expected_version: u32,
        enrichment: &TxnEnrichment,
        event: &HouseholdEnrichmentEvent,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Replace a transaction's enrichment **without a history row**,
    /// conditioned on `expected_version` like the above. For a data
    /// migration that changes how values are stored, not what they are
    /// (`cli household migrate-events`) — never for a change of meaning.
    fn rewrite_household_txn_enrichment(
        &self,
        txn_id: &str,
        expected_version: u32,
        enrichment: &TxnEnrichment,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// The same for several transactions at once, all or nothing — what a
    /// link between two transactions needs. `false` when any has moved on.
    fn update_household_txn_enrichments(
        &self,
        writes: &[TxnEnrichmentWrite],
    ) -> impl Future<Output = Result<bool>> + Send;
    fn list_household_enrichment_events(
        &self,
        txn_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdEnrichmentEvent>>> + Send;
    fn create_household_merchant(
        &self,
        instance_id: &str,
        name: &str,
    ) -> impl Future<Output = Result<HouseholdMerchant>> + Send;
    fn get_household_merchants<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdMerchant>>>> + Send;
    fn list_household_merchants_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdMerchant>>> + Send;
    fn update_household_merchant(
        &self,
        id: &str,
        name: &str,
    ) -> impl Future<Output = Result<()>> + Send;
    fn create_household_rule(
        &self,
        instance_id: &str,
        fields: &HouseholdRuleFields,
    ) -> impl Future<Output = Result<HouseholdRule>> + Send;
    fn get_household_rules<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdRule>>>> + Send;
    /// Every rule of an instance, disabled ones included, in no order.
    fn list_household_rules_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdRule>>> + Send;
    /// Full replace.
    fn update_household_rule(
        &self,
        id: &str,
        fields: &HouseholdRuleFields,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── household_balance_check ──────────────────────────────────────────
    /// Write a balance check, replacing any for the same account and day.
    fn put_household_balance_check(
        &self,
        check: &HouseholdBalanceCheck,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_household_balance_checks<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdBalanceCheck>>>> + Send;
    /// Every balance check of an instance, oldest date first —
    /// `instance_id-date-index`.
    fn list_household_balance_checks_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdBalanceCheck>>> + Send;
    fn delete_household_balance_check(&self, id: &str) -> impl Future<Output = Result<()>> + Send;

    // ── household receipts ───────────────────────────────────────────────
    /// Write a new receipt (refused if the id is taken).
    fn put_household_receipt(
        &self,
        receipt: &HouseholdReceipt,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_household_receipts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdReceipt>>>> + Send;
    /// Every receipt of an instance, in no order — `instance_id-index`
    /// (eventually consistent). Removed ones included; callers filter.
    fn list_household_receipts_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdReceipt>>> + Send;
    /// The `txn_id` of every live (not removed) receipt of an instance, one
    /// entry per receipt, in no order — for marking which transactions
    /// have one. Read through `instance_id-index` (eventually consistent).
    fn list_household_receipt_txn_ids(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<String>>> + Send;
    /// A transaction's receipts, oldest first — `txn_id-index`. Removed
    /// ones included; callers filter.
    fn list_household_receipts_by_txn(
        &self,
        txn_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdReceipt>>> + Send;
    /// Full replace of what a receipt says: an absent part is `REMOVE`d.
    fn update_household_receipt_details(
        &self,
        id: &str,
        details: &ReceiptDetails,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Mark a receipt removed (`removed_at`). The row and its file stay.
    fn remove_household_receipt(
        &self,
        id: &str,
        removed_at: u64,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Replace a receipt's item list with `items` (lines `1..=n`, in
    /// order) and record their count and `total_cents` on the receipt. Not
    /// one transaction — the keys are deterministic, so a call that failed
    /// part-way is simply repeated: the new lines are put, then lines past
    /// `n` deleted, then the receipt updated.
    fn set_household_receipt_items(
        &self,
        receipt: &HouseholdReceipt,
        items: &[HouseholdReceiptItem],
        total_cents: i64,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_household_receipt_items<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdReceiptItem>>>> + Send;
    /// An instance's receipt lines dated `from..=to` whose normalised name
    /// contains every one of `tokens` (already normalised; none = every line), oldest first —
    /// `instance_id-date_key-index` with a filter, so it reads the whole
    /// range. Lines of removed receipts included; callers filter.
    fn search_household_receipt_items(
        &self,
        instance_id: &str,
        from: &str,
        to: &str,
        tokens: &[String],
    ) -> impl Future<Output = Result<Vec<HouseholdReceiptItem>>> + Send;

    // ── household_holding ────────────────────────────────────────────────
    /// Write whole rows in one transaction, each conditioned on the stored
    /// `version` being one less than the row's (`version == 1`: a new row).
    /// `Ok(false)`, with nothing written, when any has changed since. At
    /// most 100.
    fn save_household_holdings(
        &self,
        holdings: &[HouseholdHolding],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Strongly consistent.
    fn get_household_holdings<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdHolding>>>> + Send;
    fn list_household_holdings_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdHolding>>> + Send;
    /// Delete a holding, conditioned on `version`. `Ok(false)` if it changed.
    fn delete_household_holding(
        &self,
        id: &str,
        version: u64,
    ) -> impl Future<Output = Result<bool>> + Send;

    // ── household_fx_rate ────────────────────────────────────────────────
    /// Upsert daily rates for `pair`, keyed `{instance_id}#{pair}#{date}`, so
    /// re-importing a rate overwrites it (idempotent). `BatchWriteItem`, 25
    /// per request, retrying unprocessed items. Returns how many were written.
    fn put_household_fx_rates(
        &self,
        instance_id: &str,
        pair: &str,
        source: &str,
        rates: &[FxRateInput],
    ) -> impl Future<Output = Result<usize>> + Send;
    /// The latest rate dated on or before `date` (weekends and holidays have
    /// none), via `series-date-index`.
    fn get_household_fx_rate_on_or_before(
        &self,
        instance_id: &str,
        pair: &str,
        date: &str,
    ) -> impl Future<Output = Result<Option<FxRate>>> + Send;
    /// Rates dated `from..=to` (inclusive), ascending.
    fn list_household_fx_rates(
        &self,
        instance_id: &str,
        pair: &str,
        from: &str,
        to: &str,
    ) -> impl Future<Output = Result<Vec<FxRate>>> + Send;

    // ── project ───────────────────────────────────────────────────────────
    #[allow(clippy::too_many_arguments)]
    fn create_project(
        &self,
        instance_id: &str,
        fields: &ProjectFields,
    ) -> impl Future<Output = Result<Project>> + Send;
    fn get_projects<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Project>>>> + Send;
    /// Every project for one instance, via `instance_id-index` — the
    /// projects list's data source. Unpaginated, matching
    /// `list_inbound_addresses_by_instance`: a finance instance's project
    /// list is small enough (clients/jobs, not a user-generated table) that
    /// a Relay connection would be overhead with no real page to turn.
    fn list_projects_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<Project>>> + Send;
    fn update_project(
        &self,
        id: &str,
        change: ProjectUpdateShape<'_>,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── billable_item ─────────────────────────────────────────────────────
    fn create_billable_item(
        &self,
        item: &NewBillableItem<'_>,
    ) -> impl Future<Output = Result<BillableItem>> + Send;
    /// `rebillExpense`'s write: `Put` a new billable item carrying
    /// `source_expense_id = expense_id`, and `SET billable_item_id` on the
    /// expense conditioned on `attribute_exists(id) AND
    /// attribute_not_exists(billable_item_id)`, in one transaction.
    /// `Ok(None)` (nothing written) when the expense is gone or was already
    /// re-billed.
    fn rebill_expense(
        &self,
        expense_id: &str,
        item: &NewBillableItem<'_>,
    ) -> impl Future<Output = Result<Option<BillableItem>>> + Send;
    fn get_billable_items<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<BillableItem>>>> + Send;
    /// Apply `change`. `invoice_id` must be the item's *current* `invoice_id`
    /// (the caller already has the row, from `require_billable_item_member`
    /// or equivalent) and decides which of two write shapes this uses:
    ///
    /// - `None` (unbilled item): a plain conditional `UpdateItem`
    ///   (`attribute_exists(id) AND attribute_not_exists(invoice_id)`) —
    ///   unchanged from before invoices existed.
    /// - `Some(invoice_id)` (item on a draft invoice — the caller is
    ///   expected to have already rejected a *finalized* one): a
    ///   `TransactWriteItems` that also bumps that invoice's `version`,
    ///   conditioned on the invoice still being `status = draft`. This is
    ///   what makes a concurrent `finalize_invoice` (which reads a `version`
    ///   before this call and conditions its write on it) fail cleanly
    ///   instead of freezing a snapshot mid-edit.
    ///
    /// Returns `Ok(false)` (nothing written) when either path's condition(s)
    /// fail — the row vanished, was put on an invoice between the caller's
    /// read and this write, or (the `Some` path) its invoice was finalized
    /// concurrently — so the caller can report a conflict instead of
    /// silently editing a billed/frozen line.
    fn update_billable_item(
        &self,
        id: &str,
        invoice_id: Option<&str>,
        change: BillableItemUpdateShape<'_>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Delete, with the same "exists and unbilled" condition and `Ok(false)`
    /// contract as [`Self::update_billable_item`]'s `None` path. Deleting an
    /// item on any invoice (draft or finalized) is refused — see
    /// CLAUDE.md's "Finance" house rule.
    ///
    /// `source_expense_id` must be the item's current one: when set, the
    /// delete is a transaction that also `REMOVE`s the expense's
    /// `billable_item_id` (conditioned on it still naming this item), so the
    /// expense can be re-billed again.
    fn delete_billable_item(
        &self,
        id: &str,
        source_expense_id: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// One page of billable items, newest `date` first (ties in DynamoDB's
    /// own index order, i.e. by `id`), keyset-paginated. `filter` is applied
    /// as a `FilterExpression`, which DynamoDB evaluates *after* `Limit` — so
    /// an implementation must keep querying until it has `page.limit`
    /// matching rows or the index is exhausted, never stop at the first
    /// short page.
    fn list_billable_items(
        &self,
        scope: BillableItemScope<'_>,
        filter: BillableItemFilter,
        page: ListBillableItemsPage,
    ) -> impl Future<Output = Result<Vec<BillableItem>>> + Send;
    /// Same contract as [`Self::get_billable_items`], but a strongly
    /// consistent `BatchGetItem` — used only by `finalize_invoice`'s own
    /// step 2 (CLAUDE.md's "finalize algorithm"), which must see every
    /// item's *just-written* `invoice_id`, not a possibly-stale replica.
    fn get_billable_items_consistent<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<BillableItem>>>> + Send;

    // ── expense ───────────────────────────────────────────────────────────
    //
    // `date` is a DynamoDB reserved word, aliased `#d` as for `billable_item`.
    //
    fn create_expense(
        &self,
        instance_id: &str,
        fields: &ExpenseFields,
        created_by_user_id: &str,
    ) -> impl Future<Output = Result<Expense>> + Send;
    fn get_expenses<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Expense>>>> + Send;
    /// Full-replace every editable attribute: present values are `SET`,
    /// absent optional ones `REMOVE`d (so switching a purchase to a trip
    /// drops `supplier`/`amount_cents`/`gst_cents`, and clearing a project
    /// drops the row out of `project_id-date-index`). `instance_id` and the
    /// `created_*` attributes never change. `Ok(false)` (nothing written)
    /// when the row no longer exists.
    fn update_expense(
        &self,
        id: &str,
        fields: &ExpenseFields,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// `Ok(false)` when the row no longer exists, or has been re-billed
    /// (`attribute_not_exists(billable_item_id)` is part of the condition).
    fn delete_expense(&self, id: &str) -> impl Future<Output = Result<bool>> + Send;
    /// Replace an expense's `receipts` (JSON; `REMOVE`d when empty),
    /// conditioned on the stored list still being `expected` (absent when
    /// empty) — the `set_brands` pattern, so two uploads at once can't lose
    /// one. `Ok(false)` when the row is gone or the list changed.
    fn set_expense_receipts(
        &self,
        id: &str,
        expected: &[ExpenseReceipt],
        receipts: &[ExpenseReceipt],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Every expense in `instance_id` dated `from..=to` (`YYYY-MM-DD`),
    /// oldest first — the reports' and CSV export's source.
    fn list_expenses_in_range(
        &self,
        instance_id: &str,
        from: &str,
        to: &str,
    ) -> impl Future<Output = Result<Vec<Expense>>> + Send;
    /// Every expense on one project (the sparse `project_id-date-index`),
    /// for the project's financial summary.
    fn list_all_expenses_by_project(
        &self,
        project_id: &str,
    ) -> impl Future<Output = Result<Vec<Expense>>> + Send;
    /// One page of expenses, newest `date` first, keyset-paginated —
    /// [`Self::list_billable_items`]'s contract exactly, including "keep
    /// querying until the page is full" when `category` adds a
    /// `FilterExpression`.
    fn list_expenses(
        &self,
        scope: ExpenseScope<'_>,
        category: Option<ExpenseCategory>,
        brand: Option<BrandFilter<'_>>,
        page: ListExpensesPage,
    ) -> impl Future<Output = Result<Vec<Expense>>> + Send;
    /// Total distance, in tenths of a km, of `user_id`'s vehicle trips in
    /// `instance_id` dated `from..=to` (`YYYY-MM-DD`) — the 5,000 km running
    /// total. Reads `instance_id-date-index` over that date range, filtered
    /// to `category = vehicle_km` and the user; bounded by one person's
    /// trips in one financial year.
    fn sum_vehicle_km_tenths(
        &self,
        instance_id: &str,
        user_id: &str,
        from: &str,
        to: &str,
    ) -> impl Future<Output = Result<i64>> + Send;

    // ── invoice ───────────────────────────────────────────────────────────
    //
    // `status`, `number`, `version`, and `snapshot` are DynamoDB reserved words: every
    // expression that names one aliases it (`#status`, `#num`, `#v`, `#snap`).
    //
    /// Batch-fetch by id, eventually consistent — the dataloader path
    /// (`Loader<InvoiceId>`, `BillableItem.invoice`/`.status`,
    /// `Invoice.project`-shaped lookups elsewhere) and `invoice(id)`'s data
    /// source. Use [`Self::get_invoice_consistent`] instead wherever the
    /// *current* `version`/`status`/`item_ids` drive a subsequent
    /// conditional write (every invoice mutation's authorization fetch).
    fn get_invoices<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Invoice>>>> + Send;
    /// A strongly consistent `GetItem` by id — same reasoning as
    /// [`Self::get_billable_items_consistent`]: every invoice mutation reads
    /// the row, checks `status`/`version`, and conditions its write on what
    /// it just read, so a replica lagging behind the caller's own most
    /// recent write (e.g. two mutations back to back) must never be served
    /// here.
    fn get_invoice_consistent(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<Invoice>>> + Send;
    /// Create a draft invoice and attach `item_ids` to it in one
    /// `TransactWriteItems`: `Put` the invoice (`status = draft`, `version =
    /// 1`, `item_ids`) plus, for each item, `Update … SET invoice_id`
    /// conditioned on `attribute_not_exists(invoice_id) AND project_id =
    /// :project_id`. The invoice's own `Put` is conditioned on
    /// `attribute_not_exists(id)` (the same astronomically-unlikely nanoid
    /// guard every other `create_*` uses). Each of `new_items` is `Put` in
    /// the same transaction with `invoice_id` already set (conditioned on
    /// `attribute_not_exists(id)`), and its id appended to the invoice's
    /// `item_ids` after the existing ones — so a line entered directly on a
    /// draft is never, even briefly, an unbilled item in the project's
    /// pool. `item_ids` and `new_items` together must be non-empty, and
    /// `item_ids` is **not re-validated here** — the caller
    /// (`createInvoice`) is expected to have already checked every id
    /// belongs to `project_id` and is currently unbilled, for a clear error
    /// message; this call re-checks it atomically via the transaction's own
    /// per-item condition. Returns `Ok(None)` (nothing written) if that
    /// condition failed for any item — a race between the caller's check
    /// and this write, since the pre-check already covers the ordinary case.
    fn create_invoice(
        &self,
        invoice: &NewInvoice<'_>,
    ) -> impl Future<Output = Result<Option<Invoice>>> + Send;
    /// `updateInvoiceDetails`' write: `SET` (or `REMOVE`, when `None`) a
    /// draft's `reference` and `notes`, bumping `version`, conditioned on
    /// `status = draft AND version = expected_version` — so a finalize that
    /// read the older version fails instead of freezing stale details.
    /// `Ok(false)` on a condition failure.
    fn update_invoice_details(
        &self,
        invoice_id: &str,
        expected_version: u64,
        reference: Option<&str>,
        notes: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Add `item_ids` to a draft invoice: one `TransactWriteItems` that `ADD`s
    /// them to the invoice's `item_ids` set and bumps `version` (conditioned
    /// on `status = draft AND version = expected_version`), plus, for each
    /// item, `Update … SET invoice_id` conditioned on
    /// `attribute_not_exists(invoice_id) AND project_id = :project_id` — the
    /// same per-item condition as [`Self::create_invoice`] — and `Put`s
    /// each of `new_items` with `invoice_id` already set, its id added to
    /// `item_ids` too, exactly as `create_invoice` does. Returns the created
    /// items (empty when `new_items` is), or `Ok(None)` (nothing written)
    /// on any condition failure (the draft changed concurrently, or an item
    /// is no longer eligible).
    fn add_invoice_items(
        &self,
        invoice_id: &str,
        project_id: &str,
        item_ids: &[String],
        new_items: &[NewBillableItem<'_>],
        expected_version: u64,
    ) -> impl Future<Output = Result<Option<Vec<BillableItem>>>> + Send;
    /// Remove `item_ids` from a draft invoice: the mirror image of
    /// [`Self::add_invoice_items`] — `DELETE`s them from `item_ids` (same
    /// `status`/`version` condition and `version` bump) plus, for each item,
    /// `REMOVE invoice_id` conditioned on `invoice_id = :invoice_id`.
    /// Removing every item (an empty draft) is allowed; finalizing one is
    /// not (checked in the GraphQL layer, not here).
    fn remove_invoice_items(
        &self,
        invoice_id: &str,
        item_ids: &[String],
        expected_version: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Delete a draft invoice: `Delete` the invoice row (conditioned on
    /// `status = draft AND version = expected_version`) plus, for each of
    /// `item_ids` (the invoice's own, as the caller last read them),
    /// `REMOVE invoice_id` conditioned on `invoice_id = :invoice_id` — same
    /// per-item shape as [`Self::remove_invoice_items`].
    fn delete_invoice(
        &self,
        invoice_id: &str,
        item_ids: &[String],
        expected_version: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// The finalize write — step 6 of CLAUDE.md's "finalize algorithm". A
    /// `TransactWriteItems` of two updates: the invoice itself, conditioned
    /// on `status = draft AND version = expected_version`, setting
    /// `status=finalized`, `number`, `display_number`, `list_key`,
    /// `issue_date`, `snapshot`,
    /// `total_cents`, `finalized_at`, `finalized_by_user_id`, and bumping
    /// `version`; and the number's reservation row in `counter`
    /// ([`invoice_number_reservation_id`]), created conditioned on
    /// `attribute_not_exists(id)` — what makes a duplicate number impossible
    /// now that `finalizeInvoice(number:)` may claim a number below the
    /// counter. (Nothing is written to the items: every item's `invoice_id`
    /// already points at this invoice from the moment it was attached.)
    /// Every other step of the algorithm (reading the draft and its items,
    /// allocating `number`, building the snapshot) happens in the caller
    /// (`graphql::mutations::finalize_invoice`) before this is called — a
    /// counter-allocated `number` having already been taken by the time this
    /// runs is exactly why a failed condition here leaves a *gap* in the
    /// numbering, never a duplicate (see `SCHEMA.md`'s "Known issues").
    /// `Ok(false)` if either condition fails — a concurrent edit, a second
    /// finalize racing this one, or the number already being used.
    ///
    /// Also writes `due_date` and `gst_cents` (denormalised from the
    /// snapshot, like `total_cents`).
    fn finalize_invoice(
        &self,
        instance_id: &str,
        invoice_id: &str,
        expected_version: u64,
        finalized: &FinalizeInvoice<'_>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Replace a finalized invoice's `payments` (JSON; `REMOVE`d when empty)
    /// and set (`Some`) or `REMOVE` (`None`) its `settled_date`, bumping
    /// `version`. Conditioned on `status = finalized AND version =
    /// expected_version`, so two people recording payments at once can't
    /// lose one. `Ok(false)` on a condition failure.
    fn set_invoice_payments(
        &self,
        invoice_id: &str,
        expected_version: u64,
        payments: &[InvoicePayment],
        settled_date: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Record that `sendInvoice` mailed this (finalized) invoice to `to`.
    fn set_invoice_sent(
        &self,
        invoice_id: &str,
        sent_at: u64,
        to: &[String],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Every finalized invoice in an instance or project, unpaged — the
    /// reports', CSV export's and project summary's source. Bounded by one
    /// business's invoice history.
    fn list_all_finalized_invoices(
        &self,
        scope: InvoiceScope<'_>,
    ) -> impl Future<Output = Result<Vec<Invoice>>> + Send;

    // ── credit_note ───────────────────────────────────────────────────────
    //
    // `number` and `snapshot` are reserved words, as on `invoice`.
    //
    /// Issue a credit note, in one `TransactWriteItems`: `Put` the note
    /// (`attribute_not_exists(id)`); on its invoice, `ADD
    /// credited_cents`/`credited_gst_cents` plus `version`, and `SET
    /// settled_date` when `settled_date` is `Some` (the credit settles the
    /// invoice) — conditioned on `status = finalized AND version =
    /// invoice_expected_version`; and the number's reservation row in
    /// `counter` ([`credit_note_number_reservation_id`],
    /// `attribute_not_exists(id)`). `Ok(false)` (nothing written) when any
    /// condition fails; a counter-allocated number is then a gap, like an
    /// invoice number.
    fn create_credit_note(
        &self,
        note: &CreditNote,
        invoice_expected_version: u64,
        settled_date: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn get_credit_notes<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<CreditNote>>>> + Send;
    fn get_credit_note_consistent(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<CreditNote>>> + Send;
    /// One page, newest `list_key` first — [`Self::list_invoices`]'s shape.
    fn list_credit_notes(
        &self,
        scope: CreditNoteScope<'_>,
        brand: Option<BrandFilter<'_>>,
        page: ListCreditNotesPage,
    ) -> impl Future<Output = Result<Vec<CreditNote>>> + Send;
    /// Every credit note in an instance or against one invoice, unpaged.
    fn list_all_credit_notes(
        &self,
        scope: CreditNoteScope<'_>,
    ) -> impl Future<Output = Result<Vec<CreditNote>>> + Send;
    /// `ADD last_credit_note_number 1` on the instance's `counter` row —
    /// the credit-note counterpart of [`Self::increment_invoice_counter`].
    fn increment_credit_note_counter(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<u64>> + Send;
    /// The credit-note counterpart of [`Self::get_invoice_counter`].
    fn get_credit_note_counter(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<u64>> + Send;
    /// The credit-note counterpart of [`Self::set_last_invoice_number`]:
    /// forward-only.
    fn set_last_credit_note_number(
        &self,
        instance_id: &str,
        new_value: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Whether `number` is already used by a credit note in this instance:
    /// a consistent `GetItem` of its reservation row. Advisory, like
    /// [`Self::invoice_number_used`].
    fn credit_note_number_used(
        &self,
        instance_id: &str,
        number: u32,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn set_credit_note_pdf_key(
        &self,
        id: &str,
        key: &str,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn set_credit_note_sent(
        &self,
        id: &str,
        sent_at: u64,
        to: &[String],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Cache a finalized invoice's rendered PDF key
    /// (`graphql::mutations::download_invoice_pdf`'s first render).
    /// Conditioned on `attribute_exists(id) AND status = finalized` — a
    /// draft has no PDF to cache a key for. `Ok(false)` if the row is
    /// missing or not finalized (shouldn't happen: the caller already read
    /// the row via `require_invoice_member` and rejected a draft before
    /// rendering). Rendering is deterministic from the frozen `snapshot`,
    /// so a second caller racing this one writes the same key — this is
    /// an unconditional `SET`, not a `attribute_not_exists` guard, on
    /// purpose.
    fn set_invoice_pdf_key(
        &self,
        invoice_id: &str,
        key: &str,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Re-stamp a draft's `brand_id` (`SET`, or `REMOVE` for the default
    /// brand) after its project moved to another brand, so
    /// `invoices(brandId:)` lists it under the brand it now shows.
    /// Conditioned on `status = draft`; doesn't bump `version`, which guards
    /// the item list, not the brand. `Ok(false)` when it was finalized or
    /// deleted in the meantime — finalization stamps the brand itself.
    fn set_draft_invoice_brand(
        &self,
        invoice_id: &str,
        brand_id: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Atomically allocate the next invoice number via `UpdateItem ADD` on
    /// `counter` (`id = instance_id`, attribute `last_invoice_number`) —
    /// the finance counterpart of [`Self::increment_ticket_counter`], same
    /// gap-not-duplicate reasoning.
    fn increment_invoice_counter(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<u64>> + Send;
    /// Read the counter's current value without incrementing it — `0` if
    /// the attribute is absent (no invoice finalized yet). Backs
    /// `FinanceSettingsInfo.nextInvoiceNumber` (`= this + 1`), read lazily
    /// by that one field's resolver rather than on every `Instance` fetch.
    fn get_invoice_counter(&self, instance_id: &str) -> impl Future<Output = Result<u64>> + Send;
    /// `setNextInvoiceNumber`'s write path: set `last_invoice_number =
    /// new_value`, conditioned on `attribute_not_exists(last_invoice_number)
    /// OR last_invoice_number <= :new_value` — forward-only. `Ok(false)`
    /// when the condition fails ("can only move forward").
    fn set_last_invoice_number(
        &self,
        instance_id: &str,
        new_value: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Whether `number` is already used by an invoice in this instance — the
    /// check behind `finalizeInvoice(number:)`, which may claim any unused
    /// number, lower ones included: a consistent `GetItem` of its
    /// reservation row ([`invoice_number_reservation_id`], written by every
    /// [`Self::finalize_invoice`]). Advisory: the reservation's condition
    /// inside `finalize_invoice` is what actually prevents a duplicate.
    fn invoice_number_used(
        &self,
        instance_id: &str,
        number: u32,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// One page of an invoice listing, newest `list_key` first — mirrors
    /// [`Self::list_billable_items`] exactly, including the "no `Limit` on a
    /// filtered query" rule.
    fn list_invoices(
        &self,
        scope: InvoiceScope<'_>,
        filter: InvoiceListFilter,
        brand: Option<BrandFilter<'_>>,
        page: ListInvoicesPage,
    ) -> impl Future<Output = Result<Vec<Invoice>>> + Send;

    // ── broadcast ─────────────────────────────────────────────────────────
    /// `Put` a new broadcast (`attribute_not_exists(id)`), every recipient
    /// `pending` or `suppressed`, with its `send_seq`/`next_batch_at` — or a
    /// new draft (`draft`, no `next_batch_at`).
    fn create_broadcast(&self, broadcast: &Broadcast) -> impl Future<Output = Result<()>> + Send;
    /// Claim recipient `index` for sending: `pending` → `sending`, conditioned
    /// on it still being `pending`. `Ok(false)` when it isn't (already
    /// claimed by another batch, or no such recipient) — the caller must then
    /// not send it. This is what makes each copy go out at most once.
    fn claim_broadcast_recipient(
        &self,
        id: &str,
        index: usize,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Record that batch `seq` has finished: `send_seq = seq + 1`, and
    /// `next_batch_at` set (another batch is queued) or removed (done).
    /// Conditioned on `send_seq <= seq`; `Ok(false)` when a later batch
    /// already recorded progress.
    fn set_broadcast_progress(
        &self,
        id: &str,
        seq: u64,
        next_batch_at: Option<u64>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Record what happened when recipient `index` was handed to the mail
    /// provider (`SET recipients[index].send_status`, plus the message id or
    /// error). Conditioned on that recipient existing; `Ok(false)` if not.
    fn set_broadcast_send_result(
        &self,
        id: &str,
        index: usize,
        result: &BroadcastSendResult,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Record a provider delivery event for recipient `index`, only moving
    /// forward ([`DeliveryStatus::rank`]): conditioned on the
    /// recipient existing and its stored `delivery_rank` being absent or
    /// `<=` this one. `Ok(false)` — not an error — when the condition fails
    /// (an unknown broadcast/index, or a stale event), so a redelivered or
    /// out-of-order SQS message is a harmless no-op.
    fn set_broadcast_delivery(
        &self,
        id: &str,
        index: usize,
        update: &DeliveryUpdate,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Record the first time recipient `index`'s copy was opened or clicked
    /// (`recipients[index].first_opened_at`/`first_clicked_at`), conditioned
    /// on the recipient existing and no earlier time being stored.
    /// `Ok(false)` — not an error — when the condition fails.
    fn set_broadcast_engagement(
        &self,
        id: &str,
        index: usize,
        engagement: Engagement,
        at: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn get_broadcast_consistent(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<Broadcast>>> + Send;
    /// Replace a draft broadcast's content (`Put` of the whole row, so
    /// `last_test_sent_at` is dropped unless `broadcast` carries it),
    /// conditioned on the stored row still being a draft. `Ok(false)` when
    /// it's gone or has been sent.
    fn update_broadcast_draft(
        &self,
        broadcast: &Broadcast,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Record a test send of a draft (`last_test_sent_at`), conditioned on it
    /// still being a draft. `Ok(false)` otherwise.
    fn set_broadcast_test_sent(
        &self,
        id: &str,
        at: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Turn a draft into a queued broadcast: `REMOVE status`, write the
    /// final `recipients` (every one `pending` or `suppressed`), and set
    /// `created_at`/`next_batch_at` to `now` and `send_seq` to 0 — conditioned
    /// on it still being a draft, so a double click can't queue it twice.
    /// `Ok(false)` when it's gone or already sent.
    fn start_broadcast_draft(
        &self,
        id: &str,
        recipients: &[BroadcastRecipient],
        now: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Delete a draft, conditioned on it still being one. `Ok(false)` when
    /// it's gone or has been sent — a sent broadcast is a record, never
    /// deleted.
    fn delete_broadcast_draft(&self, id: &str) -> impl Future<Output = Result<bool>> + Send;
    /// An instance's broadcasts, newest `created_at` first, at most `limit`.
    fn list_broadcasts(
        &self,
        instance_id: &str,
        limit: i32,
    ) -> impl Future<Output = Result<Vec<Broadcast>>> + Send;
    /// Replace an instance's saved broadcast senders (JSON; `REMOVE`d when
    /// empty), conditioned on the stored list still being `previous` — the
    /// read-modify-write behind `addBroadcastSender`/`deleteBroadcastSender`,
    /// so two owners editing at once can't silently drop each other's
    /// change. `Ok(false)` when the instance is gone or the list changed
    /// since it was read.
    fn set_broadcast_senders(
        &self,
        instance_id: &str,
        previous: &[BroadcastSender],
        senders: &[BroadcastSender],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Replace an instance's extra brands (JSON; `REMOVE`d when empty),
    /// conditioned on the stored list still being `previous` — the same
    /// read-modify-write as [`Self::set_broadcast_senders`], behind
    /// `addBrand`/`updateBrand`. `Ok(false)` when the instance is gone or
    /// the list changed since it was read.
    fn set_brands(
        &self,
        instance_id: &str,
        previous: &[Brand],
        brands: &[Brand],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Replace a household instance's events (JSON; `REMOVE`d when empty),
    /// conditioned on the stored list still being `previous` — the
    /// [`Self::set_brands`] pattern, behind `createHouseholdEvent`/
    /// `updateHouseholdEvent`. `Ok(false)` when the instance is gone or the
    /// list changed since it was read.
    fn set_household_events(
        &self,
        instance_id: &str,
        previous: &[HouseholdEvent],
        events: &[HouseholdEvent],
    ) -> impl Future<Output = Result<bool>> + Send;

    // ── message_delivery ──────────────────────────────────────────────────
    /// Upsert one recipient's delivery status for one ticket message,
    /// moving only forward ([`DeliveryStatus::rank`]) — conditioned on no
    /// row yet, or a stored `delivery_rank` `<=` this one. `Ok(false)` when
    /// a later status is already stored (a stale or replayed event).
    fn record_message_delivery(
        &self,
        ticket_id: &str,
        ses_message_id: &str,
        email: &str,
        update: &DeliveryUpdate,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Record the first time a ticket message was opened or clicked
    /// ([`MessageEngagement`], row `id = {ses_message_id}`): an upsert
    /// conditioned on no earlier time being stored, so a replayed or
    /// out-of-order event is a harmless `Ok(false)`.
    fn record_message_engagement(
        &self,
        ticket_id: &str,
        ses_message_id: &str,
        engagement: Engagement,
        at: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Every delivery and engagement row for a ticket — one
    /// `ticket_id-index` query, for the whole thread. Eventually consistent,
    /// which only means a status that arrived a moment ago may show on the
    /// next load.
    fn list_message_deliveries(
        &self,
        ticket_id: &str,
    ) -> impl Future<Output = Result<Vec<MessageDeliveryRow>>> + Send;

    // ── ticket ────────────────────────────────────────────────────────────
    fn get_tickets<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Ticket>>>> + Send;
    /// Atomically allocate the next per-instance ticket number via `UpdateItem
    /// ADD` on `counter` (`id = instance_id`) — never a read-then-write. See
    /// `SCHEMA.md`'s "Known issues" register for the duplicate-number race
    /// this closes: a failure after this call succeeds but before the ticket
    /// row is written leaves a *gap*, never a *duplicate*, since the counter
    /// itself never moves backward.
    fn increment_ticket_counter(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<u64>> + Send;
    /// Create a new, always-`Open`, always-unassigned ticket. `number` must
    /// come from a prior [`Handler::increment_ticket_counter`] call —
    /// callers, not this method, own the counter/ticket-write sequencing.
    fn create_ticket(
        &self,
        instance_id: &str,
        number: u64,
        subject: &str,
        requester_emails: &[String],
        cc_emails: &[String],
    ) -> impl Future<Output = Result<Ticket>> + Send;
    /// [`Handler::create_ticket`] under an id the caller already holds — the
    /// inbound pipeline's, reserved with its claim. `None` if that ticket
    /// exists: an earlier attempt at the same message created it.
    fn create_ticket_with_id(
        &self,
        id: &str,
        instance_id: &str,
        number: u64,
        subject: &str,
        requester_emails: &[String],
        cc_emails: &[String],
    ) -> impl Future<Output = Result<Option<Ticket>>> + Send;
    fn update_ticket(
        &self,
        id: &str,
        change: TicketUpdateShape<'_>,
    ) -> impl Future<Output = Result<()>> + Send;
    /// One page of a ticket listing. See [`TicketListFilter`] for which GSI
    /// each variant queries and [`ListTicketsPage`]/[`TicketCursor`] for the
    /// keyset-pagination shape (mirrors seslogin's `list_periods_for_location`).
    fn list_tickets(
        &self,
        instance_id: &str,
        filter: TicketListFilter,
        page: ListTicketsPage,
    ) -> impl Future<Output = Result<Vec<Ticket>>> + Send;
    /// Resolve `{instance_id}#{number}` via `instance_number-index` to a
    /// ticket id — the `[#{slug}-{number}]` subject-tag threading fallback
    /// (step 7). `number` alone, paired with the *already-resolved*
    /// `instance_id` (not the subject's slug, which is cosmetic once an
    /// instance is known), is what the index is keyed on — see
    /// `inbound::resolution::ResolutionPlan::subject_number`'s doc comment
    /// for why this makes the result structurally incapable of resolving to
    /// another tenant's ticket. Collapsed through [`at_most_one`]: the
    /// composite key is meant to be unique by construction (one ticket per
    /// instance+number), so more than one hit is a data-integrity error, not
    /// a normal outcome. Callers still `GetItem` the returned id afterward
    /// (this is a `KEYS_ONLY` index) for a strongly consistent read.
    fn get_ticket_id_by_instance_number(
        &self,
        instance_id: &str,
        number: u64,
    ) -> impl Future<Output = Result<Option<String>>> + Send;

    // ── ticket_message ───────────────────────────────────────────────────
    /// `in_reply_to`/`references` are this new message's *own* threading
    /// headers — for a reply/notice/acknowledgement (step 6), computed by
    /// `outbound::threading_for` from the ticket's prior messages before
    /// this one is built; for an inbound message (step 7), copied from the
    /// arriving mail's own headers. Neither is the row's `rfc_message_id`
    /// (this message's *own* identity once sent) — that lands afterward via
    /// [`Handler::update_ticket_message`], since it isn't known until the
    /// send actually happens.
    #[allow(clippy::too_many_arguments)]
    fn create_ticket_message(
        &self,
        ticket_id: &str,
        kind: TicketMessageKind,
        author_user_id: Option<&str>,
        from_email: Option<&str>,
        to_emails: &[String],
        cc_emails: &[String],
        body_text: Option<&str>,
        body_html: Option<&str>,
        in_reply_to: Option<&str>,
        references: Option<&str>,
    ) -> impl Future<Output = Result<TicketMessage>> + Send;
    /// [`Handler::create_ticket_message`] under an id the caller already
    /// holds. `None` if that message exists, and then nothing is written.
    #[allow(clippy::too_many_arguments)]
    fn create_ticket_message_with_id(
        &self,
        id: &str,
        ticket_id: &str,
        kind: TicketMessageKind,
        author_user_id: Option<&str>,
        from_email: Option<&str>,
        to_emails: &[String],
        cc_emails: &[String],
        body_text: Option<&str>,
        body_html: Option<&str>,
        in_reply_to: Option<&str>,
        references: Option<&str>,
    ) -> impl Future<Output = Result<Option<TicketMessage>>> + Send;
    /// Every message for a ticket, oldest first (the GSI's natural ascending
    /// scan order) — the thread view's data source.
    fn list_ticket_messages(
        &self,
        ticket_id: &str,
    ) -> impl Future<Output = Result<Vec<TicketMessage>>> + Send;
    fn update_ticket_message(
        &self,
        id: &str,
        change: TicketMessageUpdateShape<'_>,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Resolve an `In-Reply-To`/`References` id to the ticket it belongs to,
    /// via `rfc_message_id-index` (a `KEYS_ONLY` index projecting the
    /// `ticket_message`'s own id, not `ticket_id`) followed by a strongly
    /// consistent `GetItem` on that message to read `ticket_id` back out —
    /// the `In-Reply-To`/`References` threading fallback (step 7). `None`
    /// when no message carries that id. Collapsed through [`at_most_one`]:
    /// `rfc_message_id` is meant to be unique (it's the provider's own
    /// message id), so more than one hit is a data-integrity error.
    fn get_ticket_id_by_rfc_message_id(
        &self,
        rfc_message_id: &str,
    ) -> impl Future<Output = Result<Option<String>>> + Send;

    // ── processed_message ─────────────────────────────────────────────────
    /// Inbound-mail idempotency, step one of two: take the claim on a SES
    /// message id, held until `claimed_until`. Exactly one caller gets
    /// [`InboundClaim::Claimed`]; the claim is refused while another holds
    /// it (`InFlight`) and for good once the message is stored (`Done`). A
    /// claim nobody finished — the worker crashed or timed out — can be
    /// taken again once it has run out, and comes back with the *same*
    /// `ticket_id`/`message_id` the first attempt was given, so the retry
    /// finds whatever that attempt had already written instead of writing it
    /// twice.
    fn claim_processed_message(
        &self,
        ses_message_id: &str,
        now: u64,
        claimed_until: u64,
        expires_at: u64,
    ) -> impl Future<Output = Result<InboundClaim>> + Send;
    /// Step two: the message is stored (or was dropped on purpose), so every
    /// later delivery is a duplicate. `claimed_until` must be the value the
    /// claim was taken with; `false` means the claim ran out and someone else
    /// has taken it since, so the rest of the work is theirs.
    fn complete_processed_message(
        &self,
        ses_message_id: &str,
        claimed_until: u64,
        now: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Give up a claim after an error, so a retry needn't wait for it to run
    /// out. A no-op if the claim is no longer this caller's.
    fn release_processed_message(
        &self,
        ses_message_id: &str,
        claimed_until: u64,
        now: u64,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── email_suppression ─────────────────────────────────────────────────
    /// Batch-fetch suppression rows for `emails` (already lowercased),
    /// positionally aligned like `get_instances`.
    fn get_email_suppressions<T: AsRef<str> + Sync>(
        &self,
        emails: &[T],
    ) -> impl Future<Output = Result<Vec<Option<EmailSuppression>>>> + Send;
    /// Upsert a suppression for one (lowercased) address. Idempotent and
    /// safe to replay: `reason`, `detail` and `suppressed_at` are written
    /// only if the row doesn't have them yet (`if_not_exists`), so the first
    /// event wins; `last_event_at` is always updated and `event_count`
    /// incremented.
    fn record_email_suppression(
        &self,
        email: &str,
        reason: SuppressionReason,
        detail: Option<&str>,
        now: u64,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Delete one address's suppression. `true` if a row was removed.
    fn delete_email_suppression(&self, email: &str) -> impl Future<Output = Result<bool>> + Send;
    /// One page of a scan over every suppression — the CLI's `suppression
    /// list`. A small table: only addresses that have actually failed.
    fn scan_email_suppressions(
        &self,
        cursor: Option<ScanCursor>,
    ) -> impl Future<Output = Result<ScanPage<EmailSuppression>>> + Send;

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
    fn at_most_one_returns_none_for_no_matches() {
        assert_eq!(
            at_most_one::<i32>(vec![], || "none".to_string()).unwrap(),
            None
        );
    }

    #[test]
    fn at_most_one_returns_the_single_match() {
        assert_eq!(
            at_most_one(vec![42], || "one".to_string()).unwrap(),
            Some(42)
        );
    }

    #[test]
    fn at_most_one_errors_on_multiple_matches() {
        let err = at_most_one(vec![1, 2], || "dup email".to_string()).unwrap_err();
        match err {
            Error::Integrity(msg) => assert_eq!(msg, "dup email"),
            other => panic!("expected Integrity, got {other:?}"),
        }
    }

    #[test]
    fn ticket_status_as_str_parse_round_trips() {
        for status in [
            TicketStatus::Open,
            TicketStatus::Closed,
            TicketStatus::Deleted,
        ] {
            assert_eq!(TicketStatus::parse(status.as_str()), Some(status));
        }
    }

    #[test]
    fn ticket_status_parse_rejects_garbage() {
        assert_eq!(TicketStatus::parse("archived"), None);
        assert_eq!(TicketStatus::parse(""), None);
        assert_eq!(TicketStatus::parse("Open"), None);
    }

    #[test]
    fn ticket_message_kind_as_str_parse_round_trips() {
        for kind in [
            TicketMessageKind::Inbound,
            TicketMessageKind::Reply,
            TicketMessageKind::Note,
            TicketMessageKind::System,
        ] {
            assert_eq!(TicketMessageKind::parse(kind.as_str()), Some(kind));
        }
    }

    #[test]
    fn ticket_message_kind_parse_rejects_garbage() {
        assert_eq!(TicketMessageKind::parse("bogus"), None);
    }

    #[test]
    fn ticket_subject_tag_format() {
        assert_eq!(ticket_subject_tag("acme", 42), "[#acme-42]");
        assert_eq!(ticket_subject_tag("ridgeline", 1), "[#ridgeline-1]");
    }

    /// The marker-attribute computation for every `(status, assignee)`
    /// combination — the exhaustive table this whole design lives or dies on.
    /// See `compute_ticket_markers`'s doc comment for why both write paths
    /// (`create_ticket`, `update_ticket`'s `SetStatusAndAssignee`) must go
    /// through this one function rather than each recomputing it.
    #[test]
    fn markers_open_unassigned() {
        let m = compute_ticket_markers("inst1", TicketStatus::Open, None);
        assert_eq!(m.instance_status, "inst1#open");
        assert_eq!(m.instance_visible.as_deref(), Some("inst1"));
        assert_eq!(m.instance_assignee, None);
    }

    #[test]
    fn markers_open_assigned() {
        let m = compute_ticket_markers("inst1", TicketStatus::Open, Some("user1"));
        assert_eq!(m.instance_status, "inst1#open");
        assert_eq!(m.instance_visible.as_deref(), Some("inst1"));
        assert_eq!(m.instance_assignee.as_deref(), Some("inst1#user1"));
    }

    #[test]
    fn markers_closed_unassigned() {
        let m = compute_ticket_markers("inst1", TicketStatus::Closed, None);
        assert_eq!(m.instance_status, "inst1#closed");
        assert_eq!(m.instance_visible.as_deref(), Some("inst1"));
        assert_eq!(m.instance_assignee, None);
    }

    #[test]
    fn markers_closed_assigned() {
        let m = compute_ticket_markers("inst1", TicketStatus::Closed, Some("user1"));
        assert_eq!(m.instance_status, "inst1#closed");
        assert_eq!(m.instance_visible.as_deref(), Some("inst1"));
        assert_eq!(m.instance_assignee.as_deref(), Some("inst1#user1"));
    }

    #[test]
    fn markers_deleted_unassigned() {
        let m = compute_ticket_markers("inst1", TicketStatus::Deleted, None);
        assert_eq!(m.instance_status, "inst1#deleted");
        assert_eq!(m.instance_visible, None);
        assert_eq!(m.instance_assignee, None);
    }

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

    #[test]
    fn validate_currency_code_accepts_three_uppercase_letters() {
        assert!(validate_currency_code("AUD").is_ok());
        assert!(validate_currency_code("USD").is_ok());
    }

    #[test]
    fn validate_currency_code_rejects_wrong_length() {
        assert!(validate_currency_code("AU").is_err());
        assert!(validate_currency_code("AUDD").is_err());
        assert!(validate_currency_code("").is_err());
    }

    #[test]
    fn validate_currency_code_rejects_lowercase_or_non_letters() {
        assert!(validate_currency_code("aud").is_err());
        assert!(validate_currency_code("A1D").is_err());
        assert!(validate_currency_code("A$D").is_err());
    }

    /// The case that makes `Deleted` its own branch rather than falling out of
    /// the same logic as `Open`/`Closed`: a deleted-but-still-assigned ticket
    /// must drop `instance_assignee` too, not just `instance_visible` — "assigned
    /// to me" must never surface a deleted ticket.
    #[test]
    fn markers_deleted_assigned_still_drops_assignee_marker() {
        let m = compute_ticket_markers("inst1", TicketStatus::Deleted, Some("user1"));
        assert_eq!(m.instance_status, "inst1#deleted");
        assert_eq!(m.instance_visible, None);
        assert_eq!(
            m.instance_assignee, None,
            "a deleted ticket must never carry an instance_assignee marker, even if it has an assignee_user_id"
        );
    }

    fn expense(detail: ExpenseDetail) -> Expense {
        Expense {
            id: "e".into(),
            instance_id: "i".into(),
            fields: ExpenseFields {
                project_id: None,
                date: "2026-07-01".into(),
                category: ExpenseCategory::PhoneInternet,
                description: None,
                detail,
                brand_id: None,
            },
            billable_item_id: None,
            receipts: vec![],
            created_by_user_id: "u".into(),
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn expense_categories_round_trip_and_group_by_tax_label() {
        for c in ExpenseCategory::ALL {
            assert_eq!(ExpenseCategory::parse(c.as_str()), Some(c));
        }
        // The pre-split category still loads.
        assert_eq!(
            ExpenseCategory::parse("rent_utilities"),
            Some(ExpenseCategory::Utilities)
        );
        assert_eq!(ExpenseCategory::parse("nope"), None);
        // `ALL` is in picker order: grouped by label, in the schedule's
        // order, and every label is reachable.
        let labels: Vec<TaxLabel> = ExpenseCategory::ALL.iter().map(|c| c.tax_label()).collect();
        assert!(labels.windows(2).all(|w| w[0] <= w[1]), "{labels:?}");
        for l in TaxLabel::ALL {
            assert!(labels.contains(&l), "{l:?} has no category");
        }
    }

    #[test]
    fn cost_is_what_was_paid_less_gst_claimed_back() {
        let materials = expense(ExpenseDetail::Purchase {
            supplier: "Hardware Co".into(),
            total_cents: 11_000,
            gst_cents: Some(1_000),
            business_use_percent: None,
            gst_not_claimable: false,
            asset: false,
        });
        assert_eq!(materials.cost_cents(true), 10_000);
        assert_eq!(materials.cost_cents(false), 11_000);
        let lunch = expense(ExpenseDetail::Purchase {
            supplier: "Cafe".into(),
            total_cents: 2_200,
            gst_cents: Some(200),
            business_use_percent: None,
            gst_not_claimable: true,
            asset: false,
        });
        // Registered, but this GST never comes back.
        assert_eq!(lunch.cost_cents(true), 2_200);
    }

    #[test]
    fn deductible_is_the_business_share_less_gst_claimed_back() {
        let half_phone = expense(ExpenseDetail::Purchase {
            supplier: "Telco".into(),
            total_cents: 11_000,
            gst_cents: Some(1_000),
            business_use_percent: Some(50),
            gst_not_claimable: false,
            asset: false,
        });
        // Registered: half the GST comes back on the BAS, so it isn't also
        // deducted.
        assert_eq!(half_phone.claimable_gst_cents(true), 500);
        assert_eq!(half_phone.deductible_cents(true), 5_000);
        // Not registered: nothing comes back; the GST is part of the cost.
        assert_eq!(half_phone.claimable_gst_cents(false), 0);
        assert_eq!(half_phone.deductible_cents(false), 5_500);

        let lunch = expense(ExpenseDetail::Purchase {
            supplier: "Cafe".into(),
            total_cents: 2_200,
            gst_cents: Some(200),
            business_use_percent: None,
            gst_not_claimable: true,
            asset: false,
        });
        assert_eq!(lunch.deductible_cents(true), 2_200);

        let trip = expense(ExpenseDetail::VehicleKm {
            distance_tenths_km: 1_000,
            rate_cents_per_km: 88,
        });
        assert_eq!(trip.deductible_cents(true), 8_800);
        assert_eq!(trip.deductible_cents(false), 8_800);
    }
}
