//! The operations of a finance instance: who may do what, and what it does.
//!
//! One module per topic, each a set of free functions taking the app, the
//! caller and plain inputs, and returning `db` rows. Whatever interface called
//! them (GraphQL today) converts its own types at the edge; nothing here
//! knows about it (`crate::layering` checks).
//!
//! **Every operation authorises its caller itself**, before reading anything
//! it would otherwise reveal. It never assumes that an interface already did.
//! One that changes something takes a [`Writer`](crate::access::Writer), one
//! that only reads an [`Actor`]. The exceptions are the PDF downloads in
//! [`documents`], which take an [`Actor`] because all they write is a cached
//! rendering.
//!
//! The few functions that take a row instead of a caller
//! ([`invoices::snapshot`], [`credit_notes::snapshot`]) only derive something
//! from a row the caller was already allowed to read.
//!
//! - [`invoices`]: drafts, their lines, finalizing, reading.
//! - [`payments`]: what has been paid against an invoice.
//! - [`credit_notes`]: issuing and reading credit notes.
//! - [`documents`]: the PDFs of both, downloaded or emailed.
//! - [`items`]: what a valid billable item is.
//! - [`projects`]: looking a project up on a caller's behalf.

pub mod credit_notes;
pub mod documents;
pub mod invoices;
pub mod items;
pub mod payments;
pub mod projects;

use anyhow::{Result, anyhow};

#[cfg(doc)]
use crate::access::Actor;
use crate::access::User;
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;

/// Length cap for a short text field (name, ABN, phone, email, reference).
pub const MAX_FIELD_LEN: usize = 200;
/// Length cap for a long, multi-line text field (address, payment details).
pub const MAX_LONG_FIELD_LEN: usize = 2000;

/// The row a store's `get_*(&[id])` found for a single id.
fn one<T>(rows: Vec<Option<T>>) -> Option<T> {
    rows.into_iter().next().flatten()
}

/// Trim an optional text field; a blank result is `None` (the caller
/// `REMOVE`s the attribute), matching the omit-optional-attributes house
/// rule. `field_name` names the argument in the error message; `max_len` is
/// [`MAX_FIELD_LEN`] or [`MAX_LONG_FIELD_LEN`] depending on the field.
pub fn normalize_field(
    raw: Option<&str>,
    field_name: &str,
    max_len: usize,
) -> Result<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_len {
        return Err(anyhow!(
            "{field_name} cannot be longer than {max_len} characters"
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Fetch an instance, `NOT_FOUND` when it's missing.
async fn require_instance(app: &(impl HasDb + Sync), instance_id: &str) -> Result<db::Instance> {
    Ok(one(app.db().get_instances(&[instance_id]).await?)
        .ok_or_else(|| ApiError::not_found("Instance", instance_id))?)
}

/// Fetch `instance_id` and require it to be a finance instance —
/// `NOT_FOUND` when missing, a plain validation error for another kind (the
/// caller is a real member of a real instance, just the wrong kind). Says
/// nothing about the caller: check them first.
pub async fn require_finance_instance(
    app: &(impl HasDb + Sync),
    instance_id: &str,
) -> Result<db::Instance> {
    let instance = require_instance(app, instance_id).await?;
    db::require_instance_kind(&instance, db::InstanceKind::Finance).map_err(|e| anyhow!(e))?;
    Ok(instance)
}

/// Validate an optional brand filter against `instance`.
pub fn brand_filter<'a>(
    instance: &db::Instance,
    brand_id: Option<&'a str>,
) -> Result<Option<db::BrandFilter<'a>>> {
    brand_id
        .map(|id| finance::brand::validate_filter(instance, id))
        .transpose()
        .map_err(|e| anyhow!(e))
}

/// An explicit document number ([`invoices::finalize`]/[`credit_notes::issue`]):
/// `None` when omitted, else at least 1 and only from an owner of the
/// instance — choosing a number is for importing existing documents.
fn explicit_number(
    user: User<'_>,
    instance_id: &str,
    number: Option<i32>,
    what: &str,
) -> Result<Option<u32>> {
    let Some(n) = number else {
        return Ok(None);
    };
    if !user.is_owner(instance_id) {
        return Err(ApiError::forbidden(format!(
            "Only an owner of this instance can choose {what} number"
        ))
        .into());
    }
    if n < 1 {
        return Err(anyhow!("number must be at least 1"));
    }
    Ok(Some(u32::try_from(n).unwrap_or(0)))
}

/// The `CONFLICT` every versioned write on an invoice fails with when the
/// invoice isn't as it was read.
fn invoice_changed() -> ApiError {
    ApiError::conflict("Invoice changed concurrently — reload and try again")
}

/// Default/max page size for the invoice and credit-note lists.
const DEFAULT_PAGE_SIZE: usize = 25;
const MAX_PAGE_SIZE: usize = 100;

/// Split a `{list_key}:{id}` cursor (see `db::InvoiceCursor`). A `list_key`
/// never contains `:`, so the first `:` splits the two.
fn split_list_cursor(cursor: &str) -> Result<(String, String)> {
    let (list_key, id) = cursor
        .split_once(':')
        .ok_or_else(|| anyhow!("Invalid cursor"))?;
    if list_key.is_empty() || id.is_empty() {
        return Err(anyhow!("Invalid cursor"));
    }
    Ok((list_key.to_string(), id.to_string()))
}
