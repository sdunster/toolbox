//! "Transactions like this mean that": values set by code.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::service::rules::{self, RuleInput, RuleMatchInput};
use crate::mcp::args::{Choice, Flat, Id, object_schema, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::inputs::Enrichment;
use super::views::{Show, transactions, txn_schema};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_household_rules",
            "List rules",
            "The rules of a HOUSEHOLD instance, in the order they run: each says that \
             transactions matching `match` get the enrichment values in `set`. Rules are applied \
             by code to new imports, and to existing transactions by apply_household_rules. Any \
             member can read.",
            list,
        )
        .returns(|| wrap("rules", json!({ "type": "array", "items": schema() }))),
        Tool::read(
            "preview_household_rule",
            "Preview a rule's matches",
            "What a rule's `match` would catch among the transactions already imported: `total`, \
             and the newest `limit` of them. Call it before create_household_rule and show the \
             user what the rule would catch - a match that is too loose mislabels transactions. \
             Changes nothing.",
            preview,
        )
        .returns(|| {
            wrap(
                "matches",
                json!({ "type": "object", "properties": {
                    "total": { "type": "integer" },
                    "transactions": { "type": "array", "items": txn_schema() },
                } }),
            )
        }),
        Tool::write(
            "create_household_rule",
            "Add a rule",
            "Add a rule to a HOUSEHOLD instance: transactions matching `match` get the values in \
             `set`, recorded as coming from the rule. A rule is the USER'S standing decision - \
             add one only when the user asks for it or agrees to it, after \
             preview_household_rule. Rule values replace an AI proposal and keep the transaction \
             out of the review queue, but never replace anything the user set or confirmed. \
             Creating a rule changes no existing transaction: apply_household_rules does that, \
             and new imports pick it up by themselves. Any member. Sends no email.",
            create,
        )
        .returns(|| wrap("rule", schema()))
        .idempotence_unstated(),
        Tool::write(
            "update_household_rule",
            "Replace a rule",
            "Replace a household rule, whole: give every part, not just what changes \
             (list_household_rules has the current values). There is no delete - `disabled: \
             true` switches a rule off. Values the rule already set on transactions stay as they \
             are. Only with the user's agreement. Any member. Sends no email.",
            update,
        )
        .returns(|| wrap("rule", schema()))
        .idempotent(true),
        Tool::write(
            "apply_household_rules",
            "Apply the rules",
            "Run the enabled rules over every transaction of a HOUSEHOLD instance. A rule's \
             value replaces an unconfirmed AI proposal, never anything the user set or \
             confirmed. Safe to repeat. One call changes at most 300 transactions: when `more` \
             is true, call it again. Any member. Sends no email.",
            apply,
        )
        .returns(|| {
            wrap(
                "applied",
                json!({ "type": "object", "properties": {
                    "checked": { "type": "integer" },
                    "changed": { "type": "integer" },
                    "more": { "type": "boolean" },
                } }),
            )
        })
        .idempotent(true),
    ]
}

const MATCH: &str = "Every condition given must hold. At least one of descriptionContains, \
    bankTxnType or bankCategory is required - an account or an amount alone is too broad.";
const PREVIEWED: i32 = 20;

tool_args! {
    struct List {
        instance_id: String,
    }

    struct Preview {
        instance_id: String,
        r#match: Match = MATCH,
        limit: Option<i32> => { "default": PREVIEWED, "minimum": 1, "maximum": 50 },
    }

    struct Create {
        instance_id: String,
        rule: Flat<Rule>,
    }

    struct Update {
        id: String,
        rule: Flat<Rule>,
    }

    struct Apply {
        instance_id: String,
    }

    struct Rule {
        name: String = "What the rule is, for people: \"Woolworths is groceries\".",
        settings: Flat<Settings>,
        r#match: Match = MATCH,
        set: Enrichment = "The enrichment values matching transactions get; at least one.",
    }

    struct Settings, reading: Typed {
        priority: Option<i32> = "Lower runs first; for each field the first matching rule wins, \
            so give a specific rule a lower number than the general one it overrides." => { "default": 100, "minimum": 0, "maximum": 10000 },
        disabled: bool = "Keep the rule but never apply it.",
    }

    /// A rule comes back with a `null` for each condition it doesn't have, and
    /// may be sent like that.
    struct Match, reading: Exact {
        description_contains: Option<String> = "Text the bank's description contains, ignoring \
            case and spacing; at least 3 characters. Pick the stable part (\"WOOLWORTHS\", not \
            the store number or date)." => { "type": ["string", "null"] },
        bank_txn_type: Option<String> = "The bank's own transaction type (a transaction's \
            bankTxnType), exactly, ignoring case." => { "type": ["string", "null"] },
        bank_category: Option<String> = "The bank's own category (a transaction's bankCategory), \
            exactly, ignoring case." => { "type": ["string", "null"] },
        account_id: Option<Id> = "Only this account." => { "type": ["string", "null"] },
        amount_min_cents: Option<i64> = "Inclusive lower bound on the signed amount (a purchase \
            is negative)." => { "type": ["integer", "null"] },
        amount_max_cents: Option<i64> => { "type": ["integer", "null"] },
    }
}

impl From<Match> for RuleMatchInput {
    fn from(m: Match) -> Self {
        Self {
            description_contains: m.description_contains,
            bank_txn_type: m.bank_txn_type,
            bank_category: m.bank_category,
            account_id: m.account_id.map(|id| id.0),
            amount_min_cents: m.amount_min_cents,
            amount_max_cents: m.amount_max_cents,
        }
    }
}

impl From<Rule> for RuleInput {
    fn from(r: Rule) -> Self {
        Self {
            name: r.name,
            priority: r.settings.0.priority,
            disabled: r.settings.0.disabled,
            matcher: r.r#match.into(),
            set: r.set.into(),
        }
    }
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let rules = rules::list(app, who, &args.instance_id).await?;
    let rules: Vec<_> = rules.iter().map(view).collect();
    Ok(json!({ "rules": rules }))
}

async fn preview(app: &impl ToolApp, who: Actor<'_>, args: Preview) -> Result<Value> {
    let limit = args.limit.unwrap_or(PREVIEWED);
    let matcher = args.r#match.into();
    let found = rules::matches(app, who, &args.instance_id, &matcher, limit).await?;
    Ok(json!({ "matches": {
        "total": found.total,
        "transactions": transactions(&found.txns, Show::Full),
    } }))
}

async fn create(app: &impl ToolApp, who: Writer<'_>, args: Create) -> Result<Value> {
    let rule = rules::create(app, who, &args.instance_id, &args.rule.0.into()).await?;
    Ok(json!({ "rule": view(&rule) }))
}

async fn update(app: &impl ToolApp, who: Writer<'_>, args: Update) -> Result<Value> {
    let rule = rules::update(app, who, &args.id, &args.rule.0.into()).await?;
    Ok(json!({ "rule": view(&rule) }))
}

async fn apply(app: &impl ToolApp, who: Writer<'_>, args: Apply) -> Result<Value> {
    let done = rules::apply(app, who, &args.instance_id).await?;
    Ok(json!({ "applied": {
        "checked": done.checked,
        "changed": done.changed,
        "more": done.more,
    } }))
}

fn view(rule: &db::HouseholdRule) -> Value {
    let (m, set) = (&rule.fields.matcher, &rule.fields.set);
    let months = match set.spread {
        Some(db::SpreadSpec::Months { months, backward }) => {
            Some(json!({ "months": months, "backward": backward }))
        }
        _ => None,
    };
    json!({
        "id": rule.id,
        "name": rule.fields.name,
        "priority": rule.fields.priority,
        "disabled": rule.fields.disabled,
        "match": {
            "descriptionContains": m.description_contains,
            "bankTxnType": m.bank_txn_type,
            "bankCategory": m.bank_category,
            "accountId": m.account_id,
            "amountMinCents": m.amount_min_cents,
            "amountMaxCents": m.amount_max_cents,
        },
        "set": {
            "kind": set.kind.map(Choice::name),
            "category": set.category,
            "merchantId": set.merchant_id,
            "tags": set.tags.as_deref().unwrap_or_default(),
            "beneficiaryPersonId": set.beneficiary_person_id,
            "essential": set.essential,
            "business": set.business,
            "eventId": set.event_id,
            "spreadMonths": months,
        },
        "createdAt": rule.created_at,
        "updatedAt": rule.updated_at,
    })
}

fn schema() -> Value {
    let mut matcher = object_schema::<Match>();
    matcher["description"] = json!(MATCH);
    let mut set = object_schema::<Enrichment>();
    if let Some(values) = set["properties"].as_object_mut() {
        // A rule's spread comes back under its own name: months, never dates.
        values.remove("spread");
        values.insert(
            "spreadMonths".into(),
            json!({ "type": ["object", "null"], "description": "The spread the rule gives each \
                matching transaction, in months from that transaction's date. To keep it when \
                replacing the rule, send it back as `set.spread`.", "properties": {
                    "months": { "type": "integer" },
                    "backward": { "type": "boolean" },
                } }),
        );
    }
    json!({ "type": "object", "properties": {
        "id": { "type": "string" },
        "name": { "type": "string" },
        "priority": { "type": "integer" },
        "disabled": { "type": "boolean" },
        "match": matcher,
        "set": set,
        "createdAt": { "type": "integer" },
        "updatedAt": { "type": "integer" },
    } })
}
