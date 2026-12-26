//! MCP tools for household instances (a family's personal finances — see
//! CLAUDE.md's "Household" entry). **None of them sends email**, and only a real
//! member of a **household** instance can use them: a superuser without a
//! membership sees nothing, and another kind of instance is refused.
//!
//! There is a module for each topic, named like the one of
//! `household::service` it calls. What the arguments and results have in common
//! is in [`inputs`] and [`views`].
//!
//! A tool that changes a record merges: it reads the row, puts the arguments
//! given over it (an empty string clears an optional field) and writes the full
//! replace the service takes. `update_household_rule` is the exception: it
//! takes the rule whole.

mod accounts;
mod balances;
mod conflicts;
mod enrichment;
mod events;
mod fx;
mod imports;
mod inputs;
mod links;
mod merchants;
mod people;
mod portfolio;
mod provisional;
mod purchase;
mod receipts;
mod review;
mod rules;
mod spending;
mod transactions;
mod views;

use super::typed::{Tool, ToolApp};

/// Where `tools/list` has a tool whose module isn't enough to say so.
const ORDER: &[&str] = &[
    "list_household_people",
    "create_household_person",
    "update_household_person",
    "list_household_accounts",
    "create_household_account",
    "update_household_account",
    "import_fx_rates",
    "get_fx_rate",
    "list_fx_rates",
    "import_household_statement",
    "list_household_imports",
    "list_household_transactions",
    "list_household_conflicts",
    "resolve_household_conflict",
    "list_household_categories",
    "list_household_merchants",
    "create_household_merchant",
    "update_household_merchant",
    "list_household_events",
    "create_household_event",
    "update_household_event",
    "list_household_needs_review",
    "list_household_follow_ups",
    "get_household_transactions",
    "flag_household_follow_up",
    "clear_household_follow_up",
    "propose_household_enrichment",
    "confirm_household_enrichment",
    "get_household_enrichment_history",
    "suggest_household_transfers",
    "link_household_transfer",
    "link_household_transfers",
    "link_household_refund",
    "unlink_household_transaction",
    "split_household_transaction",
    "link_household_finance_record",
    "set_household_aud_amounts",
    "list_household_rules",
    "preview_household_rule",
    "create_household_rule",
    "update_household_rule",
    "apply_household_rules",
    "record_household_balance",
    "list_household_balance_checks",
    "remove_household_balance_check",
    "get_household_spending_summary",
    "get_household_issue_counts",
    "get_household_coverage",
    "get_household_import_checklist",
];

/// The tools, those of [`ORDER`] first. A new one needn't be there: it is
/// listed after them, with its module's.
pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    let mut tools: Vec<Tool<A>> = [
        people::tools(),
        accounts::tools(),
        fx::tools(),
        imports::tools(),
        conflicts::tools(),
        transactions::tools(),
        enrichment::tools(),
        merchants::tools(),
        events::tools(),
        review::tools(),
        links::tools(),
        rules::tools(),
        balances::tools(),
        spending::tools(),
        receipts::tools(),
        provisional::tools(),
        purchase::tools(),
        portfolio::tools(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let place = |t: &Tool<A>| ORDER.iter().position(|name| *name == t.name());
    tools.sort_by_cached_key(|t| place(t).unwrap_or(ORDER.len()));
    tools
}
