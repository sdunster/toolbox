//! What a household spent.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::Actor;
use crate::db;
use crate::household::service::spending::{self, SpendingFilter, SummaryInput};
use crate::household::summary::{Basis, GroupBy, REPORT_CURRENCY};
use crate::mcp::args::{Choice, OrDefault, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "get_household_spending_summary",
            "Get a spending summary",
            "What a HOUSEHOLD instance spent from `from` to `to` (at most two years), in AUD \
             cents, grouped by `groupBy`. Only kind SPEND, net of REFUND, is spending: transfers \
             never count, and income, fees, interest, tax and investments are totalled in \
             `kinds`, beside the spending. A split counts as its parts; a linked refund takes \
             its purchase's category; other currencies convert at the posted date's rate. A \
             payment with a `spread` is counted over the days it covers, pro rata by day - only \
             the days inside the period, even when it was paid before or after it - so a year's \
             insurance is a twelfth a month, not a spike; `basis: \"PAID\"` counts every payment \
             on the day it was made instead. `baselineSpendCents` leaves out spending that \
             belongs to an event (a trip, a build); `businessSpendCents` is the sole trader's \
             and is in no group. ALWAYS tell the user what the totals do not yet rest on: \
             `unclassified` (transactions with no kind, counted nowhere), \
             `uncategorisedSpendCents`, `unconverted` and `needsReviewCount` - and, when they \
             are not zero, what spreading moved across the period's edges: \
             `spreadFromEarlierCents`, `spreadFromLaterCents` and `spreadOutCents`, and \
             `provisionalSpendCents` (spending entered from receipts that no bank export has \
             shown yet). Filters narrow the spending; `accountId` narrows everything. Any member \
             can read.",
            summary,
        )
        .returns(|| wrap("summary", schema())),
    ]
}

choices! {
    GroupBy {
        Category => "CATEGORY",
        CategoryGroup => "CATEGORY_GROUP",
        Merchant => "MERCHANT",
        Beneficiary => "BENEFICIARY",
        Account => "ACCOUNT",
        Month => "MONTH",
        Event => "EVENT",
    }
    Basis { Spread => "SPREAD", Paid => "PAID" }
}

tool_args! {
    struct Summary, missing: ["instanceId", "from", "to"] {
        instance_id: String,
        from: String = "YYYY-MM-DD.",
        to: String = "YYYY-MM-DD.",
        group_by: Option<GroupBy> = "CATEGORY_GROUP is the first half of a category id (food); \
            BENEFICIARY is who it was for; MONTH lists months oldest first, everything else \
            largest first." => { "default": "CATEGORY" },
        account_id: Option<String>,
        category: Option<String> = "A category id (food.groceries) or a group (food).",
        merchant_id: Option<String>,
        beneficiary_person_id: Option<String>,
        event_id: Option<String> = "An id from list_household_events.",
        basis: OrDefault<Basis> = "SPREAD counts a payment that has a spread over the days it \
            covers. PAID counts every payment on the day it was made, as the bank shows it - use \
            it when the user asks what actually went out.",
    }
}

async fn summary(app: &impl ToolApp, who: Actor<'_>, args: Summary) -> Result<Value> {
    let input = SummaryInput {
        from: args.from,
        to: args.to,
        group_by: args.group_by.unwrap_or(GroupBy::Category),
        filter: SpendingFilter {
            account_id: args.account_id,
            category: args.category,
            merchant_id: args.merchant_id,
            beneficiary_person_id: args.beneficiary_person_id,
            event_id: args.event_id,
        },
        basis: args.basis.0,
    };
    let summary = spending::summary(app, who, &args.instance_id, &input).await?;
    let t = &summary.totals;
    let groups = t.groups.iter().zip(&summary.labels).map(|(g, label)| {
        json!({
            "key": g.key,
            "label": label,
            "spendCents": g.spend_cents,
            "baselineSpendCents": g.baseline_spend_cents,
            "count": g.count,
        })
    });
    let kinds = t.kinds.iter().map(|k| {
        json!({
            "kind": k.kind.name(),
            "moneyInCents": k.money_in_cents,
            "moneyOutCents": k.money_out_cents,
            "count": k.count,
        })
    });
    let unconverted = t.unconverted.iter().map(
        |u| json!({ "currency": u.currency, "count": u.count, "amountCents": u.amount_cents }),
    );
    Ok(json!({ "summary": {
        "from": summary.from,
        "to": summary.to,
        "currency": REPORT_CURRENCY,
        "spendCents": t.spend_cents,
        "baselineSpendCents": t.baseline_spend_cents,
        "businessSpendCents": t.business_spend_cents,
        "uncategorisedSpendCents": t.uncategorised_spend_cents,
        "groups": groups.collect::<Vec<_>>(),
        "kinds": kinds.collect::<Vec<_>>(),
        "unclassified": {
            "count": t.unclassified.count,
            "moneyInCents": t.unclassified.money_in_cents,
            "moneyOutCents": t.unclassified.money_out_cents,
        },
        "unconverted": unconverted.collect::<Vec<_>>(),
        "needsReviewCount": t.needs_review_count,
        "basis": summary.basis.name(),
        "spreadFromEarlierCents": t.spread_from_earlier_cents,
        "spreadFromLaterCents": t.spread_from_later_cents,
        "spreadOutCents": t.spread_out_cents,
        "provisionalSpendCents": t.provisional_spend_cents,
        "provisionalCount": t.provisional_count,
    } }))
}

fn schema() -> Value {
    json!({ "type": "object", "properties": {
        "from": { "type": "string" },
        "to": { "type": "string" },
        "currency": { "type": "string" },
        "spendCents": { "type": "integer", "description": "Net of refunds." },
        "baselineSpendCents": { "type": "integer" },
        "businessSpendCents": { "type": "integer" },
        "uncategorisedSpendCents": { "type": "integer" },
        "groups": { "type": "array", "items": { "type": "object", "properties": {
            "key": { "type": ["string", "null"], "description": "null: no value for \
                the grouping (uncategorised, no merchant, the household, no event)." },
            "label": { "type": "string" },
            "spendCents": { "type": "integer" },
            "baselineSpendCents": { "type": "integer" },
            "count": { "type": "integer" },
        } } },
        "kinds": { "type": "array", "items": { "type": "object", "properties": {
            "kind": { "type": "string", "enum": db::TxnKind::names() },
            "moneyInCents": { "type": "integer" },
            "moneyOutCents": { "type": "integer" },
            "count": { "type": "integer" },
        } } },
        "unclassified": { "type": "object", "properties": {
            "count": { "type": "integer" },
            "moneyInCents": { "type": "integer" },
            "moneyOutCents": { "type": "integer" },
        } },
        "unconverted": { "type": "array", "items": { "type": "object", "properties": {
            "currency": { "type": "string" },
            "count": { "type": "integer" },
            "amountCents": { "type": "integer" },
        } } },
        "needsReviewCount": { "type": "integer" },
        "basis": { "type": "string", "enum": Basis::names() },
        "spreadFromEarlierCents": { "type": "integer", "description": "The part of \
            spendCents from payments made before the period, spread into it." },
        "spreadFromLaterCents": { "type": "integer", "description": "The part of \
            spendCents from payments made after the period, spread back into it \
            (bills in arrears): a recent month is short until its bill is paid." },
        "spreadOutCents": { "type": "integer", "description": "Spending paid in the \
            period that its spread counts outside it, so is not in spendCents." },
        "provisionalSpendCents": { "type": "integer", "description": "The part of \
            spendCents from provisional transactions: entered from a receipt, not \
            yet seen in a bank export. One whose bank transaction has since been \
            imported without the two being matched is counted twice." },
        "provisionalCount": { "type": "integer" },
    } })
}
