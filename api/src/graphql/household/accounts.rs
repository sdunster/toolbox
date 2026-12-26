//! Bank accounts and cards. See `household::service::accounts`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, Enum, ID, InputObject, Object};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::household::service::accounts;

use super::people::HouseholdPerson;

/// `household_account.account_type`.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum HouseholdAccountTypeEnum {
    Transaction,
    Savings,
    Offset,
    CreditCard,
    Mortgage,
    Loan,
    Brokerage,
    Other,
}

impl From<db::HouseholdAccountType> for HouseholdAccountTypeEnum {
    fn from(t: db::HouseholdAccountType) -> Self {
        use db::HouseholdAccountType as T;
        match t {
            T::Transaction => Self::Transaction,
            T::Savings => Self::Savings,
            T::Offset => Self::Offset,
            T::CreditCard => Self::CreditCard,
            T::Mortgage => Self::Mortgage,
            T::Loan => Self::Loan,
            T::Brokerage => Self::Brokerage,
            T::Other => Self::Other,
        }
    }
}

impl From<HouseholdAccountTypeEnum> for db::HouseholdAccountType {
    fn from(t: HouseholdAccountTypeEnum) -> Self {
        use HouseholdAccountTypeEnum as T;
        match t {
            T::Transaction => Self::Transaction,
            T::Savings => Self::Savings,
            T::Offset => Self::Offset,
            T::CreditCard => Self::CreditCard,
            T::Mortgage => Self::Mortgage,
            T::Loan => Self::Loan,
            T::Brokerage => Self::Brokerage,
            T::Other => Self::Other,
        }
    }
}

/// `createHouseholdAccount`/`updateHouseholdAccount`'s argument (update is
/// a full replace — every field is written, a blank or `null` optional one
/// is removed).
///
/// - `institution`: a lowercase slug (`nab`, `chase`) — what an import's
///   parser is chosen by.
/// - `currency`: ISO code; `null`/blank means `AUD`.
/// - `accountNumber`: spaces and `-` are stripped; unique in the household.
/// - `cardEndings`: the last four digits of each card that draws on the
///   account (`5037`; `•••• 5037` is accepted) — what a receipt prints.
///   Replaces the whole list; no other account may list the same one.
/// - `holderPersonIds`: people of this household (two for a joint account).
/// - `offsetsAccountId`: the mortgage/loan this deposit account offsets.
/// - `openedOn`/`closedOn`: `YYYY-MM-DD`; a `closedOn` marks it closed or
///   no longer used.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdAccountInput {
    pub name: String,
    pub institution: String,
    pub account_type: HouseholdAccountTypeEnum,
    pub currency: Option<String>,
    pub account_number: Option<String>,
    #[graphql(default)]
    pub card_endings: Vec<String>,
    #[graphql(default)]
    pub holder_person_ids: Vec<ID>,
    pub offsets_account_id: Option<ID>,
    pub opened_on: Option<String>,
    pub closed_on: Option<String>,
    pub notes: Option<String>,
}

impl From<HouseholdAccountInput> for accounts::AccountInput {
    fn from(a: HouseholdAccountInput) -> Self {
        Self {
            name: a.name,
            institution: a.institution,
            account_type: a.account_type.into(),
            currency: a.currency,
            account_number: a.account_number,
            card_endings: a.card_endings,
            holder_person_ids: a.holder_person_ids.into_iter().map(|i| i.0).collect(),
            offsets_account_id: a.offsets_account_id.map(|i| i.0),
            opened_on: a.opened_on,
            closed_on: a.closed_on,
            notes: a.notes,
        }
    }
}

/// A `household_account` row. See `db::HouseholdAccount`.
pub struct HouseholdAccount<A> {
    _marker: PhantomData<A>,
    rec: db::HouseholdAccount,
}

impl<A> HouseholdAccount<A> {
    pub fn new(rec: db::HouseholdAccount) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> HouseholdAccount<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.fields.name
    }
    /// Lowercase slug (`nab`, `chase`).
    async fn institution(&self) -> &str {
        &self.rec.fields.institution
    }
    async fn account_type(&self) -> HouseholdAccountTypeEnum {
        self.rec.fields.account_type.into()
    }
    /// ISO code; every amount on the account is in it.
    async fn currency(&self) -> &str {
        &self.rec.fields.currency
    }
    /// Letters and digits only.
    async fn account_number(&self) -> Option<&str> {
        self.rec.fields.account_number.as_deref()
    }
    /// The last four digits of each card that draws on it, sorted; empty
    /// when none are recorded.
    async fn card_endings(&self) -> &[String] {
        &self.rec.fields.card_endings
    }
    /// Who holds it — two people for a joint account.
    async fn holders(&self, ctx: &Context<'_>) -> Result<Vec<HouseholdPerson<A>>> {
        if self.rec.fields.holder_person_ids.is_empty() {
            return Ok(Vec::new());
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_household_people(&self.rec.fields.holder_person_ids)
            .await?
            .into_iter()
            .flatten()
            .map(HouseholdPerson::new)
            .collect())
    }
    /// The mortgage/loan this account offsets, if any.
    async fn offsets_account(&self, ctx: &Context<'_>) -> Result<Option<HouseholdAccount<A>>> {
        let Some(id) = &self.rec.fields.offsets_account_id else {
            return Ok(None);
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_household_accounts(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .map(HouseholdAccount::new))
    }
    /// `YYYY-MM-DD`.
    async fn opened_on(&self) -> Option<&str> {
        self.rec.fields.opened_on.as_deref()
    }
    /// `YYYY-MM-DD`; set means closed or no longer used.
    async fn closed_on(&self) -> Option<&str> {
        self.rec.fields.closed_on.as_deref()
    }
    async fn notes(&self) -> Option<&str> {
        self.rec.fields.notes.as_deref()
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

pub(super) struct HouseholdAccountsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdAccountsQuery<A> {
    /// The accounts of a household instance: open ones by name, then (with
    /// `includeClosed`) closed ones. With `cardEnding` (the last four
    /// digits a receipt prints), only the account that lists it — closed
    /// ones included only with `includeClosed`. Member; refuses another
    /// kind of instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_accounts(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_closed: bool,
        card_ending: Option<String>,
    ) -> Result<Vec<HouseholdAccount<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(accounts::list(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            include_closed,
            card_ending.as_deref(),
        )
        .await?
        .into_iter()
        .map(HouseholdAccount::new)
        .collect())
    }

    /// One household account by id — `null` when missing or in an instance
    /// the caller isn't a member of, alike.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_account(
        &self,
        ctx: &Context<'_>,
        id: ID,
    ) -> Result<Option<HouseholdAccount<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(accounts::get(&**app, actor(ctx), id.as_str())
            .await?
            .map(HouseholdAccount::new))
    }
}

pub(super) struct HouseholdAccountsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdAccountsMutation<A>
{
    /// Add an account to a household instance. Member; refuses another kind
    /// of instance. See `HouseholdAccountInput`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_household_account(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: HouseholdAccountInput,
    ) -> Result<HouseholdAccount<A>> {
        Ok(HouseholdAccount::new(
            accounts::create(
                &*self.app,
                actor(ctx).writer()?,
                instance_id.as_str(),
                &input.into(),
            )
            .await?,
        ))
    }

    /// Full-replace a household account. There is no delete; set
    /// `closedOn` instead. `NOT_FOUND` for missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn update_household_account(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: HouseholdAccountInput,
    ) -> Result<HouseholdAccount<A>> {
        Ok(HouseholdAccount::new(
            accounts::update(&*self.app, actor(ctx).writer()?, id.as_str(), &input.into()).await?,
        ))
    }
}
