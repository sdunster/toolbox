//! MCP tools for household instances (a family's personal finances — see
//! CLAUDE.md's "Household" entry). **None of them sends email**, and only a real
//! member of a **household** instance can use them: a superuser without a
//! membership sees nothing, and another kind of instance is refused.
//!
//!   - [`receipts`], [`provisional`], [`purchase`] and [`portfolio`] call
//!     `household::service` directly (see [`super::typed`]). What the arguments
//!     and results have in common is in [`inputs`] and [`views`].
//!   - [`core`] — people, accounts, imports, enrichment, links and the rest —
//!     still runs GraphQL documents (see [`super::tool`]).

pub mod core;
mod inputs;
pub mod portfolio;
pub mod provisional;
pub mod purchase;
pub mod receipts;
mod views;

use super::typed::{Tool, ToolApp};

/// The tools that call a service themselves. In `tools/list` they follow
/// [`core`]'s.
pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    let mut tools = receipts::tools();
    tools.extend(provisional::tools());
    tools.extend(purchase::tools());
    tools.extend(portfolio::tools());
    tools
}
