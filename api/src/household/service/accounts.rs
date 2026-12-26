//! A household's bank accounts.

use std::collections::BTreeSet;

use anyhow::{Result, anyhow};

use super::{by_id, household_instance, one};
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

/// An account with the records it names.
#[derive(Clone, Debug)]
pub struct LinkedAccount {
    pub account: db::HouseholdAccount,
    pub holders: Vec<db::HouseholdPerson>,
    /// The mortgage or loan it offsets.
    pub offsets: Option<db::HouseholdAccount>,
}

/// `accounts`, each with its holders and the account it offsets, read in one
/// batch of each. `NOT_FOUND` for an account in an instance the caller isn't
/// in.
pub async fn linked(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    accounts: Vec<db::HouseholdAccount>,
) -> Result<Vec<LinkedAccount>> {
    let user = who.require_user()?;
    for a in &accounts {
        user.member_record("HouseholdAccount", &a.id, Some(a), |a| &a.instance_id)?;
    }
    let holders = accounts.iter().flat_map(|a| &a.fields.holder_person_ids);
    let holders: Vec<_> = holders.collect::<BTreeSet<_>>().into_iter().collect();
    let offset = accounts.iter().flat_map(|a| &a.fields.offsets_account_id);
    let offset: Vec<_> = offset.collect::<BTreeSet<_>>().into_iter().collect();
    let people = by_id(app.db().get_household_people(&holders).await?);
    let loans = by_id(app.db().get_household_accounts(&offset).await?);
    let link = |account: db::HouseholdAccount| {
        let here = &account.instance_id;
        let ids = account.fields.holder_person_ids.iter();
        let holders = ids.filter_map(|id| people.get(id));
        let offsets = account.fields.offsets_account_id.as_ref();
        let offsets = offsets.and_then(|id| loans.get(id));
        LinkedAccount {
            holders: holders
                .filter(|p| p.instance_id == *here)
                .cloned()
                .collect(),
            offsets: offsets.filter(|a| a.instance_id == *here).cloned(),
            account,
        }
    };
    Ok(accounts.into_iter().map(link).collect())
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
