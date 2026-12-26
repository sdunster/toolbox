//! Projects: the jobs items and invoices are grouped under.

use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::finance::service::clients;
use crate::finance::service::projects::{self, ProjectInput};
use crate::mcp::args::{Patch, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::linked::{BrandRef, brand_ref, instance_of, required};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_projects",
            "List projects",
            "List the projects (jobs, each billed to one client) in a FINANCE \
             instance you are a member of, sorted by name. Archived projects are hidden \
             unless `includeArchived` is true. Get `instanceId` from `whoami` (only \
             instances of kind FINANCE apply). Finance tools send no email.",
            list_projects,
        )
        .returns(|| {
            wrap(
                "projects",
                json!({ "type": "array", "items": project_schema() }),
            )
        }),
        Tool::write(
            "create_project",
            "Create project",
            "Create a project in a FINANCE instance: a job billable items and \
             invoices are grouped under, billed to one client (`clientId`, from list_clients \
             — create the client first if it's new). `name` and `clientId` are required.",
            create_project,
        )
        .returns(|| wrap("project", project_schema())),
        Tool::write(
            "update_project",
            "Update project",
            "Change a project. Only the fields you pass change; the rest keep \
             their current value. Set `archived` to true to retire a project (an archived \
             project takes no new billable items), false to restore it. Already-finalized \
             invoices are unaffected: they were frozen when finalized.",
            update_project,
        )
        .returns(|| wrap("project", project_schema()))
        .idempotent(true),
    ]
}

tool_args! {
    struct ListProjects {
        instance_id: String,
        include_archived: bool,
    }

    struct CreateProject, missing: ["instanceId/name/clientId"] {
        instance_id: String,
        client_id: String,
        name: String,
        reference: Option<String> = "e.g. a site address; prints on its invoices unless an invoice sets its own.",
        default_unit_price_cents: Option<i64> = "GST-exclusive rate new items get when they name no price.",
        brand_id: Option<String> = "The brand its invoices go out under (from list_brands); omit for the default brand.",
    }

    struct UpdateProject {
        id: String,
        client_id: Option<String> = "Move it to another client; changes its drafts, never a finalized invoice.",
        name: Option<String>,
        reference: Patch<String> = "Empty string clears it.",
        default_unit_price_cents: Patch<i64> = "null clears it.",
        brand_id: Option<String> = "Move it to this brand (from list_brands; \"default\" for the default brand). Changes its drafts, never a finalized invoice.",
        archived: Option<bool>,
    }
}

async fn list_projects(app: &impl ToolApp, who: Actor<'_>, args: ListProjects) -> Result<Value> {
    let rows = projects::list(app, who, &args.instance_id, args.include_archived).await?;
    Ok(json!({ "projects": views(app, who, &rows).await? }))
}

async fn create_project(app: &impl ToolApp, who: Writer<'_>, args: CreateProject) -> Result<Value> {
    let input = ProjectInput {
        client_id: args.client_id,
        brand_id: args.brand_id,
        name: args.name,
        reference: args.reference,
        default_unit_price_cents: args.default_unit_price_cents,
    };
    let project = projects::create(app, who, &args.instance_id, input).await?;
    one(app, *who, project).await
}

/// `projects::update` replaces the whole project, so what isn't given is
/// taken from the current one.
async fn update_project(app: &impl ToolApp, who: Writer<'_>, args: UpdateProject) -> Result<Value> {
    let Some(current) = projects::get(app, *who, &args.id).await? else {
        bail!("Project not found (or you are not a member of its instance)");
    };
    let input = ProjectInput {
        client_id: args.client_id.unwrap_or(current.client_id),
        brand_id: args.brand_id.or(current.brand_id),
        name: args.name.unwrap_or(current.name),
        reference: args.reference.over(current.reference),
        default_unit_price_cents: args
            .default_unit_price_cents
            .over(current.default_unit_price_cents),
    };
    let archived = args.archived.unwrap_or(current.archived);
    let project = projects::update(app, who, &args.id, input, archived).await?;
    one(app, *who, project).await
}

async fn one(app: &impl ToolApp, who: Actor<'_>, project: db::Project) -> Result<Value> {
    let rows = [project];
    let project = views(app, who, &rows).await?.pop();
    Ok(json!({ "project": project }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectView<'a> {
    id: &'a str,
    name: &'a str,
    client: ProjectClient,
    reference: Option<&'a str>,
    default_unit_price_cents: Option<i64>,
    archived: bool,
    created_at: u64,
    updated_at: u64,
    brand: BrandRef,
}

#[derive(Serialize)]
struct ProjectClient {
    id: String,
    name: String,
    email: Option<String>,
}

async fn views<'a>(
    app: &impl ToolApp,
    who: Actor<'_>,
    rows: &'a [db::Project],
) -> Result<Vec<ProjectView<'a>>> {
    let Some(first) = rows.first() else {
        return Ok(vec![]);
    };
    let client_ids = rows.iter().map(|p| p.client_id.as_str()).collect();
    let instance = instance_of(app, who, &first.instance_id).await?;
    let clients = clients::by_ids(app, who, client_ids).await?;
    rows.iter()
        .map(|p| {
            let client = required(&clients, "Client", &p.client_id)?;
            Ok(ProjectView {
                id: &p.id,
                name: &p.name,
                client: ProjectClient {
                    id: client.id.clone(),
                    name: client.fields.name.clone(),
                    email: client.fields.email.clone(),
                },
                reference: p.reference.as_deref(),
                default_unit_price_cents: p.default_unit_price_cents,
                archived: p.archived,
                created_at: p.created_at,
                updated_at: p.updated_at,
                brand: brand_ref(&instance, p.brand_id.as_deref()),
            })
        })
        .collect()
}

fn project_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "client": { "type": "object", "description": "The client its invoices bill (id, name, email)." },
            "reference": { "type": ["string", "null"], "description": "Printed on its invoices, unless an invoice sets its own." },
            "defaultUnitPriceCents": { "type": ["integer", "null"], "description": "GST-exclusive rate a new item gets when it names no price." },
            "archived": { "type": "boolean" },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "updatedAt": { "type": "integer", "description": "Unix seconds." },
            "brand": { "type": "object", "description": "The brand its invoices go out under." },
        },
    })
}
