//! Who a household's transactions were with.

use anyhow::{Result, anyhow};

use super::{household_instance, one};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::household;

/// Add a merchant. Names are unique in a household, ignoring case. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    name: &str,
) -> Result<db::HouseholdMerchant> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let existing = app
        .db()
        .list_household_merchants_by_instance(&instance.id)
        .await?;
    let name = household::validate_merchant_name(name, None, &existing).map_err(|e| anyhow!(e))?;
    Ok(app
        .db()
        .create_household_merchant(&instance.id, &name)
        .await?)
}

/// Rename a merchant. There is no delete.
pub async fn rename(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    name: &str,
) -> Result<db::HouseholdMerchant> {
    let user = who.require_user()?;
    let current = one(app.db().get_household_merchants(&[id]).await?);
    let current = user.member_record("HouseholdMerchant", id, current, |m| &m.instance_id)?;
    household_instance(app, &current.instance_id).await?;
    let existing = app
        .db()
        .list_household_merchants_by_instance(&current.instance_id)
        .await?;
    let name = household::validate_merchant_name(name, Some(&current.id), &existing)
        .map_err(|e| anyhow!(e))?;
    app.db()
        .update_household_merchant(&current.id, &name)
        .await?;
    Ok(db::HouseholdMerchant {
        name,
        updated_at: crate::clock::now_sec(),
        ..current
    })
}

/// A household's merchants, by name.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<db::HouseholdMerchant>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let mut merchants = app
        .db()
        .list_household_merchants_by_instance(&instance.id)
        .await?;
    merchants.sort_by_key(|m| m.name.to_lowercase());
    Ok(merchants)
}
