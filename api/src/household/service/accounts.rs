//! A household's bank accounts.

use anyhow::{Result, anyhow};

use super::{household_instance, one};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::household;

/// An account as a caller gives it. A blank optional field is unset.
#[derive(Clone, Debug)]
pub struct AccountInput {
    pub name: String,
    /// A lowercase slug (`nab`), which an import picks its parser by.
    pub institution: String,
    pub account_type: db::HouseholdAccountType,
    /// `None` or blank means `AUD`.
    pub currency: Option<String>,
    /// Unique in the household.
    pub account_number: Option<String>,
    /// The last four digits of each card that draws on it, each listed by no
    /// other account.
    pub card_endings: Vec<String>,
    pub holder_person_ids: Vec<String>,
    /// The mortgage or loan this deposit account offsets.
    pub offsets_account_id: Option<String>,
    pub opened_on: Option<String>,
    pub closed_on: Option<String>,
    pub notes: Option<String>,
}

/// Add an account to a household. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: &AccountInput,
) -> Result<db::HouseholdAccount> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let fields = account_fields(app, &instance.id, None, input).await?;
    Ok(app
        .db()
        .create_household_account(&instance.id, &fields)
        .await?)
}

/// Full-replace an account. There is no delete: give it a `closed_on`.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: &AccountInput,
) -> Result<db::HouseholdAccount> {
    let current = get(app, *who, id)
        .await?
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", id))?;
    let fields = account_fields(app, &current.instance_id, Some(&current.id), input).await?;
    app.db()
        .update_household_account(&current.id, &fields)
        .await?;
    Ok(db::HouseholdAccount {
        fields,
        updated_at: crate::clock::now_sec(),
        ..current
    })
}

/// A household's accounts: open ones first, each group by name, closed ones
/// only on request. With `card_ending` (what a receipt prints), only the
/// account that lists it.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    include_closed: bool,
    card_ending: Option<&str>,
) -> Result<Vec<db::HouseholdAccount>> {
    who.require_member(instance_id)?;
    household_instance(app, instance_id).await?;
    let mut accounts = app
        .db()
        .list_household_accounts_by_instance(instance_id)
        .await?;
    if !include_closed {
        accounts.retain(|a| a.fields.closed_on.is_none());
    }
    if let Some(raw) = card_ending {
        let ending = household::normalize_card_ending(raw).map_err(|e| anyhow!(e))?;
        accounts.retain(|a| a.fields.card_endings.contains(&ending));
    }
    accounts.sort_by_key(|a| (a.fields.closed_on.is_some(), a.fields.name.to_lowercase()));
    Ok(accounts)
}

/// One account by id: `None` for one that's missing and one in an instance the
/// caller isn't a member of, alike.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::HouseholdAccount>> {
    let user = who.require_user()?;
    Ok(one(app.db().get_household_accounts(&[id]).await?)
        .filter(|a| user.is_member(&a.instance_id)))
}

/// Validate `input` against the instance's current accounts and people.
async fn account_fields(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    self_id: Option<&str>,
    input: &AccountInput,
) -> Result<db::HouseholdAccountFields> {
    let accounts = app
        .db()
        .list_household_accounts_by_instance(instance_id)
        .await?;
    let people = app
        .db()
        .list_household_people_by_instance(instance_id)
        .await?;
    household::validate_account_fields(
        &household::AccountInput {
            name: &input.name,
            institution: &input.institution,
            account_type: Some(input.account_type),
            currency: input.currency.as_deref(),
            account_number: input.account_number.as_deref(),
            card_endings: &input.card_endings,
            holder_person_ids: &input.holder_person_ids,
            offsets_account_id: input.offsets_account_id.as_deref(),
            opened_on: input.opened_on.as_deref(),
            closed_on: input.closed_on.as_deref(),
            notes: input.notes.as_deref(),
        },
        self_id,
        &accounts,
        &people,
    )
    .map_err(|e| anyhow!(e))
}
