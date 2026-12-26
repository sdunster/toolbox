//! The operations of a household instance: who may do what, and what it does.
//!
//! One module per topic, each a set of free functions taking the app, the
//! caller and plain inputs, and returning `db` rows. GraphQL and the MCP tools
//! each convert their own types at the edge; nothing here knows about either (`crate::layering` checks). The rules themselves (what a
//! proposal may overwrite, what counts as spending…) are the pure functions of
//! [`crate::household`]'s other modules; these load the rows, call them and
//! write the result.
//!
//! **Every operation authorises its caller itself** and never assumes that an
//! interface already did. One that changes something takes a
//! [`Writer`](crate::access::Writer), one that only reads an
//! [`Actor`](crate::access::Actor).
//!
//! **Any member may do anything here, on every account**, except load exchange
//! rates ([`fx::import`]), which takes an owner. A superuser without a
//! membership gets nothing. An operation given only a record's id answers
//! `NOT_FOUND` (or `None`) alike for one that's missing and one in an instance
//! the caller isn't in.
//!
//! **An instance of another kind** is refused with a plain validation error
//! ([`household_instance`]): the caller is a real member of it.
//!
//! - [`people`], [`accounts`], [`merchants`], [`events`]: what a transaction
//!   can refer to.
//! - [`imports`]: bank exports, the conflicts they raise, what they cover, and
//!   what to export next. [`balances`]: balances read off a statement.
//! - [`transactions`]: listing, filtering and searching them.
//! - [`enrichment`]: what a transaction means, proposed or confirmed.
//!   [`review`]: what still waits for a person. [`rules`]: values set by code.
//! - [`links`]: transfers, refunds, splits, finance records and exact AUD
//!   amounts.
//! - [`receipts`]: the evidence for a transaction, and splitting one by the
//!   lines on it. [`provisional`]: purchases entered before the bank's export
//!   has them.
//! - [`spending`]: the summary and the lines behind it. [`fx`]: exchange rates.
//! - [`portfolio`]: shares and funds, and what they gained.

pub mod accounts;
pub mod balances;
pub mod enrichment;
pub mod events;
pub mod fx;
pub mod imports;
pub mod links;
pub mod merchants;
pub mod people;
pub mod portfolio;
pub mod provisional;
pub mod receipts;
pub mod review;
pub mod rules;
pub mod spending;
pub mod transactions;

use std::collections::HashMap;

use anyhow::{Result, anyhow};

use crate::app::HasDb;
use crate::db;
use crate::db::HasID;
use crate::db::prelude::*;
use crate::error::ApiError;

/// The row a store's `get_*(&[id])` found for a single id.
fn one<T>(rows: Vec<Option<T>>) -> Option<T> {
    rows.into_iter().next().flatten()
}

/// The rows a store's `get_*(ids)` found, by id.
fn by_id<T: HasID>(rows: Vec<Option<T>>) -> HashMap<String, T> {
    let rows = rows.into_iter().flatten();
    rows.map(|row| (row.id().to_string(), row)).collect()
}

/// Fetch a household instance: `NOT_FOUND` when it's missing or deleted, a
/// plain validation error for another kind. Says nothing about the caller:
/// check them first.
async fn household_instance(app: &(impl HasDb + Sync), instance_id: &str) -> Result<db::Instance> {
    let instance = one(app.db().get_instances(&[instance_id]).await?)
        .filter(|i| !i.deleted)
        .ok_or_else(|| ApiError::not_found("Instance", instance_id))?;
    db::require_instance_kind(&instance, db::InstanceKind::Household).map_err(|e| anyhow!(e))?;
    Ok(instance)
}

/// An account of `instance_id`, refused (`NOT_FOUND`) if it's another's.
async fn instance_account(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    account_id: &str,
) -> Result<db::HouseholdAccount> {
    one(app.db().get_household_accounts(&[account_id]).await?)
        .filter(|a| a.instance_id == instance_id)
        .ok_or_else(|| ApiError::not_found("HouseholdAccount", account_id).into())
}

/// A transaction of `instance`, `NOT_FOUND` when it's missing or another
/// instance's. It may be a superseded one: check that where it matters.
async fn instance_txn(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    id: &str,
) -> Result<db::HouseholdTxn> {
    one(app.db().get_household_txns(&[id]).await?)
        .filter(|t| t.instance_id == instance.id)
        .ok_or_else(|| ApiError::not_found("HouseholdTransaction", id).into())
}

/// A confidence, 0 to 100.
fn checked_confidence(confidence: i32) -> Result<u8> {
    if !(0..=100).contains(&confidence) {
        return Err(anyhow!("confidence must be 0 to 100"));
    }
    Ok(confidence as u8)
}
