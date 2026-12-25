//! The one-offs a household's transactions can belong to: a trip, a build.
//! They are a list on the instance row, each write conditioned on the list it
//! was read with.

use anyhow::{Result, anyhow};

use super::household_instance;
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::household::event;

/// Add an event. Names are unique in a household, ignoring case. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    name: &str,
    description: Option<&str>,
) -> Result<db::HouseholdEvent> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    event::check_room(&instance.household_events).map_err(|e| anyhow!(e))?;
    let name =
        event::validate_name(name, None, &instance.household_events).map_err(|e| anyhow!(e))?;
    let description = event::validate_description(description).map_err(|e| anyhow!(e))?;
    let now = crate::clock::now_sec();
    let created = db::HouseholdEvent {
        id: crate::dynamodb::new_id(),
        name,
        description,
        archived: false,
        created_at: now,
        updated_at: now,
    };
    let mut events = instance.household_events.clone();
    events.push(created.clone());
    save_events(app, &instance, &events).await?;
    Ok(created)
}

/// Change an event: only what is given changes — the name, the description (a
/// blank one removes it) and `archived`. Transactions carry the event's id, so
/// a rename shows on all of them. `NOT_FOUND` for an id the household doesn't
/// have.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    id: &str,
    name: Option<&str>,
    description: Option<&str>,
    archived: Option<bool>,
) -> Result<db::HouseholdEvent> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let new_name = name
        .map(|n| event::validate_name(n, Some(id), &instance.household_events))
        .transpose()
        .map_err(|e| anyhow!(e))?;
    let mut events = instance.household_events.clone();
    let event = events
        .iter_mut()
        .find(|e| e.id == id)
        .ok_or_else(|| ApiError::not_found("HouseholdEvent", id))?;
    let new_name = new_name.unwrap_or_else(|| event.name.clone());
    let description = match description {
        Some(d) => event::validate_description(Some(d)).map_err(|e| anyhow!(e))?,
        None => event.description.clone(),
    };
    let archived = archived.unwrap_or(event.archived);
    if event.name == new_name && event.description == description && event.archived == archived {
        return Ok(event.clone());
    }
    event.name = new_name;
    event.description = description;
    event.archived = archived;
    event.updated_at = crate::clock::now_sec();
    let updated = event.clone();
    save_events(app, &instance, &events).await?;
    Ok(updated)
}

/// A household's events, by name. Archived ones only on request.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    include_archived: bool,
) -> Result<Vec<db::HouseholdEvent>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let mut events: Vec<db::HouseholdEvent> = instance
        .household_events
        .into_iter()
        .filter(|e| include_archived || !e.archived)
        .collect();
    events.sort_by_key(|e| e.name.to_lowercase());
    Ok(events)
}

/// Write `events` over the list `instance` was read with — `CONFLICT` if it
/// changed in between.
async fn save_events(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    events: &[db::HouseholdEvent],
) -> Result<()> {
    if !app
        .db()
        .set_household_events(&instance.id, &instance.household_events, events)
        .await?
    {
        return Err(ApiError::conflict(
            "The household's events changed while you were editing them — try again",
        )
        .into());
    }
    Ok(())
}
