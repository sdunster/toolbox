//! Enrichment: what a transaction means, and who said so. See
//! `household::service::enrichment`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::enrichment;
use crate::{db, household};

use super::links::HouseholdTxnLinks;
use super::rules::HouseholdSpreadMonths;
use super::transactions::HouseholdTransaction;
use crate::graphql::convert::into_all;

/// What a transaction is, for reporting. Only `SPEND` (net of `REFUND`) is
/// spending.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdTxnKind {
    Spend,
    Income,
    /// Money moving between accounts — never spending or income by itself.
    Transfer,
    Refund,
    Fee,
    Interest,
    /// Buying or selling investments.
    Investment,
    Tax,
    /// A zero-amount line the bank uses for a message; counted nowhere.
    Notice,
}

impl From<db::TxnKind> for HouseholdTxnKind {
    fn from(k: db::TxnKind) -> Self {
        use db::TxnKind as K;
        match k {
            K::Spend => Self::Spend,
            K::Income => Self::Income,
            K::Transfer => Self::Transfer,
            K::Refund => Self::Refund,
            K::Fee => Self::Fee,
            K::Interest => Self::Interest,
            K::Investment => Self::Investment,
            K::Tax => Self::Tax,
            K::Notice => Self::Notice,
        }
    }
}

impl From<HouseholdTxnKind> for db::TxnKind {
    fn from(k: HouseholdTxnKind) -> Self {
        use HouseholdTxnKind as K;
        match k {
            K::Spend => Self::Spend,
            K::Income => Self::Income,
            K::Transfer => Self::Transfer,
            K::Refund => Self::Refund,
            K::Fee => Self::Fee,
            K::Interest => Self::Interest,
            K::Investment => Self::Investment,
            K::Tax => Self::Tax,
            K::Notice => Self::Notice,
        }
    }
}

/// An enrichment field.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdEnrichmentField {
    Kind,
    Category,
    Merchant,
    Tags,
    Beneficiary,
    Essential,
    Business,
    Event,
    /// The link to the other side of a transfer (`transferTxnId`).
    Transfer,
    /// A refund's link to its purchase (`refundOfTxnId`).
    Refund,
    /// The parts it is split into (`splits`).
    Splits,
    /// The link to a finance instance's record (`financeLink`).
    Finance,
    /// The days it covers (`spread`).
    Spread,
    /// What it came to in AUD, exactly (`audCents`).
    AudAmount,
}

impl From<household::enrich::Field> for HouseholdEnrichmentField {
    fn from(f: household::enrich::Field) -> Self {
        use household::enrich::Field as F;
        match f {
            F::Kind => Self::Kind,
            F::Category => Self::Category,
            F::Merchant => Self::Merchant,
            F::Tags => Self::Tags,
            F::Beneficiary => Self::Beneficiary,
            F::Essential => Self::Essential,
            F::Business => Self::Business,
            F::Event => Self::Event,
            F::Transfer => Self::Transfer,
            F::Refund => Self::Refund,
            F::Splits => Self::Splits,
            F::Finance => Self::Finance,
            F::Spread => Self::Spread,
            F::AudAmount => Self::AudAmount,
        }
    }
}

impl From<HouseholdEnrichmentField> for household::enrich::Field {
    fn from(f: HouseholdEnrichmentField) -> Self {
        use HouseholdEnrichmentField as F;
        match f {
            F::Kind => Self::Kind,
            F::Category => Self::Category,
            F::Merchant => Self::Merchant,
            F::Tags => Self::Tags,
            F::Beneficiary => Self::Beneficiary,
            F::Essential => Self::Essential,
            F::Business => Self::Business,
            F::Event => Self::Event,
            F::Transfer => Self::Transfer,
            F::Refund => Self::Refund,
            F::Splits => Self::Splits,
            F::Finance => Self::Finance,
            F::Spread => Self::Spread,
            F::AudAmount => Self::AudAmount,
        }
    }
}

/// Who set an enrichment field.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdEnrichmentSource {
    /// A deterministic rule.
    Rule,
    /// Proposed by an AI client.
    Llm,
    /// A person.
    Human,
}

impl From<db::EnrichmentSource> for HouseholdEnrichmentSource {
    fn from(s: db::EnrichmentSource) -> Self {
        match s {
            db::EnrichmentSource::Rule => Self::Rule,
            db::EnrichmentSource::Llm => Self::Llm,
            db::EnrichmentSource::Human => Self::Human,
        }
    }
}

/// Where one enrichment field's value came from.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdFieldProvenance {
    pub field: HouseholdEnrichmentField,
    pub source: HouseholdEnrichmentSource,
    /// 0–100.
    pub confidence: i32,
    /// A person confirmed it; a proposal never overwrites it.
    pub confirmed: bool,
    /// The rule that set it, when `source` is `RULE`.
    pub rule_id: Option<ID>,
}

pub(super) fn provenance_of(e: &db::TxnEnrichment) -> Vec<HouseholdFieldProvenance> {
    household::enrich::Field::ALL
        .into_iter()
        .filter_map(|f| {
            e.prov.get(f.as_str()).map(|p| HouseholdFieldProvenance {
                field: f.into(),
                source: p.source.into(),
                confidence: p.confidence.into(),
                confirmed: p.confirmed,
                rule_id: p.rule_id.clone().map(ID),
            })
        })
        .collect()
}

/// A transaction's enrichment values.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdEnrichmentValues {
    pub kind: Option<HouseholdTxnKind>,
    /// A category id from `householdCategories` (`food.groceries`).
    pub category: Option<String>,
    pub merchant_id: Option<ID>,
    pub tags: Vec<String>,
    /// Who it was for; `null` means the household.
    pub beneficiary_person_id: Option<ID>,
    pub essential: Option<bool>,
    /// For the sole-trader business, not the household.
    pub business: Option<bool>,
    /// The event it belongs to — a one-off such as a trip or a build
    /// (`householdEvents`).
    pub event_id: Option<ID>,
    /// The days it covers, when that isn't just the day it was paid: its
    /// spending is counted over them, pro rata by day.
    pub spread: Option<HouseholdSpread>,
    /// Only on a rule's `set`: the spread it gives each transaction, in
    /// months from that transaction's date.
    pub spread_months: Option<HouseholdSpreadMonths>,
    /// On a transaction in another currency: what it came to in AUD,
    /// exactly, as a receipt or purchase confirmation says
    /// (`setHouseholdAudAmount`). A magnitude, always positive — the sign
    /// is `amountCents`'s. Reports use it in place of a converted figure.
    /// Never on a rule's `set`.
    pub aud_cents: Option<i64>,
}

/// The days a payment covers, both inclusive.
#[derive(SimpleObject, Clone, Debug, PartialEq, Eq)]
pub struct HouseholdSpread {
    pub from: String,
    pub to: String,
}

impl From<&db::TxnSpread> for HouseholdSpread {
    fn from(s: &db::TxnSpread) -> Self {
        Self {
            from: s.from.clone(),
            to: s.to.clone(),
        }
    }
}

/// The days a payment covers, given one of two ways: `from` and `to`
/// (both inclusive, anywhere relative to the payment), or `months` from
/// the transaction's posted date — forward from it (12 months paid on 14
/// March cover to 13 March), or back to it with `backward` (a bill paid in
/// arrears). Stored as dates. At most three years.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdSpreadInput {
    /// `YYYY-MM-DD`; with `to`, instead of `months`.
    pub from: Option<String>,
    pub to: Option<String>,
    /// 1–36; instead of `from` and `to`.
    pub months: Option<i32>,
    /// With `months`: the months end on the posted date instead of
    /// starting on it. Default false.
    pub backward: Option<bool>,
}

impl From<HouseholdSpreadInput> for enrichment::SpreadInput {
    fn from(s: HouseholdSpreadInput) -> Self {
        Self {
            from: s.from,
            to: s.to,
            months: s.months,
            backward: s.backward,
        }
    }
}

impl From<&db::TxnEnrichment> for HouseholdEnrichmentValues {
    fn from(e: &db::TxnEnrichment) -> Self {
        Self {
            kind: e.kind.map(Into::into),
            category: e.category.clone(),
            merchant_id: e.merchant_id.clone().map(ID),
            tags: e.tags.clone(),
            beneficiary_person_id: e.beneficiary_person_id.clone().map(ID),
            essential: e.essential,
            business: e.business,
            event_id: e.event_id.clone().map(ID),
            spread: e.spread.as_ref().map(Into::into),
            spread_months: None,
            aud_cents: e.aud_cents,
        }
    }
}

/// Enrichment values to set; a field left out is left alone. A blank string
/// or an empty `tags` is refused — clearing is `clear` on a confirmation.
#[derive(InputObject, Clone, Debug, Default)]
pub struct HouseholdEnrichmentInput {
    pub kind: Option<HouseholdTxnKind>,
    /// A category id from `householdCategories`.
    pub category: Option<String>,
    /// A merchant of this household (`householdMerchants`).
    pub merchant_id: Option<ID>,
    /// Lowercased and de-duplicated; at most 10.
    pub tags: Option<Vec<String>>,
    /// A person of this household.
    pub beneficiary_person_id: Option<ID>,
    pub essential: Option<bool>,
    pub business: Option<bool>,
    /// An event of this household (`householdEvents`), not archived.
    pub event_id: Option<ID>,
    /// The days it covers, so its spending is counted over them instead
    /// of on the day it was paid. Not on a linked transfer; on a rule,
    /// `months` only.
    pub spread: Option<HouseholdSpreadInput>,
}

/// One transaction's proposed enrichment.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdEnrichmentProposal {
    pub txn_id: ID,
    #[graphql(flatten)]
    pub values: HouseholdEnrichmentInput,
    /// 0–100: how sure the proposer is, across the fields given.
    pub confidence: i32,
}

/// One transaction's confirmation: `values` are set as the person's own,
/// `clear` removes fields, and every other field already set is confirmed.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdEnrichmentConfirmation {
    pub txn_id: ID,
    #[graphql(flatten)]
    pub values: HouseholdEnrichmentInput,
    #[graphql(default)]
    pub clear: Vec<HouseholdEnrichmentField>,
}

/// What a propose/confirm did to one transaction.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdEnrichmentResult {
    pub transaction: HouseholdTransaction,
    /// Fields that changed (set, cleared or confirmed).
    pub applied: Vec<HouseholdEnrichmentField>,
    /// Proposed fields left alone because a person set or confirmed them.
    pub skipped: Vec<HouseholdEnrichmentField>,
}

/// An assignable category (the list is fixed in code).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdCategory {
    /// `group.leaf` — what a transaction stores.
    pub id: String,
    pub group: String,
    pub label: String,
}

/// `householdCategories`.
pub fn categories() -> Vec<HouseholdCategory> {
    household::category::CATEGORIES
        .iter()
        .map(|c| HouseholdCategory {
            id: c.id.to_string(),
            group: c.group_label.to_string(),
            label: c.label.to_string(),
        })
        .collect()
}

impl From<HouseholdEnrichmentInput> for enrichment::EnrichmentInput {
    fn from(v: HouseholdEnrichmentInput) -> Self {
        Self {
            kind: v.kind.map(Into::into),
            category: v.category,
            merchant_id: v.merchant_id.map(|i| i.0),
            tags: v.tags,
            beneficiary_person_id: v.beneficiary_person_id.map(|i| i.0),
            essential: v.essential,
            business: v.business,
            event_id: v.event_id.map(|i| i.0),
            spread: v.spread.map(Into::into),
        }
    }
}

impl From<HouseholdEnrichmentProposal> for enrichment::Proposal {
    fn from(p: HouseholdEnrichmentProposal) -> Self {
        Self {
            txn_id: p.txn_id.0,
            values: p.values.into(),
            confidence: p.confidence,
        }
    }
}

impl From<HouseholdEnrichmentConfirmation> for enrichment::Confirmation {
    fn from(c: HouseholdEnrichmentConfirmation) -> Self {
        Self {
            txn_id: c.txn_id.0,
            values: c.values.into(),
            clear: into_all(c.clear),
        }
    }
}

impl From<enrichment::Enriched> for HouseholdEnrichmentResult {
    fn from(e: enrichment::Enriched) -> Self {
        Self {
            transaction: e.txn.into(),
            applied: into_all(e.applied),
            skipped: into_all(e.skipped),
        }
    }
}

/// How an enrichment change was made.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdEnrichmentAction {
    Propose,
    Confirm,
    /// A follow-up flag was set or cleared; `fields` is empty and the
    /// values didn't change.
    FollowUp,
    /// A provisional transaction was matched to this one and its values
    /// merged in (`matchHouseholdProvisionalTransaction`).
    Match,
    /// That match was undone and the values put back as they were.
    Unmatch,
    /// A provisional transaction's own facts (date, amount, currency,
    /// description, account) were corrected; `fields` is empty and the
    /// values didn't change (`updateHouseholdProvisionalTransaction`).
    Edit,
}

/// One change to a transaction's enrichment (`household_enrichment_event`).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdEnrichmentEvent {
    pub id: ID,
    pub created_at: i64,
    pub action: HouseholdEnrichmentAction,
    pub source: HouseholdEnrichmentSource,
    /// The proposal's confidence (none for a confirmation).
    pub confidence: Option<i32>,
    /// The fields that changed.
    pub fields: Vec<HouseholdEnrichmentField>,
    /// The enrichment after the change.
    pub after: HouseholdEnrichmentValues,
    /// The links and split after the change.
    pub links_after: HouseholdTxnLinks,
}

impl From<db::HouseholdEnrichmentEvent> for HouseholdEnrichmentEvent {
    fn from(e: db::HouseholdEnrichmentEvent) -> Self {
        Self {
            id: ID(e.id),
            created_at: e.created_at as i64,
            action: match e.action {
                db::EnrichmentAction::Propose => HouseholdEnrichmentAction::Propose,
                db::EnrichmentAction::Confirm => HouseholdEnrichmentAction::Confirm,
                db::EnrichmentAction::FollowUp => HouseholdEnrichmentAction::FollowUp,
                db::EnrichmentAction::Match => HouseholdEnrichmentAction::Match,
                db::EnrichmentAction::Unmatch => HouseholdEnrichmentAction::Unmatch,
                db::EnrichmentAction::Edit => HouseholdEnrichmentAction::Edit,
            },
            source: e.source.into(),
            confidence: e.confidence.map(Into::into),
            fields: e
                .fields
                .iter()
                .filter_map(|f| household::enrich::Field::parse(f))
                .map(Into::into)
                .collect(),
            after: (&e.after).into(),
            links_after: (&e.after).into(),
        }
    }
}

pub(super) struct HouseholdEnrichmentQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdEnrichmentQuery<A> {
    /// The household category list — fixed in code, the same for every
    /// household. A transaction's `category` is one of these ids.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_categories(&self) -> Vec<HouseholdCategory> {
        categories()
    }

    /// Every change to one transaction's enrichment, newest first. Any
    /// member; `NOT_FOUND` for a transaction that's missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_enrichment_history(
        &self,
        ctx: &Context<'_>,
        txn_id: ID,
    ) -> Result<Vec<HouseholdEnrichmentEvent>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            enrichment::history(&**app, actor(ctx), txn_id.as_str()).await?,
        ))
    }
}

pub(super) struct HouseholdEnrichmentMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdEnrichmentMutation<A>
{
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
            enrichment::propose(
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
            enrichment::confirm(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &into_all(confirmations),
            )
            .await?,
        ))
    }
}
