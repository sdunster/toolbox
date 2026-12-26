//! The records others point at — an item's project, a project's client, an
//! invoice's brand — read together for all the rows a tool returns, and shown
//! by name.

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::access::Actor;
use crate::db;
use crate::error::ApiError;
use crate::finance::service::{clients, projects, settings};
use crate::mcp::typed::ToolApp;

/// The brand something goes out under.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrandRef {
    brand_id: String,
    name: String,
}

pub fn brand_ref(instance: &db::Instance, brand_id: Option<&str>) -> BrandRef {
    let brand = settings::brand(instance, brand_id);
    BrandRef {
        brand_id: brand.id,
        name: brand.name,
    }
}

/// The instance the rows of a result are in (they are all in one).
pub async fn instance_of(
    app: &impl ToolApp,
    who: Actor<'_>,
    instance_id: &str,
) -> Result<db::Instance> {
    settings::get(app, who, instance_id)
        .await?
        .ok_or_else(|| anyhow!("Instance with ID {instance_id} missing"))
}

/// Some projects and the client of each.
#[derive(Default)]
pub struct Projects {
    projects: HashMap<String, db::Project>,
    clients: HashMap<String, db::Client>,
}

impl Projects {
    /// Those with these ids, and their clients.
    pub async fn with_clients(app: &impl ToolApp, who: Actor<'_>, ids: Vec<&str>) -> Result<Self> {
        let projects = projects::by_ids(app, who, ids).await?;
        let client_ids = projects.values().map(|p| p.client_id.as_str()).collect();
        let clients = clients::by_ids(app, who, client_ids).await?;
        Ok(Self { projects, clients })
    }

    pub fn project(&self, id: &str) -> Result<&db::Project> {
        required(&self.projects, "Project", id)
    }

    pub fn client_of(&self, project: &db::Project) -> Result<&db::Client> {
        required(&self.clients, "Client", &project.client_id)
    }
}

/// A row another one can't do without.
pub fn required<'a, T>(rows: &'a HashMap<String, T>, kind: &str, id: &str) -> Result<&'a T> {
    Ok(rows.get(id).ok_or_else(|| ApiError::not_found(kind, id))?)
}
