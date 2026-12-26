//! Merchants. See `household::service::merchants`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::merchants;

use crate::graphql::convert::into_all;

/// Who a transaction was with (`household_merchant`).
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdMerchant {
    pub id: ID,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<db::HouseholdMerchant> for HouseholdMerchant {
    fn from(m: db::HouseholdMerchant) -> Self {
        Self {
            id: ID(m.id),
            name: m.name,
            created_at: m.created_at as i64,
            updated_at: m.updated_at as i64,
        }
    }
}

pub(super) struct HouseholdMerchantsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdMerchantsQuery<A> {
    /// A household instance's merchants, by name. Member; refuses another
    /// kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_merchants(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdMerchant>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            merchants::list(&**app, actor(ctx), instance_id.as_str()).await?,
        ))
    }
}

pub(super) struct HouseholdMerchantsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdMerchantsMutation<A>
{
    /// Add a merchant to a household instance. Names are unique in the
    /// household, ignoring case. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_merchant(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        name: String,
    ) -> Result<HouseholdMerchant> {
        Ok(merchants::create(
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
            merchants::rename(&*self.app, actor(ctx).writer()?, id.as_str(), &name)
                .await?
                .into(),
        )
    }
}
