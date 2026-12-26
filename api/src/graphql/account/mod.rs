//! Users, sign-in, connected apps, and administering instances and their
//! members.
//!
//! Each file has the GraphQL types of the `account::service` module it is
//! named after, their conversions, and its queries and mutations: a resolver gets
//! the caller, converts its input, calls the service — which authorises the
//! caller — and wraps the row. This module merges them into one query and one
//! mutation object, which `graphql::roots` merges with the other products'.

use std::marker::PhantomData;
use std::sync::Arc;

use async_graphql::MergedObject;

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

pub mod instances;
pub mod login;
pub mod members;
pub mod oauth_grants;
pub mod passkeys;
pub mod users;

#[derive(MergedObject)]
pub struct AccountQuery<A: App + HasDb + HasStorage + Send + Sync + 'static>(
    oauth_grants::OauthGrantsQuery<A>,
    users::UsersQuery<A>,
    instances::InstancesQuery<A>,
);

impl<A: App + HasDb + HasStorage + Send + Sync + 'static> AccountQuery<A> {
    pub(super) fn new() -> Self {
        Self(
            oauth_grants::OauthGrantsQuery(PhantomData),
            users::UsersQuery(PhantomData),
            instances::InstancesQuery(PhantomData),
        )
    }
}

#[derive(MergedObject)]
pub struct AccountMutation<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>(
    login::LoginMutation<A>,
    passkeys::PasskeysMutation<A>,
    oauth_grants::OauthGrantsMutation<A>,
    users::UsersMutation<A>,
    instances::InstancesMutation<A>,
    members::MembersMutation<A>,
);

impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> AccountMutation<A> {
    pub(super) fn new(app: &Arc<A>) -> Self {
        Self(
            login::LoginMutation { app: app.clone() },
            passkeys::PasskeysMutation { app: app.clone() },
            oauth_grants::OauthGrantsMutation { app: app.clone() },
            users::UsersMutation { app: app.clone() },
            instances::InstancesMutation { app: app.clone() },
            members::MembersMutation { app: app.clone() },
        )
    }
}
