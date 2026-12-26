//! The review queue and follow-up flags. See `household::service::review`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household;
use crate::household::service::review;

use super::transactions::HouseholdTransaction;
use crate::graphql::convert::{id_strings, into_all};

/// Why a transaction needs review.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdReviewReason {
    /// It has no kind yet, so no report can count it correctly.
    NoKind,
    /// A field was proposed with low confidence and nobody has confirmed it.
    LowConfidence,
}

#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdReviewItem {
    pub transaction: HouseholdTransaction,
    pub reason: HouseholdReviewReason,
}

/// `householdNeedsReview`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdReviewQueue {
    /// How many transactions need review in all; `items` holds the oldest
    /// `limit` of them.
    pub total: i32,
    pub items: Vec<HouseholdReviewItem>,
    /// Open import conflicts (`householdConflicts`), which also need a person.
    pub open_conflicts: i32,
    /// Transactions a person flagged for follow-up (`householdFollowUps`):
    /// they are waiting to be asked about those.
    pub follow_ups: i32,
    /// Provisional transactions still waiting for their bank transaction
    /// (`householdProvisionalTransactions`).
    pub provisional: i32,
    /// Those of them whose account's imports have gone a week past them:
    /// each wants matching to its bank transaction, or voiding.
    pub stale_provisional: i32,
}

impl From<review::ReviewQueue> for HouseholdReviewQueue {
    fn from(q: review::ReviewQueue) -> Self {
        use household::enrich::ReviewReason;
        Self {
            total: q.total,
            items: q
                .items
                .into_iter()
                .map(|(t, reason)| HouseholdReviewItem {
                    transaction: t.into(),
                    reason: match reason {
                        ReviewReason::NoKind => HouseholdReviewReason::NoKind,
                        ReviewReason::LowConfidence => HouseholdReviewReason::LowConfidence,
                    },
                })
                .collect(),
            open_conflicts: q.open_conflicts,
            follow_ups: q.follow_ups,
            provisional: q.provisional,
            stale_provisional: q.stale_provisional,
        }
    }
}

pub(super) struct HouseholdReviewQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdReviewQuery<A> {
    /// The review queue: transactions with no kind yet, or with a field
    /// proposed below `belowConfidence` that nobody has confirmed — oldest
    /// first, at most `limit` (≤ 200), with the total and the number of open
    /// import conflicts. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_needs_review(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
        #[graphql(default = 80)] below_confidence: i32,
        #[graphql(default = 50)] limit: i32,
    ) -> Result<HouseholdReviewQueue> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(review::queue(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            account_id.as_ref().map(|a| a.as_str()),
            below_confidence,
            limit,
        )
        .await?
        .into())
    }

    /// Every transaction with a value nobody has confirmed yet, oldest
    /// first — what the web's review page works through. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_unconfirmed_transactions(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdTransaction>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            review::unconfirmed(&**app, actor(ctx), instance_id.as_str()).await?,
        ))
    }

    /// The transactions a person flagged for follow-up
    /// (`flagHouseholdFollowUp`), oldest first: they are waiting to be asked
    /// about each. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_follow_ups(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdTransaction>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            review::follow_ups(&**app, actor(ctx), instance_id.as_str()).await?,
        ))
    }
}

pub(super) struct HouseholdReviewMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdReviewMutation<A>
{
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
            review::set_follow_up(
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
            review::set_follow_up(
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
}
