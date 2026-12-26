//! Events: the one-offs a transaction can belong to. See
//! `household::service::events`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::events;

use crate::graphql::convert::into_all;

/// A one-off a household's transactions can belong to — a trip, a build
/// (`householdEvents`). A transaction's `eventId` is one of these.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdEvent {
    pub id: ID,
    /// Unique in the household, ignoring case.
    pub name: String,
    /// What belongs to it: dates, places, the kinds of transaction.
    pub description: Option<String>,
    /// Hidden, and no longer given to transactions; those that have it keep
    /// it.
    pub archived: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<db::HouseholdEvent> for HouseholdEvent {
    fn from(e: db::HouseholdEvent) -> Self {
        Self {
            id: ID(e.id),
            name: e.name,
            description: e.description,
            archived: e.archived,
            created_at: e.created_at as i64,
            updated_at: e.updated_at as i64,
        }
    }
}

pub(super) struct HouseholdEventsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdEventsQuery<A> {
    /// A household instance's events — the one-offs a transaction's `event`
    /// can name — by name. Archived ones only with `includeArchived`.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_events(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_archived: bool,
    ) -> Result<Vec<HouseholdEvent>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(into_all(
            events::list(&**app, actor(ctx), instance_id.as_str(), include_archived).await?,
        ))
    }
}

pub(super) struct HouseholdEventsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdEventsMutation<A>
{
    /// Add an event — a one-off (a trip, a build) transactions can belong
    /// to, so it can be left out of baseline spending. A transaction's
    /// `eventId` names one. Names are unique in the household, ignoring
    /// case; `description` says what belongs (dates, places, kinds of
    /// transaction). Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_event(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        name: String,
        description: Option<String>,
    ) -> Result<HouseholdEvent> {
        Ok(events::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            &name,
            description.as_deref(),
        )
        .await?
        .into())
    }

    /// Change an event's name, description and whether it is archived.
    /// Only what is given changes; a blank `description` removes it. An
    /// archived event is hidden and can't be given to a transaction; those
    /// that have it keep it. There is no delete. Member; `NOT_FOUND` for
    /// an id the household doesn't have.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn update_household_event(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        id: ID,
        name: Option<String>,
        description: Option<String>,
        archived: Option<bool>,
    ) -> Result<HouseholdEvent> {
        Ok(events::update(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            id.as_str(),
            name.as_deref(),
            description.as_deref(),
            archived,
        )
        .await?
        .into())
    }
}
