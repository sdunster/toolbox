//! Clients: who gets billed. See `finance::service::clients`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, ID, InputObject, Object};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::finance::service::{clients, projects};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::{DatabaseLoader, InstanceId};

use super::loaders::InstanceProjectsKey;
use super::projects::Project;

/// `createClient`/`updateClient`'s argument (update is a full replace).
///
/// - `name`: required — the bill-to name every invoice prints.
/// - `email`: where `sendInvoice` mails by default.
/// - `paymentTermsDays`: `0..=365`, overriding the instance's terms for
///   this client's invoices; `null` uses the instance's.
#[derive(InputObject, Clone, Debug)]
pub struct ClientInput {
    pub name: String,
    pub abn: Option<String>,
    pub address: Option<String>,
    pub email: Option<String>,
    pub payment_terms_days: Option<i32>,
}

impl From<ClientInput> for clients::ClientInput {
    fn from(i: ClientInput) -> Self {
        Self {
            name: i.name,
            abn: i.abn,
            address: i.address,
            email: i.email,
            payment_terms_days: i.payment_terms_days,
        }
    }
}

/// A `client` row, exposed over GraphQL to its finance instance's members.
/// See `db::Client`.
#[derive(Debug, PartialEq)]
pub struct Client<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Client,
}

impl<A: App + HasDb + Send + Sync> Client<A> {
    pub fn new(rec: db::Client) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Client<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Client<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.fields.name
    }
    async fn abn(&self) -> Option<&str> {
        self.rec.fields.abn.as_deref()
    }
    async fn address(&self) -> Option<&str> {
        self.rec.fields.address.as_deref()
    }
    /// Where `sendInvoice` mails by default.
    async fn email(&self) -> Option<&str> {
        self.rec.fields.email.as_deref()
    }
    /// This client's own payment terms override; `null` means the
    /// instance's apply — see `effectivePaymentTermsDays`.
    async fn payment_terms_days(&self) -> Option<i32> {
        self.rec.fields.payment_terms_days.map(|d| d as i32)
    }
    /// The terms this client's invoices actually get: its own override,
    /// else the instance's.
    async fn effective_payment_terms_days(&self, ctx: &Context<'_>) -> Result<i32> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let instance = loader
            .load_one(InstanceId(ID(self.rec.instance_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load instance via DataLoader: {}", e))?
            .ok_or_else(|| anyhow!("Instance with ID {} missing", self.rec.instance_id))?;
        Ok(self.rec.payment_terms_days(&instance) as i32)
    }
    /// The client's projects, archived ones included, by name.
    async fn projects(&self, ctx: &Context<'_>) -> Result<Vec<Project<A>>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let all = loader
            .load_one(InstanceProjectsKey(ID(self.rec.instance_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load projects via DataLoader: {}", e))?
            .unwrap_or_default();
        let projects = projects::of_client(&self.rec, &all);
        Ok(projects.into_iter().map(Project::new).collect())
    }
    async fn archived(&self) -> bool {
        self.rec.archived
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

pub(super) struct ClientsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> ClientsQuery<A> {
    /// Every client of a finance instance, sorted by name
    /// case-insensitively. Unpaginated, like `projects`, with the same
    /// guard and kind check.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn clients(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_archived: bool,
    ) -> Result<Vec<Client<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows =
            clients::list(&**app, actor(ctx), instance_id.as_str(), include_archived).await?;
        Ok(rows.into_iter().map(Client::new).collect())
    }

    /// Fetch a single client by id — `null` for one that doesn't exist or
    /// that the caller can't see, exactly like `project`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn client(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Client<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let row = clients::get(&**app, actor(ctx), id.as_str()).await?;
        Ok(row.map(Client::new))
    }
}

pub(super) struct ClientsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> ClientsMutation<A> {
    /// Create a client in a finance instance. Member, like `createProject`;
    /// rejects a support instance. See `ClientInput`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_client(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: ClientInput,
    ) -> Result<Client<A>> {
        let row = clients::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Client::new(row))
    }

    /// Update a client — full replace, including `archived`. Id-only,
    /// authorised like `updateProject` (`NOT_FOUND` for missing or not
    /// yours). A change reaches its projects' drafts; a finalized invoice
    /// froze its bill-to.
    async fn update_client(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: ClientInput,
        #[graphql(default)] archived: bool,
    ) -> Result<Client<A>> {
        let row = clients::update(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            input.into(),
            archived,
        )
        .await?;
        Ok(Client::new(row))
    }
}
