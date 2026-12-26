//! Clients: who gets billed.

use std::collections::HashMap;

use anyhow::{Result, anyhow};

use super::{
    MAX_FIELD_LEN, MAX_LONG_FIELD_LEN, distinct, normalize_field, one, require_finance_instance,
    require_name, visible,
};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::finance;

/// A client as a caller gives it. A blank optional field is unset.
#[derive(Clone, Debug, Default)]
pub struct ClientInput {
    pub name: String,
    pub abn: Option<String>,
    pub address: Option<String>,
    /// Where its documents are mailed by default.
    pub email: Option<String>,
    /// `0..=365`; `None` uses the instance's terms.
    pub payment_terms_days: Option<i32>,
}

/// Create a client in a finance instance. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: ClientInput,
) -> Result<db::Client> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let fields = validate_client_fields(&input)?;
    Ok(app.db().create_client(&instance.id, &fields).await?)
}

/// Full-replace a client, including `archived`. A change reaches its
/// projects' drafts; a finalized invoice froze its bill-to.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: ClientInput,
    archived: bool,
) -> Result<db::Client> {
    let client = require_client_member(app, *who, id).await?;
    let fields = validate_client_fields(&input)?;
    app.db()
        .update_client(&client.id, &fields, archived)
        .await?;
    Ok(db::Client {
        fields,
        archived,
        updated_at: crate::clock::now_sec(),
        ..client
    })
}

/// Several clients at once, by id, in one batch read: for showing the ones other
/// rows point at. One that is missing or in an instance the caller isn't a
/// member of is left out.
pub async fn by_ids(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    ids: Vec<&str>,
) -> Result<HashMap<String, db::Client>> {
    let user = who.require_user()?;
    let ids = distinct(ids);
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = app.db().get_clients(&ids).await?;
    Ok(visible(user, rows, |r| (&r.id, &r.instance_id)))
}

/// Every client of a finance instance, by name ignoring case.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    include_archived: bool,
) -> Result<Vec<db::Client>> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let mut clients = app.db().list_clients_by_instance(&instance.id).await?;
    if !include_archived {
        clients.retain(|c| !c.archived);
    }
    clients.sort_by_key(|c| c.fields.name.to_lowercase());
    Ok(clients)
}

/// One client by id: `None` for one that's missing and one in an instance
/// the caller isn't a member of, alike. Only a finance instance has clients,
/// so membership is the whole check.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::Client>> {
    let user = who.require_user()?;
    let client = one(app.db().get_clients(&[id]).await?);
    Ok(client.filter(|c| user.is_member(&c.instance_id)))
}

/// The per-record authorization check for a client, like
/// [`super::projects::require_project_member`]: `NOT_FOUND` for a missing
/// client and for one the caller isn't a member of, alike.
async fn require_client_member(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::Client> {
    let user = who.require_user()?;
    let client = one(app.db().get_clients(&[id]).await?);
    Ok(user.member_record("Client", id, client, |r| &r.instance_id)?)
}

/// Trim and validate every client field; blank optional strings become
/// `None` (absent / `REMOVE`d).
fn validate_client_fields(input: &ClientInput) -> Result<db::ClientFields> {
    let email = normalize_field(input.email.as_deref(), "email", MAX_FIELD_LEN)?
        .map(|e| db::normalize_user_email(&e).map_err(|e| anyhow!(e)))
        .transpose()?;
    Ok(db::ClientFields {
        name: require_name(&input.name)?,
        abn: normalize_field(input.abn.as_deref(), "abn", MAX_FIELD_LEN)?,
        address: normalize_field(input.address.as_deref(), "address", MAX_LONG_FIELD_LEN)?,
        email,
        payment_terms_days: input
            .payment_terms_days
            .map(finance::validate_payment_terms_days)
            .transpose()
            .map_err(|e| anyhow!(e))?,
    })
}
