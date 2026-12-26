//! Household instances (see CLAUDE.md's "Household" entry).
//!
//! Each file has the GraphQL types of the `household::service` module it is
//! named after, their conversions, and its queries and mutations: a resolver gets
//! the caller, converts its input, calls the service — which authorises the
//! caller — and wraps the row. This module merges them into one query and one
//! mutation object, which `graphql::roots` merges with the other products'.

use std::marker::PhantomData;
use std::sync::Arc;

use async_graphql::MergedObject;

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

pub mod accounts;
pub mod balances;
pub mod enrichment;
pub mod events;
pub mod fx;
pub mod imports;
pub mod links;
pub mod merchants;
pub mod people;
pub mod portfolio;
pub mod provisional;
pub mod receipts;
pub mod review;
pub mod rules;
pub mod spending;
pub mod transactions;

#[derive(MergedObject)]
pub struct HouseholdQuery<A: App + HasDb + HasStorage + Send + Sync + 'static>(
    people::HouseholdPeopleQuery<A>,
    accounts::HouseholdAccountsQuery<A>,
    fx::HouseholdFxQuery<A>,
    imports::HouseholdImportsQuery<A>,
    balances::HouseholdBalancesQuery<A>,
    transactions::HouseholdTransactionsQuery<A>,
    enrichment::HouseholdEnrichmentQuery<A>,
    merchants::HouseholdMerchantsQuery<A>,
    events::HouseholdEventsQuery<A>,
    rules::HouseholdRulesQuery<A>,
    review::HouseholdReviewQuery<A>,
    links::HouseholdLinksQuery<A>,
    receipts::HouseholdReceiptsQuery<A>,
    provisional::HouseholdProvisionalQuery<A>,
    spending::HouseholdSpendingQuery<A>,
    portfolio::HouseholdPortfolioQuery<A>,
);

impl<A: App + HasDb + HasStorage + Send + Sync + 'static> HouseholdQuery<A> {
    pub(super) fn new() -> Self {
        Self(
            people::HouseholdPeopleQuery(PhantomData),
            accounts::HouseholdAccountsQuery(PhantomData),
            fx::HouseholdFxQuery(PhantomData),
            imports::HouseholdImportsQuery(PhantomData),
            balances::HouseholdBalancesQuery(PhantomData),
            transactions::HouseholdTransactionsQuery(PhantomData),
            enrichment::HouseholdEnrichmentQuery(PhantomData),
            merchants::HouseholdMerchantsQuery(PhantomData),
            events::HouseholdEventsQuery(PhantomData),
            rules::HouseholdRulesQuery(PhantomData),
            review::HouseholdReviewQuery(PhantomData),
            links::HouseholdLinksQuery(PhantomData),
            receipts::HouseholdReceiptsQuery(PhantomData),
            provisional::HouseholdProvisionalQuery(PhantomData),
            spending::HouseholdSpendingQuery(PhantomData),
            portfolio::HouseholdPortfolioQuery(PhantomData),
        )
    }
}

#[derive(MergedObject)]
pub struct HouseholdMutation<
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
>(
    people::HouseholdPeopleMutation<A>,
    accounts::HouseholdAccountsMutation<A>,
    fx::HouseholdFxMutation<A>,
    imports::HouseholdImportsMutation<A>,
    balances::HouseholdBalancesMutation<A>,
    enrichment::HouseholdEnrichmentMutation<A>,
    merchants::HouseholdMerchantsMutation<A>,
    events::HouseholdEventsMutation<A>,
    rules::HouseholdRulesMutation<A>,
    review::HouseholdReviewMutation<A>,
    links::HouseholdLinksMutation<A>,
    receipts::HouseholdReceiptsMutation<A>,
    provisional::HouseholdProvisionalMutation<A>,
    portfolio::HouseholdPortfolioMutation<A>,
);

impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    HouseholdMutation<A>
{
    pub(super) fn new(app: &Arc<A>) -> Self {
        Self(
            people::HouseholdPeopleMutation { app: app.clone() },
            accounts::HouseholdAccountsMutation { app: app.clone() },
            fx::HouseholdFxMutation { app: app.clone() },
            imports::HouseholdImportsMutation { app: app.clone() },
            balances::HouseholdBalancesMutation { app: app.clone() },
            enrichment::HouseholdEnrichmentMutation { app: app.clone() },
            merchants::HouseholdMerchantsMutation { app: app.clone() },
            events::HouseholdEventsMutation { app: app.clone() },
            rules::HouseholdRulesMutation { app: app.clone() },
            review::HouseholdReviewMutation { app: app.clone() },
            links::HouseholdLinksMutation { app: app.clone() },
            receipts::HouseholdReceiptsMutation { app: app.clone() },
            provisional::HouseholdProvisionalMutation { app: app.clone() },
            portfolio::HouseholdPortfolioMutation { app: app.clone() },
        )
    }
}
