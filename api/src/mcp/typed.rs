//! An MCP tool: its [`tool_args!`](super::args) and
//! an async function taking the app, the caller and those arguments.
//!
//! ```ignore
//! Tool::write("delete_expense", "Delete expense", "Permanently delete …", delete_expense)
//!     .returns(|| wrap("deletedId", json!({ "type": "string" })))
//!     .destructive(true)
//!     .idempotent(true)
//!
//! async fn delete_expense(app: &impl ToolApp, who: Writer<'_>, args: ById) -> Result<Value> {
//!     Ok(json!({ "deletedId": expenses::delete(app, who, &args.id).await? }))
//! }
//! ```
//!
//! **A read-only connection can't reach a tool that changes something**,
//! because [`Tool::write`] is the only way to get a [`Writer`]: the refusal
//! comes from [`Actor::writer`], after the arguments are read and before the
//! tool runs at all. [`Tool::read`] hands its function an [`Actor`], from which
//! a service that writes can't be called, and is what annotates the tool
//! `readOnlyHint`. So the annotation and the enforcement are the same choice.
//!
//! Everything else about who may do what is the service's: the caller here is
//! the connection's own [`AuthInfo`](crate::auth::AuthInfo), already narrowed
//! to its instances.

use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;

use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::access::{Actor, Writer};
use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::error::{ApiError, ErrorCode};
use crate::page::Page;

use super::args::{Fields, object_schema, read_object};
use super::tool::ToolOutcome;

/// What every tool may need of the app.
pub trait ToolApp: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static {}
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> ToolApp for A {}

type Reply<'a> = Pin<Box<dyn Future<Output = Result<ToolOutcome>> + Send + 'a>>;

/// Reads the arguments and starts the tool, or says why not.
type Start<A> = Box<
    dyn for<'a> Fn(&'a A, Actor<'a>, &Value) -> std::result::Result<Reply<'a>, String>
        + Send
        + Sync,
>;

/// An async function a [`Tool`] can run, for a caller of type `Who`. It returns
/// its data, or a [`ToolOutcome`] when a file goes with that
/// ([`ToolOutcome::OkWithContent`]).
pub trait Handler<'a, A, Who, Args>: Copy + Send + Sync + 'static {
    fn start(self, app: &'a A, who: Who, args: Args) -> Reply<'a>;
}

impl<'a, A, Who, Args, F, Fut, Out> Handler<'a, A, Who, Args> for F
where
    A: 'a,
    F: Fn(&'a A, Who, Args) -> Fut + Copy + Send + Sync + 'static,
    Fut: Future<Output = Result<Out>> + Send + 'a,
    Out: Into<ToolOutcome>,
{
    fn start(self, app: &'a A, who: Who, args: Args) -> Reply<'a> {
        let running = self(app, who, args);
        Box::pin(async move { running.await.map(Into::into) })
    }
}

/// One tool: its `tools/list` entry, and how to run it.
pub struct Tool<A> {
    name: &'static str,
    old_name: Option<&'static str>,
    title: &'static str,
    annotated_title: &'static str,
    description: Cow<'static, str>,
    input_schema: fn() -> Value,
    output_schema: fn() -> Value,
    read_only: bool,
    idempotent: Option<bool>,
    destructive: Option<bool>,
    open_world: Option<bool>,
    start: Start<A>,
}

impl<A: ToolApp> Tool<A> {
    /// A tool that changes nothing a user could see. A read-only connection
    /// may use it.
    pub fn read<Args, H>(
        name: &'static str,
        title: &'static str,
        description: impl Into<Cow<'static, str>>,
        handler: H,
    ) -> Self
    where
        Args: Fields + 'static,
        H: for<'a> Handler<'a, A, Actor<'a>, Args>,
    {
        Self::new::<Args>(
            name,
            title,
            description.into(),
            true,
            Box::new(move |app, who, arguments| {
                let args = read_object("", arguments)?;
                Ok(handler.start(app, who, args))
            }),
        )
    }

    /// A tool that changes something. Refused to a read-only connection.
    pub fn write<Args, H>(
        name: &'static str,
        title: &'static str,
        description: impl Into<Cow<'static, str>>,
        handler: H,
    ) -> Self
    where
        Args: Fields + 'static,
        H: for<'a> Handler<'a, A, Writer<'a>, Args>,
    {
        Self::new::<Args>(
            name,
            title,
            description.into(),
            false,
            Box::new(move |app, who, arguments| {
                let args = read_object("", arguments)?;
                let who = who.writer().map_err(|e| e.to_string())?;
                Ok(handler.start(app, who, args))
            }),
        )
    }

    fn new<Args: Fields>(
        name: &'static str,
        title: &'static str,
        description: Cow<'static, str>,
        read_only: bool,
        start: Start<A>,
    ) -> Self {
        Self {
            name,
            old_name: None,
            title,
            annotated_title: title,
            description,
            input_schema: object_schema::<Args>,
            output_schema: || json!({ "type": "object" }),
            read_only,
            idempotent: Some(read_only),
            destructive: None,
            open_world: None,
            start,
        }
    }

    /// Its `outputSchema`.
    pub fn returns(mut self, schema: fn() -> Value) -> Self {
        self.output_schema = schema;
        self
    }

    /// Whether calling it again with the same arguments changes nothing more.
    /// A tool that only reads is; one that writes isn't unless it says so.
    pub fn idempotent(mut self, idempotent: bool) -> Self {
        self.idempotent = Some(idempotent);
        self
    }

    /// Say nothing about that in its `annotations`.
    pub fn idempotence_unstated(mut self) -> Self {
        self.idempotent = None;
        self
    }

    /// A name it had before, still answered but not listed.
    pub fn formerly(mut self, old_name: &'static str) -> Self {
        self.old_name = Some(old_name);
        self
    }

    /// The title in its `annotations`, where that isn't the same as its own.
    pub fn short_title(mut self, title: &'static str) -> Self {
        self.annotated_title = title;
        self
    }

    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = Some(destructive);
        self
    }

    /// Whether it reaches anyone outside Toolbox (it sends mail).
    pub fn open_world(mut self, open_world: bool) -> Self {
        self.open_world = Some(open_world);
        self
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Its `tools/list` entry.
    fn entry(&self) -> Value {
        let mut annotations = Map::new();
        annotations.insert("title".into(), json!(self.annotated_title));
        if let Some(idempotent) = self.idempotent {
            annotations.insert("idempotentHint".into(), json!(idempotent));
        }
        if self.read_only {
            annotations.insert("readOnlyHint".into(), json!(true));
        }
        if let Some(destructive) = self.destructive {
            annotations.insert("destructiveHint".into(), json!(destructive));
        }
        if let Some(open_world) = self.open_world {
            annotations.insert("openWorldHint".into(), json!(open_world));
        }
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": (self.input_schema)(),
            "outputSchema": (self.output_schema)(),
            "annotations": annotations,
        })
    }
}

/// The `tools/list` entries of `tools`.
pub fn catalogue<A: ToolApp>(tools: &[Tool<A>]) -> Vec<Value> {
    tools.iter().map(Tool::entry).collect()
}

/// Run the one of `tools` called `name`, now or formerly; `None` if none is.
pub async fn dispatch<A: ToolApp>(
    tools: Vec<Tool<A>>,
    app: &A,
    who: Actor<'_>,
    name: &str,
    arguments: &Value,
) -> Option<ToolOutcome> {
    let tool = tools
        .into_iter()
        .find(|t| t.name == name || t.old_name == Some(name))?;
    let reply = match (tool.start)(app, who, arguments) {
        Ok(reply) => reply,
        Err(refusal) => return Some(ToolOutcome::Error(refusal)),
    };
    Some(match reply.await {
        Ok(outcome) => outcome,
        Err(error) => {
            log_failure(tool.name, who, &error);
            ToolOutcome::Error(error.to_string())
        }
    })
}

/// The counterpart of the `graphql_error` line the GraphQL extension writes.
/// Only a tool that carries on after a failure needs to call it.
pub fn log_failure(tool: &str, who: Actor<'_>, error: &anyhow::Error) {
    let code = error
        .downcast_ref::<ApiError>()
        .map_or(ErrorCode::Internal, |e| e.code);
    tracing::warn!(
        log_type = "mcp_tool_error",
        tool,
        caller_id = who.require_user().map(|u| u.id).unwrap_or_default(),
        error = %error,
        code = code.as_str(),
        "mcp tool error",
    );
}

// ── Results ─────────────────────────────────────────────────────────────────

/// The schema of a result that is one value under `key`.
pub fn wrap(key: &str, value: Value) -> Value {
    json!({ "type": "object", "properties": { key: value }, "required": [key] })
}

/// The schema of [`listing`]'s result.
pub fn listing_schema(key: &str, item: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            key: { "type": "array", "items": item },
            "hasNextPage": { "type": "boolean" },
            "endCursor": { "type": ["string", "null"] },
        },
        "required": [key, "hasNextPage"],
    })
}

/// A page's rows, and what a caller needs to ask for the next page.
pub fn split_page<T>(page: Page<T>) -> (Vec<T>, PageEnd) {
    let end = PageEnd {
        has_next_page: page.has_next_page,
        end_cursor: page.rows.last().map(|(cursor, _)| cursor.clone()),
    };
    (page.rows.into_iter().map(|(_, row)| row).collect(), end)
}

pub struct PageEnd {
    has_next_page: bool,
    end_cursor: Option<String>,
}

/// A page's result: `rows` under `key`, and where it ends.
pub fn listing(key: &str, rows: impl serde::Serialize, end: PageEnd) -> Value {
    json!({ key: rows, "hasNextPage": end.has_next_page, "endCursor": end.end_cursor })
}
