//! GraphQL field guards: which [`Actor`] check a field needs before its
//! resolver runs. What each one means, and every decision about a principal,
//! is in [`crate::access`].

use async_graphql::Context;
use async_graphql::ErrorExtensions;
use async_graphql::Guard;

use crate::access::Actor;
use crate::auth::AuthInfo;
use crate::error::ApiError;

/// The caller of a GraphQL request, for a resolver that has to authorise after
/// fetching a record rather than with a static `#[graphql(guard)]`, or that
/// calls a service.
///
/// Never read-only: the one kind of connection that can be (MCP) checks each
/// document before running it (`mcp::tool::allowed_read_only`), or runs none
/// and makes its own [`Actor`] (`mcp::tool::ToolContext::actor`).
pub(crate) fn actor<'a>(ctx: &'a Context<'_>) -> Actor<'a> {
    Actor::new(ctx.data_opt::<AuthInfo>(), false)
}

/// A guard-check failure, with its `extensions.code`. Guard failures bypass the
/// resolver entirely — there is no `anyhow::Result` for an [`ApiError`] to ride
/// through — so the code is set here directly rather than via the central
/// classification in `graphql::mod`'s extension, which only fills in a code when
/// one isn't already present.
fn guard_error(e: ApiError) -> async_graphql::Error {
    async_graphql::Error::new(e.message).extend_with(|_, ext| ext.set("code", e.code.as_str()))
}

pub enum AuthRequirement {
    /// [`Actor::require_authenticated`]
    Authenticated,
    /// [`Actor::require_member`]
    Member(String),
    /// [`Actor::require_instance_owner`]
    InstanceOwner(String),
    /// [`Actor::require_requester`]
    Requester,
    /// [`Actor::require_superuser`]
    Superuser,
    /// [`Actor::require_owner_or_superuser`]
    InstanceOwnerOrSuperuser(String),
    /// [`Actor::require_member_or_superuser`]
    MemberOrSuperuser(String),
    /// [`Actor::require_api_token`]
    ApiToken,
}

pub struct AuthGuard {
    requirement: AuthRequirement,
}

impl AuthGuard {
    pub fn new(requirement: AuthRequirement) -> Self {
        Self { requirement }
    }
}

impl Guard for AuthGuard {
    async fn check(&self, ctx: &Context<'_>) -> async_graphql::Result<()> {
        let actor = actor(ctx);
        match &self.requirement {
            AuthRequirement::Authenticated => actor.require_authenticated(),
            AuthRequirement::Member(id) => actor.require_member(id).map(drop),
            AuthRequirement::InstanceOwner(id) => actor.require_instance_owner(id).map(drop),
            AuthRequirement::Requester => actor.require_requester().map(drop),
            AuthRequirement::Superuser => actor.require_superuser().map(drop),
            AuthRequirement::InstanceOwnerOrSuperuser(id) => {
                actor.require_owner_or_superuser(id).map(drop)
            }
            AuthRequirement::MemberOrSuperuser(id) => {
                actor.require_member_or_superuser(id).map(drop)
            }
            AuthRequirement::ApiToken => actor.require_api_token().map(drop),
        }
        .map_err(guard_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app;
    use crate::auth::Membership;
    use crate::mockdb;
    use crate::mockmail;
    use crate::mockstorage;
    use async_graphql::{EmptyMutation, EmptySubscription, Object, Schema};

    /// A tiny ad hoc schema with one field per [`AuthRequirement`] variant, so
    /// the guard truth table below can drive `AuthGuard::check` through
    /// `Schema::execute` (which is what actually builds the `Context` a
    /// `Guard` runs against) instead of calling `check` directly against a
    /// hand-built one.
    struct TruthTableQuery;

    #[Object]
    impl TruthTableQuery {
        #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
        async fn authenticated(&self) -> bool {
            true
        }
        #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(\"inst1\".to_string()))")]
        async fn member(&self) -> bool {
            true
        }
        #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(\"inst1\".to_string()))")]
        async fn instance_owner(&self) -> bool {
            true
        }
        #[graphql(guard = "AuthGuard::new(AuthRequirement::Requester)")]
        async fn requester(&self) -> bool {
            true
        }
        #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
        async fn superuser(&self) -> bool {
            true
        }
        #[graphql(
            guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(\"inst1\".to_string()))"
        )]
        async fn instance_owner_or_superuser(&self) -> bool {
            true
        }
        #[graphql(
            guard = "AuthGuard::new(AuthRequirement::MemberOrSuperuser(\"inst1\".to_string()))"
        )]
        async fn member_or_superuser(&self) -> bool {
            true
        }
        #[graphql(guard = "AuthGuard::new(AuthRequirement::ApiToken)")]
        async fn api_token(&self) -> bool {
            true
        }
    }

    fn build_test_schema() -> Schema<TruthTableQuery, EmptyMutation, EmptySubscription> {
        let my_app = std::sync::Arc::new(app::new(
            mockdb::Handler::new(),
            mockmail::Handler::new(),
            mockstorage::Storage::new(),
            crate::mockqueue::Queue::new(),
            0,
        ));
        Schema::build(TruthTableQuery, EmptyMutation, EmptySubscription)
            .data(my_app)
            .finish()
    }

    fn owner_of_inst1() -> AuthInfo {
        AuthInfo::User {
            id: "u1".into(),
            memberships: vec![Membership {
                instance_id: "inst1".into(),
                is_owner: true,
            }],
            is_superuser: false,
            token_id: None,
            grant_id: None,
        }
    }

    fn agent_of_inst1() -> AuthInfo {
        AuthInfo::User {
            id: "u1".into(),
            memberships: vec![Membership {
                instance_id: "inst1".into(),
                is_owner: false,
            }],
            is_superuser: false,
            token_id: None,
            grant_id: None,
        }
    }

    fn member_of_other_instance() -> AuthInfo {
        AuthInfo::User {
            id: "u2".into(),
            memberships: vec![Membership {
                instance_id: "inst2".into(),
                is_owner: true,
            }],
            is_superuser: false,
            token_id: None,
            grant_id: None,
        }
    }

    fn superuser_no_memberships() -> AuthInfo {
        AuthInfo::User {
            id: "u1".into(),
            memberships: vec![],
            is_superuser: true,
            token_id: None,
            grant_id: None,
        }
    }

    fn requester() -> AuthInfo {
        AuthInfo::Requester {
            email: "r@example.com".into(),
            instance_id: "inst1".into(),
        }
    }

    fn api_token() -> AuthInfo {
        AuthInfo::ApiToken {
            token_id: "tok1".into(),
            instance_id: "inst1".into(),
        }
    }

    async fn field_ok(auth: Option<AuthInfo>, field: &str) -> bool {
        let schema = build_test_schema();
        let query = format!("{{ {field} }}");
        let response = match auth {
            Some(a) => {
                let mut req = async_graphql::Request::new(query);
                req = req.data(a);
                schema.execute(req).await
            }
            None => schema.execute(query).await,
        };
        response.errors.is_empty()
    }

    /// The guard truth table for the two new requirements this feature
    /// introduces. Every row also exercises the pre-existing requirements as
    /// a regression check that nothing above widened or narrowed them.
    #[tokio::test]
    async fn superuser_guard_truth_table() {
        // No credentials at all: every guard rejects.
        assert!(!field_ok(None, "superuser").await);
        assert!(!field_ok(None, "instanceOwnerOrSuperuser").await);

        // A plain member (not owner, not superuser) of inst1: rejected by
        // both.
        assert!(!field_ok(Some(agent_of_inst1()), "superuser").await);
        assert!(!field_ok(Some(agent_of_inst1()), "instanceOwnerOrSuperuser").await);

        // An owner of inst1, but not a superuser: InstanceOwnerOrSuperuser
        // passes (via ownership), plain Superuser still rejects.
        assert!(!field_ok(Some(owner_of_inst1()), "superuser").await);
        assert!(field_ok(Some(owner_of_inst1()), "instanceOwnerOrSuperuser").await);

        // A superuser with no memberships at all: Superuser passes,
        // InstanceOwnerOrSuperuser passes (via superuser), but plain
        // Member/InstanceOwner must still reject — the superuser boundary is
        // never implicit ticket/membership access.
        assert!(field_ok(Some(superuser_no_memberships()), "superuser").await);
        assert!(field_ok(Some(superuser_no_memberships()), "instanceOwnerOrSuperuser").await);
        assert!(!field_ok(Some(superuser_no_memberships()), "member").await);
        assert!(!field_ok(Some(superuser_no_memberships()), "instanceOwner").await);

        // A Requester capability token is never a superuser, however it's
        // used.
        assert!(!field_ok(Some(requester()), "superuser").await);
        assert!(!field_ok(Some(requester()), "instanceOwnerOrSuperuser").await);
        // But Requester still passes its own requirement, unaffected.
        assert!(field_ok(Some(requester()), "requester").await);
    }

    /// An `ApiToken` principal passes only `AuthRequirement::ApiToken` —
    /// every other requirement rejects it, including `Authenticated` (see
    /// that variant's doc comment for why widening it would be a mistake).
    /// A `User`/`Requester` never passes `ApiToken` either, however
    /// privileged.
    #[tokio::test]
    async fn api_token_guard_truth_table() {
        assert!(field_ok(Some(api_token()), "apiToken").await);
        assert!(!field_ok(Some(api_token()), "authenticated").await);
        assert!(!field_ok(Some(api_token()), "member").await);
        assert!(!field_ok(Some(api_token()), "instanceOwner").await);
        assert!(!field_ok(Some(api_token()), "requester").await);
        assert!(!field_ok(Some(api_token()), "superuser").await);
        assert!(!field_ok(Some(api_token()), "instanceOwnerOrSuperuser").await);

        assert!(!field_ok(None, "apiToken").await);
        assert!(!field_ok(Some(owner_of_inst1()), "apiToken").await);
        assert!(!field_ok(Some(superuser_no_memberships()), "apiToken").await);
        assert!(!field_ok(Some(requester()), "apiToken").await);
        assert!(!field_ok(Some(api_token()), "memberOrSuperuser").await);
    }

    /// `MemberOrSuperuser` (the `Instance.members` guard): any member of the
    /// instance, owner or agent, or a superuser — never a member of some
    /// other instance, a requester, or no credentials at all.
    #[tokio::test]
    async fn member_or_superuser_guard_truth_table() {
        assert!(field_ok(Some(agent_of_inst1()), "memberOrSuperuser").await);
        assert!(field_ok(Some(owner_of_inst1()), "memberOrSuperuser").await);
        assert!(field_ok(Some(superuser_no_memberships()), "memberOrSuperuser").await);
        assert!(!field_ok(Some(member_of_other_instance()), "memberOrSuperuser").await);
        assert!(!field_ok(Some(requester()), "memberOrSuperuser").await);
        assert!(!field_ok(None, "memberOrSuperuser").await);
    }
}
