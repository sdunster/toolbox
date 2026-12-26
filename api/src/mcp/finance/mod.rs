//! MCP tools for finance instances: clients, projects, billable items,
//! invoices and expenses.
//!
//! Each tool calls `finance::service` directly (see [`super::typed`]), as the
//! connection's own user, so what it may do is what the service allows: only a
//! real member of a **finance** instance can use one, a superuser without a
//! membership sees nothing (the same boundary as tickets), and a support
//! instance is refused by the service's own kind check. Nothing here knows
//! GraphQL (`crate::layering` checks).
//!
//! One module per topic, as in `finance::service`, each with its `tools()`:
//! what they are called and say, what they take
//! ([`tool_args!`](super::args)), what they return (a `Serialize` struct and
//! its schema per shape), and the function that runs them. [`linked`] has the
//! records that others point at. **A new tool** is an entry in its topic's
//! `tools()`, a struct of arguments and a function; `tests/mcp_finance_dynamodb_local.rs`
//! needs a line saying how to call it.
//!
//! **Only `send_invoice` and `send_credit_note` send email** (to the client,
//! with the PDF attached), and their descriptions say so. The other things to
//! be careful with are `finalize_invoice` and `issue_credit_note`: both are
//! strictly one-way (no void, no un-finalize, no deleting a credit note),
//! assign the next number in their sequence, and freeze what they print, so
//! their descriptions say so and they take an explicit date with no default.
//!
//! **Invoicing without the pool:** `create_invoice` and `add_invoice_items`
//! take `newItems` — lines entered directly on the draft, validated exactly as
//! `create_billable_item` would and created already on it in the same
//! transaction — so an agent can cut an invoice in one call without first
//! recording each line as an UNBILLED item. `itemIds` (existing unbilled items)
//! still works, alone or alongside.
//!
//! **Importing existing invoices** needs nothing extra: billable-item dates,
//! `issueDate` and `paidDate` all accept any past date, and `finalize_invoice`
//! takes an optional owner-only `number` — any number not already used in the
//! instance — so an imported invoice keeps its original number and date in the
//! same irreversible call. `issue_credit_note` takes one the same way.
//!
//! **Brands** (`list_brands`): an instance can issue under more than one name
//! (see CLAUDE.md's "Brands" entry). A project's `brandId` picks the name its
//! invoices print; an expense has its own. Every list and report takes an
//! optional `brandId` filter, `"default"` meaning the default brand. Adding or
//! changing a brand (`settings::add_brand`/`update_brand`) is owner-level
//! instance settings and deliberately not a tool.
//!
//! **Deliberately not exposed:** the finance settings, the next invoice and
//! credit-note numbers and the number format (owner-level instance settings —
//! change them in the web app; `finalize_invoice`'s and `issue_credit_note`'s
//! `number` cover what an import needs), and the raw invoice snapshot.
//!
//! Money is integers: `unitPriceCents` is GST-exclusive cents, and a quantity is
//! a decimal **string** with at most 2 decimal places (`"1.5"`) that only the
//! service parses — a JSON number is accepted and converted, never computed with.

mod clients;
mod credit_notes;
mod expenses;
mod invoices;
mod items;
mod linked;
mod payments;
mod projects;
mod reports;

use super::args::tool_args;
use super::typed::{Tool, ToolApp};

/// Every finance tool, in the order `tools/list` gives them.
pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    let mut tools = clients::tools();
    tools.extend(projects::tools());
    tools.extend(items::tools());
    tools.extend(expenses::tools());
    tools.extend(invoices::tools());
    tools.push(reports::tax_workbook_tool());
    tools.extend(payments::tools());
    tools.extend(credit_notes::tools());
    tools.push(expenses::rebill_tool());
    tools.extend(reports::tools());
    tools
}

/// A list's or report's `brandId`.
const BRAND_FILTER: &str = "Only this brand's (an id from list_brands; \
     \"default\" for the default brand).";

tool_args! {
    struct ById {
        id: String,
    }

    struct ByInvoice {
        invoice_id: String,
    }

    struct ByCreditNote {
        credit_note_id: String,
    }
}

/// The schema of a presigned link.
fn url_schema() -> serde_json::Value {
    super::typed::wrap("url", serde_json::json!({ "type": "string" }))
}

/// The schema of what a deletion answers.
fn deleted_schema() -> serde_json::Value {
    super::typed::wrap("deletedId", serde_json::json!({ "type": "string" }))
}
