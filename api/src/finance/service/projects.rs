//! Projects: a job for one client, and what it has made.

use std::collections::HashMap;

use anyhow::{Result, anyhow};

use super::{
    MAX_FIELD_LEN, distinct, instance_gst_registered, normalize_field, one,
    require_finance_instance, require_name, visible,
};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::finance::report::ProjectFinancials;

/// A project as a caller gives it. A blank optional field is unset.
#[derive(Clone, Debug, Default)]
pub struct ProjectInput {
    pub client_id: String,
    /// The brand its invoices go out under; `None` or `"default"` for the
    /// default brand.
    pub brand_id: Option<String>,
    pub name: String,
    /// Printed on its invoices, unless an invoice sets its own.
    pub reference: Option<String>,
    /// GST-exclusive cents a new billable item gets when it names no price.
    pub default_unit_price_cents: Option<i64>,
}

/// Create a project in a finance instance. Any member.
pub async fn create(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: ProjectInput,
) -> Result<db::Project> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    require_project_client(app, &instance.id, &input.client_id, None).await?;
    let fields = validate_project_fields(&instance, None, &input)?;
    Ok(app.db().create_project(&instance.id, &fields).await?)
}

/// Full-replace a project, including `archived`. Moving it to another client
/// or brand changes its drafts, never a finalized invoice.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    id: &str,
    input: ProjectInput,
    archived: bool,
) -> Result<db::Project> {
    let project = require_project_member(app, *who, id).await?;
    let instance = one(app
        .db()
        .get_instances(&[project.instance_id.as_str()])
        .await?)
    .ok_or_else(|| ApiError::not_found("Project", id))?;
    require_project_client(
        app,
        &instance.id,
        &input.client_id,
        Some(&project.client_id),
    )
    .await?;
    let fields = validate_project_fields(&instance, project.brand_id.as_deref(), &input)?;
    app.db()
        .update_project(
            &project.id,
            db::ProjectUpdateShape::Fields {
                fields: &fields,
                archived,
            },
        )
        .await?;
    // A draft shows its project's brand; re-stamp the stored copy that
    // the invoice list's brand filter reads to match. Looked for even when the
    // brand didn't change: a call that failed before this left some behind, and
    // repeating it repairs them.
    let drafts = app
        .db()
        .list_invoices(
            db::InvoiceScope::Project(&project.id),
            db::InvoiceListFilter::Draft,
            None,
            db::ListInvoicesPage {
                after: None,
                limit: i32::MAX,
            },
        )
        .await?;
    for draft in drafts.iter().filter(|d| d.brand_id != fields.brand_id) {
        app.db()
            .set_draft_invoice_brand(&draft.id, fields.brand_id.as_deref())
            .await?;
    }
    Ok(db::Project {
        client_id: fields.client_id,
        name: fields.name,
        reference: fields.reference,
        default_unit_price_cents: fields.default_unit_price_cents,
        brand_id: fields.brand_id,
        archived,
        updated_at: crate::clock::now_sec(),
        ..project
    })
}

/// Several projects at once, by id, in one batch read: for showing the ones other
/// rows point at. One that is missing or in an instance the caller isn't a
/// member of is left out.
pub async fn by_ids(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    ids: Vec<&str>,
) -> Result<HashMap<String, db::Project>> {
    let user = who.require_user()?;
    let ids = distinct(ids);
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = app.db().get_projects(&ids).await?;
    Ok(visible(user, rows, |r| (&r.id, &r.instance_id)))
}

/// Every project of a finance instance, by name ignoring case.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    include_archived: bool,
) -> Result<Vec<db::Project>> {
    who.require_member(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let mut projects = app.db().list_projects_by_instance(&instance.id).await?;
    if !include_archived {
        projects.retain(|p| !p.archived);
    }
    projects.sort_by_key(|p| p.name.to_lowercase());
    Ok(projects)
}

/// One project by id: `None` for one that's missing, in an instance the
/// caller isn't a member of, or in an instance that isn't a finance one,
/// alike.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<Option<db::Project>> {
    let user = who.require_user()?;
    let Some(project) = one(app.db().get_projects(&[id]).await?) else {
        return Ok(None);
    };
    if !user.is_member(&project.instance_id) {
        return Ok(None);
    }
    let is_finance = one(app
        .db()
        .get_instances(&[project.instance_id.as_str()])
        .await?)
    .is_some_and(|i| i.kind == db::InstanceKind::Finance);
    Ok(is_finance.then_some(project))
}

/// A client's projects, archived ones included, by name ignoring case. For a
/// client the caller has already been allowed to read.
pub async fn of_client(app: &(impl HasDb + Sync), client: &db::Client) -> Result<Vec<db::Project>> {
    let mut projects: Vec<db::Project> = app
        .db()
        .list_projects_by_instance(&client.instance_id)
        .await?
        .into_iter()
        .filter(|p| p.client_id == client.id)
        .collect();
    projects.sort_by_key(|p| p.name.to_lowercase());
    Ok(projects)
}

/// What a project has invoiced, been paid, and cost, from every finalized
/// invoice, expense and unbilled item on it. For a project the caller has
/// already been allowed to read.
pub async fn financials(
    app: &(impl HasDb + Sync),
    project: &db::Project,
) -> Result<ProjectFinancials> {
    let invoices = app
        .db()
        .list_all_finalized_invoices(db::InvoiceScope::Project(&project.id))
        .await?;
    let expenses = app.db().list_all_expenses_by_project(&project.id).await?;
    let unbilled = app
        .db()
        .list_billable_items(
            db::BillableItemScope::Project(&project.id),
            db::BillableItemFilter::Unbilled,
            db::ListBillableItemsPage {
                after: None,
                limit: i32::MAX,
            },
        )
        .await?;
    let registered = instance_gst_registered(app, &project.instance_id).await?;
    Ok(finance::report::project_financials(
        &invoices, &expenses, &unbilled, registered,
    ))
}

/// The per-record authorization every operation on a project uses: fetch it
/// by id, then require the caller to be a member of *its* instance. A
/// project that doesn't exist, and one that exists but belongs to an
/// instance the caller isn't a member of, are reported identically —
/// `NOT_FOUND` — so this can't be used to probe another instance's projects.
/// Superusers get **no** access here — they don't pass a membership check
/// either, matching the existing superuser boundary (CLAUDE.md): a superuser
/// has no implicit access to any instance's projects/items/invoices.
pub async fn require_project_member(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    id: &str,
) -> Result<db::Project> {
    // Checked before the fetch, so a non-user caller learns nothing about
    // whether `id` exists.
    let user = who.require_user()?;
    let project = one(app.db().get_projects(&[id]).await?);
    Ok(user.member_record("Project", id, project, |r| &r.instance_id)?)
}

/// Refuse a project filter naming one that isn't `instance`'s: `NOT_FOUND`,
/// missing and another instance's alike.
pub(super) async fn check_project_filter(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    project_id: Option<&str>,
) -> Result<()> {
    if let Some(project_id) = project_id {
        one(app.db().get_projects(&[project_id]).await?)
            .filter(|p| p.instance_id == instance.id)
            .ok_or_else(|| ApiError::not_found("Project", project_id))?;
    }
    Ok(())
}

/// The client a project is being pointed at: one of the instance's
/// (`NOT_FOUND` otherwise, missing and not-yours alike), and not archived —
/// unless it's the client the project already has (`current`), so editing a
/// project of a since-archived client still works.
async fn require_project_client(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    client_id: &str,
    current: Option<&str>,
) -> Result<()> {
    let client = one(app.db().get_clients(&[client_id]).await?)
        .filter(|c| c.instance_id == instance_id)
        .ok_or_else(|| ApiError::not_found("Client", client_id))?;
    if client.archived && current != Some(client.id.as_str()) {
        return Err(anyhow!(
            "Client is archived — un-archive it to give it new projects"
        ));
    }
    Ok(())
}

/// Trim and validate every project field; blank optional strings become
/// `None` (absent / `REMOVE`d). The client is checked separately
/// ([`require_project_client`]), since that needs a read. `current_brand_id`
/// is the project's brand before an update, which stays choosable even once
/// archived.
fn validate_project_fields(
    instance: &db::Instance,
    current_brand_id: Option<&str>,
    input: &ProjectInput,
) -> Result<db::ProjectFields> {
    Ok(db::ProjectFields {
        client_id: input.client_id.clone(),
        name: require_name(&input.name)?,
        reference: normalize_field(input.reference.as_deref(), "reference", MAX_FIELD_LEN)?,
        default_unit_price_cents: input
            .default_unit_price_cents
            .map(finance::validate_unit_price_cents)
            .transpose()
            .map_err(|e| anyhow!(e))?,
        brand_id: finance::brand::validate_choice(
            instance,
            input.brand_id.as_deref(),
            current_brand_id,
        )
        .map_err(|e| anyhow!(e))?,
    })
}
