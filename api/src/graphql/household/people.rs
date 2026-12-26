//! The people of a household. See `household::service::people`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, InputObject, Object};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::people;

/// `household_person.kind`.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdPersonKindType {
    Adult,
    Child,
}

impl From<db::HouseholdPersonKind> for HouseholdPersonKindType {
    fn from(k: db::HouseholdPersonKind) -> Self {
        match k {
            db::HouseholdPersonKind::Adult => Self::Adult,
            db::HouseholdPersonKind::Child => Self::Child,
        }
    }
}

impl From<HouseholdPersonKindType> for db::HouseholdPersonKind {
    fn from(k: HouseholdPersonKindType) -> Self {
        match k {
            HouseholdPersonKindType::Adult => Self::Adult,
            HouseholdPersonKindType::Child => Self::Child,
        }
    }
}

/// `createHouseholdPerson`/`updateHouseholdPerson`'s argument (update is a
/// full replace).
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdPersonInput {
    pub name: String,
    pub kind: HouseholdPersonKindType,
}

impl From<HouseholdPersonInput> for people::PersonInput {
    fn from(p: HouseholdPersonInput) -> Self {
        Self {
            name: p.name,
            kind: p.kind.into(),
        }
    }
}

/// A `household_person` row. See `db::HouseholdPerson`.
pub struct HouseholdPerson<A> {
    _marker: PhantomData<A>,
    rec: db::HouseholdPerson,
}

impl<A> HouseholdPerson<A> {
    pub fn new(rec: db::HouseholdPerson) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> HouseholdPerson<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.fields.name
    }
    async fn kind(&self) -> HouseholdPersonKindType {
        self.rec.fields.kind.into()
    }
    async fn archived(&self) -> bool {
        self.rec.archived
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

pub(super) struct HouseholdPeopleQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdPeopleQuery<A> {
    /// The people of a household instance (account holders and who
    /// spending is for), by name. Archived ones are hidden unless
    /// `includeArchived`. Member; refuses another kind of instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_people(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_archived: bool,
    ) -> Result<Vec<HouseholdPerson<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(
            people::list(&**app, actor(ctx), instance_id.as_str(), include_archived)
                .await?
                .into_iter()
                .map(HouseholdPerson::new)
                .collect(),
        )
    }

    /// One household person by id — `null` when missing or in an instance
    /// the caller isn't a member of, alike.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_person(
        &self,
        ctx: &Context<'_>,
        id: ID,
    ) -> Result<Option<HouseholdPerson<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(people::get(&**app, actor(ctx), id.as_str())
            .await?
            .map(HouseholdPerson::new))
    }
}

pub(super) struct HouseholdPeopleMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdPeopleMutation<A>
{
    /// Add a person to a household instance. Member; refuses another kind of
    /// instance. See `HouseholdPersonInput`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_person(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: HouseholdPersonInput,
    ) -> Result<HouseholdPerson<A>> {
        Ok(HouseholdPerson::new(
            people::create(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &input.into(),
            )
            .await?,
        ))
    }

    /// Full-replace a household person, including `archived` (default
    /// `false`). There is no delete. `NOT_FOUND` for missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_person(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: HouseholdPersonInput,
        #[graphql(default)] archived: bool,
    ) -> Result<HouseholdPerson<A>> {
        Ok(HouseholdPerson::new(
            people::update(
                &*self.app,
                actor(ctx).writer()?,
                id.as_str(),
                &input.into(),
                archived,
            )
            .await?,
        ))
    }
}
