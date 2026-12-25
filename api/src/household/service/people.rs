//! The people of a household: who holds its accounts, and who spending is for.

use anyhow::{Result, anyhow};

use super::{household_instance, one};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::household;

/// A person as a caller gives them.
#[derive(Clone, Debug)]
pub struct PersonInput {
    pub name: String,
    pub kind: db::HouseholdPersonKind,
}

/// Add a person to a household. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: &PersonInput,
) -> Result<db::HouseholdPerson> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let fields =
        household::validate_person_fields(&input.name, input.kind).map_err(|e| anyhow!(e))?;
    Ok(app
        .db()
        .create_household_person(&instance.id, &fields)
        .await?)
}

/// Full-replace a person, including `archived`. There is no delete.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: &PersonInput,
    archived: bool,
) -> Result<db::HouseholdPerson> {
    let current = get(app, *who, id)
        .await?
        .ok_or_else(|| ApiError::not_found("HouseholdPerson", id))?;
    let fields =
        household::validate_person_fields(&input.name, input.kind).map_err(|e| anyhow!(e))?;
    app.db()
        .update_household_person(&current.id, &fields, archived)
        .await?;
    Ok(db::HouseholdPerson {
        fields,
        archived,
        updated_at: crate::clock::now_sec(),
        ..current
    })
}

/// A household's people, by name. Archived ones only on request.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    include_archived: bool,
) -> Result<Vec<db::HouseholdPerson>> {
    who.require_member(instance_id)?;
    household_instance(app, instance_id).await?;
    let mut people = app
        .db()
        .list_household_people_by_instance(instance_id)
        .await?;
    if !include_archived {
        people.retain(|p| !p.archived);
    }
    people.sort_by_key(|p| p.fields.name.to_lowercase());
    Ok(people)
}

/// One person by id: `None` for one that's missing and one in an instance the
/// caller isn't a member of, alike.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::HouseholdPerson>> {
    let user = who.require_user()?;
    Ok(one(app.db().get_household_people(&[id]).await?).filter(|p| user.is_member(&p.instance_id)))
}
