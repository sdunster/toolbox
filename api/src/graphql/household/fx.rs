//! Exchange rates. See `household::service::fx`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::fx;

use crate::graphql::convert::into_all;

/// One day's exchange rate (`household_fx_rate`).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdFxRate {
    /// `AUDUSD` — base AUD, quote USD: `rate` is USD per 1 AUD.
    pub pair: String,
    /// `YYYY-MM-DD`. For a lookup this is the rate's own date, which is
    /// before the asked-for one when that day (a weekend, a holiday) has none.
    pub date: String,
    /// As published, e.g. `"0.6828"`.
    pub rate: String,
    /// `rate` × 1,000,000 — what conversions use, never a float.
    pub rate_micros: i64,
    /// Where it was loaded from, e.g. `rba_f11`.
    pub source: String,
}

impl From<db::FxRate> for HouseholdFxRate {
    fn from(r: db::FxRate) -> Self {
        Self {
            pair: r.pair,
            date: r.date,
            rate: r.rate,
            rate_micros: r.rate_micros as i64,
            source: r.source,
        }
    }
}

/// `importHouseholdFxRates`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct FxImportResult {
    pub pair: String,
    /// Distinct dates written (re-importing a date overwrites it).
    pub imported: i32,
    /// Rows with a date but no usable rate (empty cell, `CLOSED`, …).
    pub skipped: i32,
    pub first_date: Option<String>,
    pub last_date: Option<String>,
}

impl From<fx::FxImport> for FxImportResult {
    fn from(r: fx::FxImport) -> Self {
        Self {
            pair: r.pair,
            imported: r.imported as i32,
            skipped: r.skipped as i32,
            first_date: r.first_date,
            last_date: r.last_date,
        }
    }
}

pub(super) struct HouseholdFxQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdFxQuery<A> {
    /// The exchange rate in force on `date` for a household instance: the
    /// nearest rate dated on or before it (weekends and holidays have none),
    /// or `null` when nothing is loaded that early. `pair` is `AUDUSD`
    /// (USD per 1 AUD). Member; refuses another kind of instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_fx_rate(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        date: String,
        #[graphql(default = "AUDUSD")] pair: String,
    ) -> Result<Option<HouseholdFxRate>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(
            fx::rate_on_or_before(&**app, actor(ctx), instance_id.as_str(), &date, &pair)
                .await?
                .map(Into::into),
        )
    }

    /// A household instance's exchange rates dated `from..=to` (`YYYY-MM-DD`,
    /// at most two years), oldest first. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_fx_rates(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        #[graphql(default = "AUDUSD")] pair: String,
    ) -> Result<Vec<HouseholdFxRate>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            fx::rates_in_range(&**app, actor(ctx), instance_id.as_str(), &from, &to, &pair).await?,
        ))
    }
}

pub(super) struct HouseholdFxMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdFxMutation<A>
{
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
            fx::import(&*self.app, actor(ctx).writer()?, instance_id.as_str(), &csv)
                .await?
                .into(),
        )
    }
}
