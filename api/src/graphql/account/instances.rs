//! Instances: finding one by slug, and administering them. See
//! `account::service::instances`.
//!
//! Every mutation here is guarded on `AuthRequirement::Superuser` and sends no
//! mail — internal bookkeeping, per CLAUDE.md's "Outbound mail" entry, same as
//! `assignTicket`/the requester/CC edits. None of them grant any ticket access:
//! the superuser boundary (CLAUDE.md) is admin + instance settings only. Granting
//! superuser itself has no mutation at all — see `db::User::superuser`'s doc
//! comment: `bin/cli.rs`'s `user set-superuser` is the only way. The same holds
//! for the user and membership mutations in `users` and `members`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, Object};

use crate::account::service::instances;
use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::instance::{Instance, InstanceKindType};

pub(super) struct InstancesQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> InstancesQuery<A> {
    /// Resolve a slug (from a URL: `/app/:slug`) to the full instance record.
    /// Requires *some* authenticated user (checked here, not via a static
    /// `#[graphql(guard)]`, since the guard's `Member(instance_id)` requirement
    /// needs an instance id this resolver only learns after resolving the
    /// slug) and, once resolved, that the caller is actually a member of that
    /// instance. A slug that doesn't resolve, or that resolves to an instance
    /// the caller isn't a member of, is reported identically — `None` — so a
    /// non-member can't use this to probe which slugs exist.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn instance(&self, ctx: &Context<'_>, slug: String) -> Result<Option<Instance<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let row = instances::by_slug(&**app, actor(ctx), &slug).await?;
        Ok(row.map(Instance::new))
    }

    /// Every instance, **including soft-deleted ones**, sorted by name — the
    /// admin instance list. Superuser-only; unlike every other way an
    /// `Instance` is reached, this deliberately does not filter `deleted`
    /// out, since restoring a deleted instance is exactly what this list is
    /// for. A superuser reaching an instance this way still gets no ticket
    /// access to it — see `CLAUDE.md`'s superuser boundary house rule; this
    /// query and `adminInstance` expose settings-shaped data only
    /// (`Instance`'s own fields, `inboundAddresses`, `members`), never a
    /// `tickets`/`ticket` path, because `Instance` has none.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn admin_instances(&self, ctx: &Context<'_>) -> Result<Vec<Instance<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = instances::list(&**app, actor(ctx)).await?;
        Ok(rows.into_iter().map(Instance::new).collect())
    }

    /// One instance by id, including a soft-deleted one; `null` if no
    /// instance has that id at all. Superuser-only — see
    /// [`Self::admin_instances`]'s doc comment.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn admin_instance(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Instance<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let row = instances::get(&**app, actor(ctx), id.as_str()).await?;
        Ok(row.map(Instance::new))
    }
}

pub(super) struct InstancesMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    InstancesMutation<A>
{
    /// Create a new instance. Superuser-only — instance creation is now also
    /// a web action, not only `bin/cli.rs`'s `instance create`, but stays
    /// gated the same way: an operator-driven, low-frequency action, not a
    /// self-serve one. Slug format (`db::validate_slug`) and the taken-slug
    /// pre-check (`get_instance_id_by_slug`) mirror the CLI's `instance
    /// create` exactly, so the two entry points can never disagree about
    /// what counts as a valid or available slug — see `SCHEMA.md`'s
    /// slug-uniqueness race entry for the pre-check-then-write window this
    /// still leaves open, unchanged by this mutation existing. `fromName`
    /// defaults to `name`, matching the CLI.
    #[allow(clippy::too_many_arguments)]
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn create_instance(
        &self,
        ctx: &Context<'_>,
        name: String,
        slug: String,
        from_name: Option<String>,
        signature: Option<String>,
        public_submission_enabled: bool,
        #[graphql(default_with = "InstanceKindType::Support")] kind: InstanceKindType,
    ) -> Result<Instance<A>> {
        let row = instances::create(
            &*self.app,
            actor(ctx).writer()?,
            instances::NewInstance {
                name,
                slug,
                from_name,
                signature,
                public_submission_enabled,
                kind: kind.into(),
            },
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Update an instance's name/from-name/signature/public-submission
    /// setting (`InstanceUpdateShape::Fields`). Superuser-only. There is no
    /// `slug` argument — slugs are immutable once created (a rename would
    /// break `[#{slug}-{number}]` subject tags already stamped on past
    /// tickets and emailed to requesters). Deleting/restoring is a separate
    /// mutation, [`Self::set_instance_deleted`] — matching
    /// `InstanceUpdateShape` itself treating `deleted` as its own variant.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn update_instance(
        &self,
        ctx: &Context<'_>,
        id: ID,
        name: String,
        from_name: String,
        signature: String,
        public_submission_enabled: bool,
    ) -> Result<Instance<A>> {
        let row = instances::update(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            instances::InstanceInput {
                name,
                from_name,
                signature,
                public_submission_enabled,
            },
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Soft-delete (`deleted: true`) or restore (`deleted: false`) an
    /// instance — `db::InstanceUpdateShape::SetDeleted`. Superuser-only.
    /// See `SCHEMA.md`'s instance soft-delete section for what `deleted`
    /// now actually hides: the instance drops out of every member's
    /// `memberships` list, `instance(slug)` resolves to `null` for it (both
    /// identically to "not a member"/"no such slug", not an error — no
    /// probing), and inbound mail addressed to it is dropped the same way
    /// mail to no known instance is (logged, no ticket, no mail sent) rather
    /// than continuing to open tickets nobody will ever see. A no-op
    /// transition (already at the requested state) still succeeds, mirroring
    /// `setTicketStatus`'s idempotency.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn set_instance_deleted(
        &self,
        ctx: &Context<'_>,
        id: ID,
        deleted: bool,
    ) -> Result<Instance<A>> {
        let row =
            instances::set_deleted(&*self.app, actor(ctx).writer()?, id.as_str(), deleted).await?;
        Ok(Instance::new(row))
    }
}
