//! Projects. See `finance::service::projects`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::finance::report;
use crate::finance::service::projects;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::{DatabaseLoader, InstanceId};
use crate::graphql::instance::Instance;

use super::clients::Client;
use super::loaders::ClientId;
use super::settings::{Brand, load_brand};

/// `createProject`'s argument.
///
/// - `clientId`: the client its invoices bill — one of the instance's,
///   not archived.
/// - `reference`: printed on its invoices, unless an invoice sets its own.
/// - `defaultUnitPriceCents`: the GST-exclusive rate a new billable item on
///   this project gets when it doesn't name one.
#[derive(InputObject, Clone, Debug)]
pub struct CreateProjectInput {
    pub client_id: ID,
    /// The brand its invoices go out under; omitted or `"default"` means
    /// the default brand.
    pub brand_id: Option<ID>,
    pub name: String,
    pub reference: Option<String>,
    pub default_unit_price_cents: Option<i64>,
}

impl From<CreateProjectInput> for projects::ProjectInput {
    fn from(i: CreateProjectInput) -> Self {
        Self {
            client_id: i.client_id.0,
            brand_id: i.brand_id.map(|id| id.0),
            name: i.name,
            reference: i.reference,
            default_unit_price_cents: i.default_unit_price_cents,
        }
    }
}

/// `updateProject`'s argument — full-replace, including `archived`: an
/// omitted optional field is cleared.
#[derive(InputObject, Clone, Debug)]
pub struct UpdateProjectInput {
    /// Moving a project to another client changes what its drafts bill,
    /// never a finalized invoice.
    pub client_id: ID,
    /// Omitted or `"default"` means the default brand. Moving a project to
    /// another brand changes its drafts, never a finalized invoice.
    pub brand_id: Option<ID>,
    pub name: String,
    pub reference: Option<String>,
    pub default_unit_price_cents: Option<i64>,
    pub archived: bool,
}

/// Everything but `archived`, which `projects::update` takes apart.
impl From<UpdateProjectInput> for projects::ProjectInput {
    fn from(i: UpdateProjectInput) -> Self {
        Self {
            client_id: i.client_id.0,
            brand_id: i.brand_id.map(|id| id.0),
            name: i.name,
            reference: i.reference,
            default_unit_price_cents: i.default_unit_price_cents,
        }
    }
}

/// A `project` row, exposed over GraphQL to its finance instance's
/// members. Finance-only — see `db::Project`'s doc comment.
#[derive(Debug, PartialEq)]
pub struct Project<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Project,
}

impl<A: App + HasDb + Send + Sync> Project<A> {
    pub fn new(rec: db::Project) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Project<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Project<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment.
    async fn instance(&self, ctx: &Context<'_>) -> Result<Instance<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(InstanceId(ID(self.rec.instance_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load instance via DataLoader: {}", e))?
            .map(Instance::new)
            .ok_or_else(|| anyhow!("Instance with ID {} missing", self.rec.instance_id))
    }
    async fn name(&self) -> &str {
        &self.rec.name
    }
    /// The client its invoices bill. Dataloaded.
    async fn client(&self, ctx: &Context<'_>) -> Result<Client<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(ClientId(ID(self.rec.client_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load client via DataLoader: {}", e))?
            .map(Client::new)
            .ok_or_else(|| anyhow!("Client with ID {} missing", self.rec.client_id))
    }
    /// Printed on its invoices, unless an invoice sets its own.
    async fn reference(&self) -> Option<&str> {
        self.rec.reference.as_deref()
    }
    /// GST-exclusive cents a new billable item gets when it names no price.
    async fn default_unit_price_cents(&self) -> Option<i64> {
        self.rec.default_unit_price_cents
    }
    /// The brand this project's invoices go out under.
    async fn brand(&self, ctx: &Context<'_>) -> Result<Brand> {
        load_brand::<A>(ctx, &self.rec.instance_id, self.rec.brand_id.as_deref()).await
    }
    /// What this project has invoiced, been paid, and cost — computed from
    /// every finalized invoice, expense and unbilled item on it. Reads all
    /// of them, so ask for it on one project at a time, not on a list.
    async fn financials(&self, ctx: &Context<'_>) -> Result<ProjectFinancialsInfo> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(projects::financials(&**app, &self.rec).await?.into())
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

/// `Project.financials`. Everything GST-exclusive except where named —
/// and `expensesCents`, which is what the expenses cost net of the GST
/// claimed back (the full amount for a business not registered for GST).
#[derive(SimpleObject, Clone, Debug)]
pub struct ProjectFinancialsInfo {
    /// Finalized invoices, net of credit notes.
    pub invoiced_cents: i64,
    pub invoiced_incl_gst_cents: i64,
    pub paid_cents: i64,
    pub outstanding_cents: i64,
    pub expenses_cents: i64,
    /// Billable items not yet on any invoice.
    pub unbilled_cents: i64,
    /// Invoiced − expenses.
    pub profit_cents: i64,
}

impl From<report::ProjectFinancials> for ProjectFinancialsInfo {
    fn from(f: report::ProjectFinancials) -> Self {
        Self {
            invoiced_cents: f.invoiced_cents,
            invoiced_incl_gst_cents: f.invoiced_incl_gst_cents,
            paid_cents: f.paid_cents,
            outstanding_cents: f.outstanding_cents,
            expenses_cents: f.expenses_cents,
            unbilled_cents: f.unbilled_cents,
            profit_cents: f.profit_cents,
        }
    }
}

pub(super) struct ProjectsQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> ProjectsQuery<A> {
    /// Every project for a finance instance, sorted by name
    /// case-insensitively — the projects list page's data source.
    /// Unpaginated, like `Instance.inboundAddresses` (see
    /// `db::Handler::list_projects_by_instance`'s doc comment for why).
    /// Rejects a support instance with a plain validation error — the caller
    /// is a real member of a real instance, just the wrong kind, unlike
    /// `addInboundAddress`'s "treat as not found" posture for the opposite
    /// direction.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn projects(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_archived: bool,
    ) -> Result<Vec<Project<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows =
            projects::list(&**app, actor(ctx), instance_id.as_str(), include_archived).await?;
        Ok(rows.into_iter().map(Project::new).collect())
    }

    /// Fetch a single project by id. Reachable only by a member of its
    /// (finance) instance — a project that doesn't exist, belongs to an
    /// instance the caller isn't a member of, or belongs to a support
    /// instance, is reported identically — `null` — mirroring
    /// [`Self::ticket`]'s no-probing posture.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn project(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Project<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let row = projects::get(&**app, actor(ctx), id.as_str()).await?;
        Ok(row.map(Project::new))
    }
}

pub(super) struct ProjectsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> ProjectsMutation<A> {
    /// Create a project in a finance instance. Member (owner or agent) —
    /// managing projects/items/draft invoices is day-to-day work, not an
    /// owner-only setting, per CLAUDE.md's "Finance" house rule. Rejects a
    /// support instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_project(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: CreateProjectInput,
    ) -> Result<Project<A>> {
        let row = projects::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Project::new(row))
    }

    /// Update a project — full replace, including `archived`. Takes only
    /// `id`; the instance it belongs to is a fact of the record, so
    /// authorization happens in the body after fetching the row (mirroring
    /// `require_ticket_member`) rather than a static `#[graphql(guard)]`. A
    /// project that doesn't exist, or whose instance the caller isn't a
    /// member of, is `NOT_FOUND` either way — no probing.
    async fn update_project(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: UpdateProjectInput,
    ) -> Result<Project<A>> {
        let archived = input.archived;
        let row = projects::update(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            input.into(),
            archived,
        )
        .await?;
        Ok(Project::new(row))
    }
}
