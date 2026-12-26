//! Balance checks. See `household::service::balances`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::balances;

use super::imports::ReconciliationStatusType;
use crate::graphql::convert::into_all;

/// A closing balance read off a statement (`household_balance_check`), with
/// what the imported transactions say about it — worked out on every read.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdBalanceCheck {
    pub id: ID,
    pub account_id: ID,
    /// `YYYY-MM-DD`: the balance is the account's at the end of this day.
    pub date: String,
    /// Signed from the account's perspective (money owed is negative).
    pub balance_cents: i64,
    pub note: Option<String>,
    /// `OK`: the transactions agree. `MISMATCH`: they give `expectedCents`.
    /// `UNCHECKED`: nothing to compare with yet — see `detail`.
    pub status: ReconciliationStatusType,
    /// The balance the transactions give (none when unchecked).
    pub expected_cents: Option<i64>,
    /// `balanceCents − expectedCents` (none when unchecked).
    pub difference_cents: Option<i64>,
    pub detail: Option<String>,
    pub created_at: i64,
}

impl From<balances::EvaluatedCheck> for HouseholdBalanceCheck {
    fn from(e: balances::EvaluatedCheck) -> Self {
        let (c, e) = (e.check, e.evaluation);
        Self {
            id: ID(c.id),
            account_id: ID(c.account_id),
            date: c.date,
            balance_cents: c.balance_cents,
            note: c.note,
            status: e.status.into(),
            expected_cents: e.expected_cents,
            difference_cents: e.expected_cents.map(|x| c.balance_cents - x),
            detail: e.detail,
            created_at: c.created_at as i64,
        }
    }
}

pub(super) struct HouseholdBalancesQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdBalancesQuery<A> {
    /// Balances read off statements, each with what the imported
    /// transactions say about it (`status`, worked out on every read) —
    /// every account's, grouped by account and oldest first, or one's.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_balance_checks(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
    ) -> Result<Vec<HouseholdBalanceCheck>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            balances::list(
                &**app,
                actor(ctx),
                instance_id.as_str(),
                account_id.as_ref().map(|a| a.as_str()),
            )
            .await?,
        ))
    }
}

pub(super) struct HouseholdBalancesMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdBalancesMutation<A>
{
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
        Ok(balances::record(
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
        Ok(ID(balances::remove(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
        )
        .await?))
    }
}
