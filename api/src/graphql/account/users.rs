//! The `User` object, `me`, and administering users. See `account::service::users`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::Result;
use async_graphql::{Context, ID, Object};

use crate::account::service::{members, oauth_grants, passkeys, users};
use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::instance::{Instance, MembershipInfo};

use super::oauth_grants::OAuthGrant;
use super::passkeys::PasskeyInfo;

/// A `user` row, exposed over GraphQL. Generic over `A` (rather than holding a
/// concrete app type) so it composes with `build_schema`'s per-binary `A`, the
/// same reason `MutationRoot<A>` is generic — see `graphql::mod`'s doc comment.
#[derive(Debug, PartialEq)]
pub struct User<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::User,
}

impl<A: App + HasDb + Send + Sync> User<A> {
    pub fn new(rec: db::User) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for User<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> User<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn email(&self) -> &str {
        &self.rec.email
    }
    async fn name(&self) -> &str {
        &self.rec.name
    }
    async fn enabled(&self) -> bool {
        self.rec.enabled
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn access_time(&self) -> Option<i64> {
        self.rec.access_time.map(|t| t as i64)
    }
    /// Mirrors `db::User::superuser`. Readable on any `User` object (not
    /// self-guarded like [`Self::passkeys`]) — knowing *whether* someone is
    /// a superuser is not itself sensitive the way passkey credential
    /// metadata is, and the admin user list needs to show it for every row.
    /// It cannot be *set* over GraphQL either way — see
    /// `db::User::superuser`'s doc comment.
    #[graphql(name = "isSuperuser")]
    async fn is_superuser(&self) -> bool {
        self.rec.superuser
    }

    /// The caller's own registered passkeys. **Self only**: now that
    /// `adminUser` lets a superuser look up any user's record, this can no
    /// longer rely on the only path to a `User` object being `me` — a
    /// superuser fetching someone else's passkey *metadata* (registration
    /// time, credential id) would still be a real information leak, even
    /// though it carries no private key material. `FORBIDDEN`, not an empty
    /// list, for anyone but the user themselves (including a superuser) —
    /// an empty list would be indistinguishable from "this user has no
    /// passkeys" and invite exactly the kind of admin-lookup probing this
    /// guard exists to prevent.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn passkeys(&self, ctx: &Context<'_>) -> Result<Vec<PasskeyInfo>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = passkeys::list(&**app, actor(ctx), &self.rec.id).await?;
        Ok(rows.into_iter().map(PasskeyInfo::from).collect())
    }

    /// The caller's own "connected AI apps" (OAuth grants), newest first.
    /// **Self only**, exactly like [`Self::passkeys`] and for the same reason:
    /// `adminUser` lets a superuser look up any user's record, and which AI
    /// clients someone has authorized is theirs to see — `FORBIDDEN`, not an
    /// empty list, for anyone but the user themselves (superusers included).
    /// Filters out anything already past its TTL, since DynamoDB's deletion
    /// lags real expiry.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn oauth_grants(&self, ctx: &Context<'_>) -> Result<Vec<OAuthGrant>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = oauth_grants::list(&**app, actor(ctx), &self.rec.id).await?;
        Ok(rows.into_iter().map(OAuthGrant::new).collect())
    }

    /// Every (non-deleted) instance this user belongs to, and their role in
    /// each — the instance switcher's data source, and also what the admin
    /// user page uses to show a looked-up user's memberships (see this
    /// field's use from `adminUser`: reusing it here, rather than adding a
    /// superuser-only duplicate, keeps "which instances is this user a
    /// member of" defined in exactly one resolver). Deleted instances are
    /// filtered out — see `SCHEMA.md`'s instance soft-delete section for why
    /// this, not a DB-level filter, is where that happens. Same
    /// defence-in-depth guard as [`Self::passkeys`] used to be — unlike
    /// passkeys, a superuser may read it too: reading who belongs to which
    /// instance (not the credentials themselves) is the thing a superuser
    /// legitimately needs `adminUser` for. Anyone else gets `FORBIDDEN` —
    /// `Instance.members` and `Ticket.assignee` hand any member a colleague's
    /// `User`, and which *other* instances (other tenants) that colleague
    /// belongs to is none of their business.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn memberships(&self, ctx: &Context<'_>) -> Result<Vec<MembershipInfo<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = members::of_user(&**app, actor(ctx), &self.rec.id).await?;
        Ok(rows
            .into_iter()
            .map(|(m, i)| MembershipInfo::new(m, Instance::new(i)))
            .collect())
    }
}

pub(super) struct UsersQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> UsersQuery<A> {
    /// The authenticated caller's own user record. Guarded on `Authenticated`
    /// (the only requirement Toolbox's guard enum offers that fits a "must
    /// have *some* credential" query), but only a `User` principal actually has
    /// a record to return — a `Requester` capability token hits the explicit
    /// error below rather than some confusing "not found".
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn me(&self, ctx: &Context<'_>) -> Result<User<A>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(User::new(users::me(&**app, actor(ctx)).await?))
    }

    /// Every user, sorted by email — the admin user list. Superuser-only.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn admin_users(&self, ctx: &Context<'_>) -> Result<Vec<User<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = users::list(&**app, actor(ctx)).await?;
        Ok(rows.into_iter().map(User::new).collect())
    }

    /// One user by id; `null` if no user has that id. Superuser-only. The
    /// returned `User`'s `memberships` field is how the admin user page
    /// shows which instances this user belongs to and in what role — see
    /// [`User::memberships`]'s doc comment for why that field, not a
    /// separate superuser-only one, is reused here. `passkeys` stays
    /// self-only even when reached this way — see that field's doc comment.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn admin_user(&self, ctx: &Context<'_>, id: ID) -> Result<Option<User<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let row = users::get(&**app, actor(ctx), id.as_str()).await?;
        Ok(row.map(User::new))
    }
}

pub(super) struct UsersMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> UsersMutation<A> {
    /// Create a new user. Does not grant any membership — pair with
    /// [`Self::add_member`], mirroring `bin/cli.rs`'s `user create` +
    /// `member add`. Superuser-only. Rejects an email already in use, the
    /// same pre-check the CLI does. `email` is normalized
    /// ([`db::normalize_user_email`] — trimmed and lowercased) before the
    /// taken-email check and the write, the same normalizer every other
    /// entry point that writes or looks up a user email uses
    /// (`bin/cli.rs`'s `user create`, `request_auth_code`,
    /// `verify_auth_code`), so this can never disagree with any of them
    /// about what "the same address" means. This is what makes an
    /// admin-created account's email case-insensitive for login too.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn create_user(&self, ctx: &Context<'_>, email: String, name: String) -> Result<User<A>> {
        let row = users::create(&*self.app, actor(ctx).writer()?, &email, &name).await?;
        Ok(User::new(row))
    }

    /// Update a user's name, email, and enabled state
    /// (`UserUpdateShape::Fields` plus, when the email changed,
    /// `UserUpdateShape::SetEmail`). Superuser-only. `email` is normalized
    /// ([`db::normalize_user_email`]) before comparison and before the
    /// taken-email pre-check against `get_user_id_by_email`, exactly like
    /// [`Self::create_user`] — since `current.email` is itself always
    /// stored normalized, a request that only changes the case of an
    /// already-lowercase email is a no-op, not a conflict. Rejects
    /// `enabled: false` when `id` names the caller themselves —
    /// self-lockout: `Superuser` authorizes acting on users in general, not
    /// any particular one, so nothing else stops a superuser from disabling
    /// their own account and having no way back in short of another
    /// operator running the CLI.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn update_user(
        &self,
        ctx: &Context<'_>,
        id: ID,
        name: String,
        email: String,
        enabled: bool,
    ) -> Result<User<A>> {
        let row = users::update(
            &*self.app,
            actor(ctx).writer()?,
            id.as_str(),
            users::UserInput {
                name,
                email,
                enabled,
            },
        )
        .await?;
        Ok(User::new(row))
    }

    /// **Soft delete.** Disables the user (`enabled = false`, which already
    /// blocks login and every authenticated request — see
    /// `auth::fetch_update_user_auth_info`, which re-checks `enabled` on
    /// every request) and removes every membership they hold. Never a hard
    /// delete: `ticket_message.author_user_id`/`ticket.assignee_user_id`
    /// reference a user by id, so removing the row itself would leave those
    /// references dangling. Superuser-only. Rejects deleting the caller's
    /// own account — same self-lockout reasoning as
    /// [`Self::update_user`]'s doc comment. Written to converge on a retry
    /// after a partial failure: the user is disabled first, then
    /// memberships are deleted one at a time, so a retry that finds the
    /// user already disabled (a prior call's first write succeeded, its
    /// second didn't finish) just re-attempts whatever memberships remain,
    /// rather than failing on an "already disabled" precondition.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn delete_user(&self, ctx: &Context<'_>, id: ID) -> Result<User<A>> {
        let row = users::delete(&*self.app, actor(ctx).writer()?, id.as_str()).await?;
        Ok(User::new(row))
    }
}
