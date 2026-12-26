//! Support instances: tickets, the public submit form, broadcasts and settings.
//!
//! Each file has the GraphQL types of the `support::service` module it is
//! named after, their conversions, and its queries and mutations: a resolver gets
//! the caller, converts its input, calls the service — which authorises the
//! caller — and wraps the row. This module merges them into one query and one
//! mutation object, which `graphql::roots` merges with the other products'.

use std::marker::PhantomData;
use std::sync::Arc;

use async_graphql::MergedObject;

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

pub mod broadcasts;
pub mod delivery;
pub mod loaders;
pub mod settings;
pub mod submit;
pub mod tickets;

#[derive(MergedObject)]
pub struct SupportQuery<A: App + HasDb + HasStorage + Send + Sync + 'static>(
    tickets::TicketsQuery<A>,
    submit::SubmitQuery<A>,
);

impl<A: App + HasDb + HasStorage + Send + Sync + 'static> SupportQuery<A> {
    pub(super) fn new() -> Self {
        Self(
            tickets::TicketsQuery(PhantomData),
            submit::SubmitQuery(PhantomData),
        )
    }
}

#[derive(MergedObject)]
pub struct SupportMutation<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>(
    tickets::TicketsMutation<A>,
    submit::SubmitMutation<A>,
    broadcasts::BroadcastsMutation<A>,
    settings::SupportSettingsMutation<A>,
);

impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> SupportMutation<A> {
    pub(super) fn new(app: &Arc<A>) -> Self {
        Self(
            tickets::TicketsMutation { app: app.clone() },
            submit::SubmitMutation { app: app.clone() },
            broadcasts::BroadcastsMutation { app: app.clone() },
            settings::SupportSettingsMutation { app: app.clone() },
        )
    }
}
