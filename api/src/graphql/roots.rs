//! `QueryRoot` and `MutationRoot`: every product's fields, merged. Nothing is
//! resolved here but `version`, which belongs to no product.
//!
//! The merged objects of one product (and of one topic within it) exist only in
//! Rust: the schema has the two roots' names and one flat list of fields, and a
//! resolver's `parent_type` is the root's. Beside keeping files a readable size,
//! merging keeps each `#[Object]` small, and so each `resolve_field` stack frame
//! — see `api/.cargo/config.toml`.

use std::sync::Arc;

use async_graphql::{MergedObject, Object};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

use super::account::{AccountMutation, AccountQuery};
use super::finance::{FinanceMutation, FinanceQuery};
use super::household::{HouseholdMutation, HouseholdQuery};
use super::support::{SupportMutation, SupportQuery};

// Not doc comments: one on a merged object becomes the type's description in the
// schema.

#[derive(MergedObject)]
pub struct QueryRoot<A: App + HasDb + HasStorage + Send + Sync + 'static>(
    VersionQuery,
    AccountQuery<A>,
    SupportQuery<A>,
    FinanceQuery<A>,
    HouseholdQuery<A>,
);

impl<A: App + HasDb + HasStorage + Send + Sync + 'static> QueryRoot<A> {
    pub fn new() -> Self {
        Self(
            VersionQuery,
            AccountQuery::new(),
            SupportQuery::new(),
            FinanceQuery::new(),
            HouseholdQuery::new(),
        )
    }
}

impl<A: App + HasDb + HasStorage + Send + Sync + 'static> Default for QueryRoot<A> {
    fn default() -> Self {
        Self::new()
    }
}

// The mutations of one document still run one after another, in the document's
// order: async-graphql resolves the root serially, however it is merged.
#[derive(MergedObject)]
pub struct MutationRoot<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>(
    AccountMutation<A>,
    SupportMutation<A>,
    FinanceMutation<A>,
    HouseholdMutation<A>,
);

impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> MutationRoot<A> {
    pub fn new(app: &Arc<A>) -> Self {
        Self(
            AccountMutation::new(app),
            SupportMutation::new(app),
            FinanceMutation::new(app),
            HouseholdMutation::new(app),
        )
    }
}

struct VersionQuery;

#[Object]
impl VersionQuery {
    /// API build version — the git commit this server was built from.
    async fn version(&self) -> String {
        crate::environment::GIT_REV.to_string()
    }
}
