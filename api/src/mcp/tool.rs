//! Shared plumbing for MCP tools: how one runs a GraphQL document as its
//! caller, and how a result is rendered for the protocol. The finance tools
//! call their service instead ([`super::typed`]) and share only the latter.
//!
//! **Same permissions, by construction.** No tool touches the database
//! directly. One that uses GraphQL runs a fixed GraphQL document against the in-process
//! schema with the caller's [`AuthInfo`] attached exactly as the GraphQL
//! endpoint builds its own request (`server.rs::index` /
//! `bin/lambda/handler.rs`) — `AuthInfo`, the app, `ClientIp`, the dataloader —
//! so every existing authorization guard (membership checks, the superuser
//! boundary, `NOT_FOUND` for a ticket you can't see, …) applies unchanged. A tool
//! never widens what its caller could already do over GraphQL; it can only
//! narrow it.

use std::sync::Arc;

use async_graphql::Variables;
use serde_json::{Value, json};

use crate::access::{Actor, READ_ONLY_REFUSAL};
use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::auth::AuthInfo;
use crate::graphql::{self, ClientIp, ToolboxSchema};

/// The app and the authenticated caller a tool runs as.
pub struct ToolContext<'a, A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
{
    pub app: &'a Arc<A>,
    pub schema: &'a ToolboxSchema<A>,
    pub auth_info: &'a AuthInfo,
    pub client_ip: &'a ClientIp,
    /// The connection was approved read-only: [`Self::run`] refuses every
    /// mutation but [`READ_ONLY_MUTATIONS`].
    pub read_only: bool,
    /// The connection reaches only some of its user's instances (already
    /// applied to `auth_info`; kept so `whoami` can say so).
    pub instance_limited: bool,
}

/// Mutations a read-only connection may still run: each only hands back a
/// download link to something that already exists (rendering and caching the
/// file on the way), and changes nothing a user could see.
pub const READ_ONLY_MUTATIONS: &[&str] = &["downloadHouseholdInvestmentWorkbook"];

/// Whether a read-only connection may run `document`: a query always, a
/// mutation only when every root field is in [`READ_ONLY_MUTATIONS`], anything
/// that doesn't parse or isn't plainly one of those never. Decided from the
/// document itself, so a new tool needs no flag to be covered. (A tool that
/// runs no document can't write without a `Writer`: see [`super::typed`].)
pub fn allowed_read_only(document: &str) -> bool {
    use async_graphql::parser::types::{DocumentOperations, OperationType, Selection};
    let Ok(doc) = async_graphql::parser::parse_query(document) else {
        return false;
    };
    let operations: Vec<_> = match &doc.operations {
        DocumentOperations::Single(op) => vec![op],
        DocumentOperations::Multiple(ops) => ops.values().collect(),
    };
    operations.iter().all(|op| match op.node.ty {
        OperationType::Query => true,
        OperationType::Subscription => false,
        OperationType::Mutation => op.node.selection_set.node.items.iter().all(|item| {
            matches!(&item.node, Selection::Field(f)
                if READ_ONLY_MUTATIONS.contains(&f.node.name.node.as_str()))
        }),
    })
}

impl<A> ToolContext<'_, A>
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    /// The caller, for a tool that calls a service itself ([`super::typed`]):
    /// this connection's user, able to write only if the connection is.
    pub fn actor(&self) -> Actor<'_> {
        Actor::new(Some(self.auth_info), self.read_only)
    }

    /// Run a fixed GraphQL document as the caller (see the module doc). Returns
    /// the response's `data` as plain JSON on success, or every error message on
    /// failure (a guard rejection, a not-found, a validation failure — whatever
    /// GraphQL raised).
    pub async fn run(&self, document: &str, variables: Value) -> Result<Value, Vec<String>> {
        if self.read_only && !allowed_read_only(document) {
            return Err(vec![READ_ONLY_REFUSAL.to_string()]);
        }
        let auth_info: AuthInfo = (*self.auth_info).clone();
        let app: Arc<A> = Arc::clone(self.app);
        let client_ip: ClientIp = (*self.client_ip).clone();
        let request = async_graphql::Request::new(document.to_string())
            .variables(Variables::from_json(variables))
            .data(auth_info)
            .data(graphql::get_dataloader(app.clone()))
            .data(app)
            .data(client_ip);
        let response = self.schema.execute(request).await;
        if !response.errors.is_empty() {
            return Err(response.errors.iter().map(|e| e.message.clone()).collect());
        }
        Ok(response.data.into_json().unwrap_or(Value::Null))
    }
}

/// The result of running a tool: either its data (rendered as both
/// `structuredContent` and a pretty-printed text block) or a list of error
/// messages (rendered as `isError: true` text) — see [`Self::into_json`].
#[derive(Debug)]
pub enum ToolOutcome {
    Ok(Value),
    /// Data plus further content blocks after its text (an image, an
    /// embedded file) — what a tool that returns a file itself uses. The
    /// blocks are in `content` only, never in `structuredContent`.
    OkWithContent(Value, Vec<Value>),
    Error(Vec<String>),
}

impl ToolOutcome {
    pub fn into_json(self) -> Value {
        match self {
            ToolOutcome::Ok(data) => {
                let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": data,
                    "isError": false,
                })
            }
            ToolOutcome::OkWithContent(data, blocks) => {
                let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
                let mut content = vec![json!({ "type": "text", "text": text })];
                content.extend(blocks);
                json!({
                    "content": content,
                    "structuredContent": data,
                    "isError": false,
                })
            }
            ToolOutcome::Error(messages) => json!({
                "content": [{ "type": "text", "text": messages.join("\n") }],
                "isError": true,
            }),
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        ToolOutcome::Error(vec![message.into()])
    }
}

impl From<Result<Value, Vec<String>>> for ToolOutcome {
    fn from(result: Result<Value, Vec<String>>) -> Self {
        match result {
            Ok(v) => ToolOutcome::Ok(v),
            Err(e) => ToolOutcome::Error(e),
        }
    }
}

pub fn missing_argument(name: &str) -> ToolOutcome {
    ToolOutcome::error(super::args::missing(name))
}

/// A string among a GraphQL tool's arguments.
pub fn string_arg<'a>(arguments: &'a Value, name: &str) -> Option<&'a str> {
    arguments.get(name).and_then(Value::as_str)
}

/// Move a mutation's root field to the tool's documented output key.
pub fn rename(result: Result<Value, Vec<String>>, from: &str, to: &str) -> ToolOutcome {
    result
        .map(|mut data| json!({ to: data[from].take() }))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_only_connection_runs_queries_and_download_links_only() {
        assert!(allowed_read_only("query McpWhoami { me { id } }"));
        assert!(allowed_read_only("{ me { id } }"));
        assert!(allowed_read_only(
            "mutation McpBook($id: ID!) { downloadHouseholdInvestmentWorkbook(instanceId: $id) }"
        ));
        assert!(!allowed_read_only(
            "mutation McpNote($t: ID!, $b: String!) { addInternalNote(ticketId: $t, body: $b) { id } }"
        ));
        // One allowed field doesn't carry another.
        assert!(!allowed_read_only(
            "mutation M($id: ID!) { downloadHouseholdInvestmentWorkbook(instanceId: $id) deleteInvoice(id: $id) }"
        ));
        // Nor does a second operation, or an alias that reads like a download.
        assert!(!allowed_read_only(
            "query A { me { id } } mutation B($id: ID!) { deleteInvoice(id: $id) }"
        ));
        assert!(!allowed_read_only(
            "mutation M($id: ID!) { downloadHouseholdInvestmentWorkbook: deleteInvoice(id: $id) }"
        ));
        assert!(!allowed_read_only("mutation M { ...F }"));
        assert!(!allowed_read_only("not graphql"));
    }
}
