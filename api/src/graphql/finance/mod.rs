//! Finance instances: clients, projects, billing, expenses and reports.
//!
//! Each file has the GraphQL types of the `finance::service` module it is
//! named after, their conversions, and its queries and mutations: a resolver gets
//! the caller, converts its input, calls the service — which authorises the
//! caller — and wraps the row. This module merges them into one query and one
//! mutation object, which `graphql::roots` merges with the other products'.

use std::marker::PhantomData;
use std::sync::Arc;

use async_graphql::MergedObject;

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

pub mod clients;
pub mod credit_notes;
pub mod documents;
pub mod expenses;
pub mod invoices;
pub mod items;
pub mod loaders;
pub mod payments;
pub mod projects;
pub mod reports;
pub mod settings;

#[derive(MergedObject)]
pub struct FinanceQuery<A: App + HasDb + HasStorage + Send + Sync + 'static>(
    clients::ClientsQuery<A>,
    projects::ProjectsQuery<A>,
    items::ItemsQuery<A>,
    invoices::InvoicesQuery<A>,
    credit_notes::CreditNotesQuery<A>,
    expenses::ExpensesQuery<A>,
    reports::ReportsQuery<A>,
);

impl<A: App + HasDb + HasStorage + Send + Sync + 'static> FinanceQuery<A> {
    pub(super) fn new() -> Self {
        Self(
            clients::ClientsQuery(PhantomData),
            projects::ProjectsQuery(PhantomData),
            items::ItemsQuery(PhantomData),
            invoices::InvoicesQuery(PhantomData),
            credit_notes::CreditNotesQuery(PhantomData),
            expenses::ExpensesQuery(PhantomData),
            reports::ReportsQuery(PhantomData),
        )
    }
}

#[derive(MergedObject)]
pub struct FinanceMutation<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>(
    settings::FinanceSettingsMutation<A>,
    clients::ClientsMutation<A>,
    projects::ProjectsMutation<A>,
    items::ItemsMutation<A>,
    invoices::InvoicesMutation<A>,
    payments::PaymentsMutation<A>,
    credit_notes::CreditNotesMutation<A>,
    documents::DocumentsMutation<A>,
    expenses::ExpensesMutation<A>,
    reports::ReportsMutation<A>,
);

impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> FinanceMutation<A> {
    pub(super) fn new(app: &Arc<A>) -> Self {
        Self(
            settings::FinanceSettingsMutation { app: app.clone() },
            clients::ClientsMutation { app: app.clone() },
            projects::ProjectsMutation { app: app.clone() },
            items::ItemsMutation { app: app.clone() },
            invoices::InvoicesMutation { app: app.clone() },
            payments::PaymentsMutation { app: app.clone() },
            credit_notes::CreditNotesMutation { app: app.clone() },
            documents::DocumentsMutation { app: app.clone() },
            expenses::ExpensesMutation { app: app.clone() },
            reports::ReportsMutation { app: app.clone() },
        )
    }
}
