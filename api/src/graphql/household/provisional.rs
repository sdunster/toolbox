//! Provisional transactions (see CLAUDE.md's "Provisional transactions" entry).
//! See `household::service::provisional`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::provisional;

use super::enrichment::HouseholdEnrichmentField;
use super::transactions::HouseholdTransaction;
use crate::graphql::convert::into_all;

/// A purchase entered from its receipt.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdProvisionalInput {
    /// The account it was paid from — where its bank transaction is
    /// expected to turn up. Leave it out when that isn't known: candidates
    /// are then looked for in every account, and matching it to its bank
    /// transaction settles the account.
    pub account_id: Option<ID>,
    /// `YYYY-MM-DD`, the day of the purchase.
    pub date: String,
    /// Signed from the account's side: a purchase is negative, a refund
    /// positive.
    pub amount_cents: i64,
    /// Defaults to the account's currency; required without `accountId`.
    pub currency: Option<String>,
    /// What it was, in a few words — usually the merchant as the receipt
    /// names it (at most 200 characters).
    pub description: String,
    /// What it was entered from (an email's Message-ID, a receipt or order
    /// number; at most 300 characters). Entering the same one again
    /// returns the transaction already there.
    pub source_ref: Option<String>,
}

impl From<HouseholdProvisionalInput> for provisional::ProvisionalInput {
    fn from(i: HouseholdProvisionalInput) -> Self {
        Self {
            account_id: i.account_id.map(|a| a.0),
            date: i.date,
            amount_cents: i.amount_cents,
            currency: i.currency,
            description: i.description,
            source_ref: i.source_ref,
        }
    }
}

/// What `updateHouseholdProvisionalTransaction` corrects: only what is
/// passed changes. The `sourceRef` can't — it is the idempotency key the
/// row was entered under.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdProvisionalUpdateInput {
    /// Move it to another account. An account can't be taken off.
    pub account_id: Option<ID>,
    /// `YYYY-MM-DD`.
    pub date: Option<String>,
    /// Signed from the account's side: a purchase is negative.
    pub amount_cents: Option<i64>,
    /// ISO code. Never defaulted: an edit that names none keeps the
    /// row's own, even when the account changes.
    pub currency: Option<String>,
    pub description: Option<String>,
}

impl From<HouseholdProvisionalUpdateInput> for provisional::ProvisionalUpdate {
    fn from(i: HouseholdProvisionalUpdateInput) -> Self {
        Self {
            account_id: i.account_id.map(|a| a.0),
            date: i.date,
            amount_cents: i.amount_cents,
            currency: i.currency,
            description: i.description,
        }
    }
}

/// `createHouseholdProvisionalTransaction`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalCreateResult {
    /// The provisional transaction — new, or the one already entered from
    /// the same `sourceRef`. `null` when nothing was created because
    /// `candidates` were found.
    pub transaction: Option<HouseholdTransaction>,
    pub created: bool,
    /// The same `sourceRef` was entered before; `transaction` is that one
    /// (which may since have been matched or voided).
    pub already_exists: bool,
    /// Imported transactions that could already be this purchase (the
    /// same amount, within a week). When there are any and `createAnyway`
    /// wasn't passed, nothing is created: attach the receipt to the right
    /// one instead.
    pub candidates: Vec<HouseholdTransaction>,
}

impl From<provisional::Created> for HouseholdProvisionalCreateResult {
    fn from(c: provisional::Created) -> Self {
        Self {
            transaction: c.transaction.map(Into::into),
            created: c.created,
            already_exists: c.already_exists,
            candidates: into_all(c.candidates),
        }
    }
}

/// An open provisional transaction and where it stands.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalItem {
    pub transaction: HouseholdTransaction,
    /// Its account's imports have gone a week or more past it and it is
    /// still unmatched: its bank transaction is probably there under
    /// another amount or date (and counted twice), or it never reached
    /// the account. Without an account: every open account in its currency
    /// has been imported that far.
    pub stale: bool,
    /// Imported transactions that could be its bank side — the same
    /// amount, within a week — closest first.
    pub candidates: Vec<HouseholdTransaction>,
}

impl From<provisional::Waiting> for HouseholdProvisionalItem {
    fn from(w: provisional::Waiting) -> Self {
        Self {
            transaction: w.transaction.into(),
            stale: w.stale,
            candidates: into_all(w.candidates),
        }
    }
}

/// A provisional transaction and the imported one it could be matched to.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalSuggestion {
    pub provisional: HouseholdTransaction,
    pub transaction: HouseholdTransaction,
    pub days_apart: i32,
}

impl From<provisional::Suggestion> for HouseholdProvisionalSuggestion {
    fn from(s: provisional::Suggestion) -> Self {
        Self {
            provisional: s.provisional.into(),
            transaction: s.transaction.into(),
            days_apart: s.days_apart as i32,
        }
    }
}

/// `matchHouseholdProvisionalTransaction`/`unmatch…`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalMatchResult {
    /// The imported transaction, as it is now.
    pub transaction: HouseholdTransaction,
    /// The provisional one, as it is now.
    pub provisional: HouseholdTransaction,
    /// `false` when they were already matched (or unmatched): nothing was
    /// written.
    pub changed: bool,
    /// Fields the imported transaction took from the provisional one (on
    /// an unmatch: fields put back as they were).
    pub taken: Vec<HouseholdEnrichmentField>,
    /// Fields the provisional one had that the imported one kept its own
    /// value for, because a person set or confirmed it.
    pub kept: Vec<HouseholdEnrichmentField>,
    /// The amounts differ, so the split was scaled to the imported amount.
    pub splits_scaled: bool,
    /// The split couldn't be scaled (a part would round to nothing) and
    /// was left behind.
    pub splits_dropped: bool,
    /// Receipts that changed hands.
    pub receipts_moved: i32,
}

impl From<provisional::Matched> for HouseholdProvisionalMatchResult {
    fn from(m: provisional::Matched) -> Self {
        Self {
            transaction: m.transaction.into(),
            provisional: m.provisional.into(),
            changed: m.changed,
            taken: into_all(m.taken),
            kept: into_all(m.kept),
            splits_scaled: m.splits_scaled,
            splits_dropped: m.splits_dropped,
            receipts_moved: m.receipts_moved as i32,
        }
    }
}

pub(super) struct HouseholdProvisionalQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdProvisionalQuery<A> {
    /// Provisional transactions still waiting for their bank transaction
    /// (entered from a receipt by `createHouseholdProvisionalTransaction`,
    /// not yet matched or voided), oldest first — each with whether it is
    /// `stale` and the imported transactions that could be its bank side.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_provisional_transactions(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdProvisionalItem>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            provisional::list(&**app, actor(ctx), instance_id.as_str()).await?,
        ))
    }
}

pub(super) struct HouseholdProvisionalMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdProvisionalMutation<A>
{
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
        input: HouseholdProvisionalInput,
        enrichment: Option<super::enrichment::HouseholdEnrichmentInput>,
        confidence: Option<i32>,
        #[graphql(default = false)] create_anyway: bool,
    ) -> Result<HouseholdProvisionalCreateResult> {
        Ok(provisional::create(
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
    ) -> Result<HouseholdProvisionalMatchResult> {
        Ok(provisional::match_to(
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
    ) -> Result<HouseholdProvisionalMatchResult> {
        Ok(provisional::unmatch(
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
        input: HouseholdProvisionalUpdateInput,
    ) -> Result<HouseholdTransaction> {
        Ok(provisional::update(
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
        Ok(provisional::void(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            txn_id.as_str(),
            reason.as_deref(),
        )
        .await?
        .into())
    }
}
