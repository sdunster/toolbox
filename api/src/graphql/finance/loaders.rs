//! DataLoader keys of a finance instance — see `graphql::dataloader`.

use std::collections::HashMap;
use std::iter::zip;
use std::sync::Arc;

use anyhow::anyhow;
use async_graphql::ID;
use async_graphql::dataloader::Loader;

use crate::app::{App, HasDb};
use crate::db;
use crate::db::prelude::*;
use crate::graphql::dataloader::DatabaseLoader;

/// `BillableItem.project` — a page of items resolves its project per node.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectId(pub ID);

/// `Project.client` — a project list resolves its client per row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClientId(pub ID);

/// `BillableItem.status`/`BillableItem.invoice` — telling `DRAFT` from
/// `INVOICED` (and resolving `invoice` itself) needs the invoice's current
/// `status`, batched the same way.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InvoiceId(pub ID);

/// `Expense.rebilledItem` — an expense list resolves it per row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BillableItemId(pub ID);

/// Every project of the instance with this id. `Client.projects` picks its
/// own out of them, so a client list reads the instance's projects once.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InstanceProjectsKey(pub ID);

impl<A: App + HasDb + Send + Sync + 'static> Loader<ProjectId> for DatabaseLoader<A> {
    type Value = db::Project;
    type Error = Arc<anyhow::Error>;

    async fn load(
        &self,
        keys: &[ProjectId],
    ) -> std::result::Result<HashMap<ProjectId, db::Project>, Arc<anyhow::Error>> {
        let str_keys = keys.iter().map(|k| k.0.as_str()).collect::<Vec<&str>>();
        let recs = self
            .app
            .db()
            .get_projects(&str_keys)
            .await
            .map_err(|e| Arc::new(anyhow!("DB error: {:?}", e)))?;
        let map = zip(keys.iter().cloned(), recs)
            .filter_map(|(key, rec)| rec.map(|r| (key, r)))
            .collect();
        Ok(map)
    }
}

impl<A: App + HasDb + Send + Sync + 'static> Loader<ClientId> for DatabaseLoader<A> {
    type Value = db::Client;
    type Error = Arc<anyhow::Error>;

    async fn load(
        &self,
        keys: &[ClientId],
    ) -> std::result::Result<HashMap<ClientId, db::Client>, Arc<anyhow::Error>> {
        let str_keys = keys.iter().map(|k| k.0.as_str()).collect::<Vec<&str>>();
        let recs = self
            .app
            .db()
            .get_clients(&str_keys)
            .await
            .map_err(|e| Arc::new(anyhow!("DB error: {:?}", e)))?;
        let map = zip(keys.iter().cloned(), recs)
            .filter_map(|(key, rec)| rec.map(|r| (key, r)))
            .collect();
        Ok(map)
    }
}

impl<A: App + HasDb + Send + Sync + 'static> Loader<InvoiceId> for DatabaseLoader<A> {
    type Value = db::Invoice;
    type Error = Arc<anyhow::Error>;

    async fn load(
        &self,
        keys: &[InvoiceId],
    ) -> std::result::Result<HashMap<InvoiceId, db::Invoice>, Arc<anyhow::Error>> {
        let str_keys = keys.iter().map(|k| k.0.as_str()).collect::<Vec<&str>>();
        let recs = self
            .app
            .db()
            .get_invoices(&str_keys)
            .await
            .map_err(|e| Arc::new(anyhow!("DB error: {:?}", e)))?;
        let map = zip(keys.iter().cloned(), recs)
            .filter_map(|(key, rec)| rec.map(|r| (key, r)))
            .collect();
        Ok(map)
    }
}

impl<A: App + HasDb + Send + Sync + 'static> Loader<BillableItemId> for DatabaseLoader<A> {
    type Value = db::BillableItem;
    type Error = Arc<anyhow::Error>;

    async fn load(
        &self,
        keys: &[BillableItemId],
    ) -> std::result::Result<HashMap<BillableItemId, db::BillableItem>, Arc<anyhow::Error>> {
        let str_keys = keys.iter().map(|k| k.0.as_str()).collect::<Vec<&str>>();
        let recs = self
            .app
            .db()
            .get_billable_items(&str_keys)
            .await
            .map_err(|e| Arc::new(anyhow!("DB error: {:?}", e)))?;
        let map = zip(keys.iter().cloned(), recs)
            .filter_map(|(key, rec)| rec.map(|r| (key, r)))
            .collect();
        Ok(map)
    }
}

impl<A: App + HasDb + Send + Sync + 'static> Loader<InstanceProjectsKey> for DatabaseLoader<A> {
    type Value = Arc<Vec<db::Project>>;
    type Error = Arc<anyhow::Error>;

    async fn load(
        &self,
        keys: &[InstanceProjectsKey],
    ) -> std::result::Result<HashMap<InstanceProjectsKey, Self::Value>, Arc<anyhow::Error>> {
        let mut map = HashMap::new();
        for key in keys {
            let projects = self
                .app
                .db()
                .list_projects_by_instance(key.0.as_str())
                .await
                .map_err(|e| Arc::new(anyhow!("DB error: {:?}", e)))?;
            map.insert(key.clone(), Arc::new(projects));
        }
        Ok(map)
    }
}
