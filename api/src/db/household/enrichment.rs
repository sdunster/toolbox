//! What a transaction means, layered on the bank's facts: its enrichment and
//! history, and the merchants, events and rules that enrichment refers to.

use crate::db::HasID;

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

/// One transaction's part of [`super::HouseholdStore::update_household_txn_enrichments`].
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
