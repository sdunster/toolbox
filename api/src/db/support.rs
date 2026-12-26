//! Support: inbound addresses, API tokens, tickets and their messages, mail
//! delivery tracking and suppression, and broadcasts.

use super::{HasID, Result, ScanCursor, ScanPage};
use std::future::Future;

/// An instance-scoped integration credential (`mta_{id}.{secret}`) — see
/// `auth::AuthInfo::ApiToken`'s doc comment for what it authorises (exactly
/// `submitVerifiedTicket`, for `instance_id`, and nothing else) and
/// `auth::issue_api_token`/`auth::verify_token`'s `mta_` branch for how it's
/// minted and checked. As with [`UserToken`](super::UserToken), `id` is embedded in the token
/// string itself (the
/// house rule in `CLAUDE.md`'s "API tokens" entry: same id-in-token,
/// no-hash-GSI shape as the `+t{ticket_id}.{reply_token}` reply tag), so
/// [`crate::db::SupportStore::get_api_token`] is always a `GetItem` by id, never a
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
/// verification (`TouchLastUsed`), mirroring [`UserTokenUpdateShape`](super::UserTokenUpdateShape).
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

// ── broadcast ─────────────────────────────────────────────────────────────

/// What happened when a broadcast recipient's copy was handed to the mail
/// provider — written by the worker (`broadcast_send::run_batch`), one
/// recipient at a time (`Suppressed` by `sendBroadcast`, up front).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BroadcastSendStatus {
    /// Not attempted yet — waiting for a later batch.
    Pending,
    /// Claimed by a batch ([`SupportStore::claim_broadcast_recipient`]) and being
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
/// [`SupportStore::set_broadcast_send_result`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BroadcastSendResult {
    pub status: BroadcastSendStatus,
    pub provider_message_id: Option<String>,
    pub error: Option<String>,
}

/// The provider-reported half of a recipient's status — see
/// [`SupportStore::set_broadcast_delivery`] and
/// [`SupportStore::record_message_delivery`].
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
/// [`SupportStore::list_message_deliveries`] returns. An engagement row is the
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
    /// [`SupportStore::increment_ticket_counter`]'s atomic `ADD` — never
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

/// The answer to [`SupportStore::claim_processed_message`].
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
/// `graphql::support::tickets::Ticket::messages`, not only in the web UI).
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
    /// [`SupportStore::update_ticket_message`]'s `SetRfcMessageId` lands it — the
    /// row is always created first (see `support::service::tickets::reply`),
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
/// [`SupportStore::create_ticket_message`] time — because it's the one thing
/// that can't be known until *after* the row exists: a reply is persisted
/// first, then sent, then (only on success) stamped with the id SES
/// returned. See `support::service::tickets::reply`'s doc comment for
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

/// Storage for [support](self).
pub trait SupportStore: Sync {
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
    /// come from a prior [`SupportStore::increment_ticket_counter`] call —
    /// callers, not this method, own the counter/ticket-write sequencing.
    fn create_ticket(
        &self,
        instance_id: &str,
        number: u64,
        subject: &str,
        requester_emails: &[String],
        cc_emails: &[String],
    ) -> impl Future<Output = Result<Ticket>> + Send;
    /// [`SupportStore::create_ticket`] under an id the caller already holds — the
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
    /// another tenant's ticket. Collapsed through [`at_most_one`](super::at_most_one): the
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
    /// [`SupportStore::update_ticket_message`], since it isn't known until the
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
    /// [`SupportStore::create_ticket_message`] under an id the caller already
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
    /// when no message carries that id. Collapsed through [`at_most_one`](super::at_most_one):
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
