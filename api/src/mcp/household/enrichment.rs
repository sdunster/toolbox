//! What a transaction means: the categories to choose from, proposing and
//! confirming it, and how it came to say what it does.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::category::{self, Category};
use crate::household::enrich;
use crate::household::service::enrichment::{self, Confirmation, Enriched, Proposal};
use crate::mcp::args::{Arg, Choice, Every, Flat, Id, OrOne, choices, tool_args, wrong_type};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::inputs::{Enrichment, VERBOSE};
use super::views::{self, Show, Spread, enriched_schema, field_names};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    let results = || {
        wrap(
            "results",
            json!({ "type": "array", "items": enriched_schema() }),
        )
    };
    vec![
        Tool::read(
            "list_household_categories",
            "List categories",
            "The household category list (id, group, label): fixed, the same for every \
             household. A transaction's `category` is one of these ids. A category says what \
             money was for; whether it counts as spending is its `kind`. The whole list is long: \
             pass `query` (words, any order, matched case-insensitively against id, group and \
             label) to get only the categories you are choosing between.",
            categories,
        )
        .returns(|| {
            wrap(
                "categories",
                json!({ "type": "array", "items": { "type": "object", "properties": {
                    "id": { "type": "string" },
                    "group": { "type": "string" },
                    "label": { "type": "string" },
                } } }),
            )
        }),
        Tool::write(
            "propose_household_enrichment",
            "Propose enrichment",
            "Propose what up to 50 transactions of a HOUSEHOLD instance mean: kind, category, \
             merchant, tags, who it was for, essential, business, event, and a `spread` for a \
             payment that covers a long period (annual insurance, a multi-year licence). Give \
             only the fields you can judge, and an honest `confidence` (0-100) per transaction: \
             below 80 it stays in the review queue for the user. Proposals are recorded as \
             coming from an AI and are unconfirmed. A field the user set or confirmed, or that a \
             rule set, is NEVER overwritten - it comes back in `skipped`. The bank's own data \
             (amount, date, description) never changes. The whole batch is checked before \
             anything is written. Any member. Sends no email.",
            propose,
        )
        .returns(results)
        .idempotent(true),
        Tool::write(
            "confirm_household_enrichment",
            "Confirm enrichment",
            "Record the USER'S decision on up to 50 transactions - call it only with what the \
             user told you, never on your own judgement (use propose_household_enrichment for \
             that). For each transaction: the values given are set as the user's own; `clear` \
             removes fields; and every other field already set is marked confirmed - so an entry \
             with only `txnId` means \"what is there is right\", links and a split included. \
             Confirmed fields are locked against later proposals. `clear: [\"SPLITS\"]` removes \
             a split and `clear: [\"SPREAD\"]` a spread; a TRANSFER or REFUND link is removed \
             with unlink_household_transaction, not cleared here, and while linked a \
             transaction's kind can't be changed. Any member. Sends no email.",
            confirm,
        )
        .returns(results)
        .idempotent(true),
        Tool::read(
            "get_household_enrichment_history",
            "Get a transaction's enrichment history",
            "Every change to one household transaction's enrichment, newest first: who made it \
             (RULE, LLM or HUMAN), whether it was a proposal or a confirmation, which fields \
             changed and the values afterwards. Any member can read.",
            history,
        )
        .returns(|| {
            wrap(
                "history",
                json!({ "type": "array", "items": { "type": "object", "properties": {
                    "id": { "type": "string" },
                    "createdAt": { "type": "integer" },
                    "action": { "type": "string", "enum": ["PROPOSE", "CONFIRM", "FOLLOW_UP"] },
                    "source": { "type": "string", "enum": db::EnrichmentSource::names() },
                    "confidence": { "type": ["integer", "null"] },
                    "fields": { "type": "array", "items": {
                        "type": "string", "enum": enrich::Field::names(),
                    } },
                    "after": { "type": "object" },
                    "linksAfter": { "type": "object" },
                } } }),
            )
        }),
    ]
}

choices! {
    db::EnrichmentAction {
        Propose => "PROPOSE",
        Confirm => "CONFIRM",
        FollowUp => "FOLLOW_UP",
        Match => "MATCH",
        Unmatch => "UNMATCH",
        Edit => "EDIT",
    }
}

tool_args! {
    struct Categories {
        query: Option<String> = "Words that must each appear in a category's id, group or label, \
            e.g. \"garden\" or \"car fuel\".",
    }

    struct Propose, missing: ["instanceId", "proposals"] {
        instance_id: String,
        proposals: Every<Proposed> => { "minItems": 1, "maxItems": 50 },
        verbose: bool = VERBOSE,
    }

    struct Proposed, reading: Exact {
        txn_id: Id,
        values: Flat<Enrichment>,
        confidence: i32 => { "minimum": 0, "maximum": 100 },
    }

    struct Confirm, missing: ["instanceId", "confirmations"] {
        instance_id: String,
        confirmations: Every<Confirmed> => { "minItems": 1, "maxItems": 50 },
        verbose: bool = VERBOSE,
    }

    struct Confirmed, reading: Exact {
        txn_id: Id,
        values: Flat<Enrichment>,
        clear: Option<Cleared> = "Fields to remove the value of. SPLITS removes a \
            split, FINANCE a link to a finance record and AUD_AMOUNT an exact AUD amount; \
            TRANSFER and REFUND are refused (use unlink_household_transaction).",
    }

    struct History {
        txn_id: String,
    }
}

/// The fields a person clears, or one alone. A `null` is refused: to ignore it
/// would confirm what they may have meant to clear.
#[derive(Clone, Debug)]
struct Cleared(Vec<enrich::Field>);

impl Arg for Cleared {
    fn schema() -> Value {
        OrOne::<enrich::Field>::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        match OrOne::parse(path, value)? {
            Some(OrOne(fields)) => Ok(Some(Self(fields))),
            None => Err(wrong_type(path)),
        }
    }
}

/// The list is the same for everyone who is signed in, which a caller here is.
async fn categories(_: &impl ToolApp, who: Actor<'_>, args: Categories) -> Result<Value> {
    who.require_authenticated()?;
    let query = args.query.unwrap_or_default();
    let found: Vec<_> = matching(&query)
        .map(|c| json!({ "id": c.id, "group": c.group_label, "label": c.label }))
        .collect();
    Ok(json!({ "categories": found }))
}

/// The categories whose id, group and label together contain every word of
/// `query`, ignoring case.
fn matching(query: &str) -> impl Iterator<Item = &'static Category> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    category::CATEGORIES.iter().filter(move |c| {
        let text = format!("{} {} {}", c.id, c.group_label, c.label).to_lowercase();
        words.iter().all(|w| text.contains(w))
    })
}

async fn propose(app: &impl ToolApp, who: Writer<'_>, args: Propose) -> Result<Value> {
    let proposals = args.proposals.0.into_iter().map(|p| Proposal {
        txn_id: p.txn_id.0,
        values: p.values.0.into(),
        confidence: p.confidence,
    });
    let proposals: Vec<_> = proposals.collect();
    let done = enrichment::propose(app, who, &args.instance_id, &proposals).await?;
    Ok(results(&done, args.verbose))
}

async fn confirm(app: &impl ToolApp, who: Writer<'_>, args: Confirm) -> Result<Value> {
    let confirmations = args.confirmations.0.into_iter().map(|c| Confirmation {
        txn_id: c.txn_id.0,
        values: c.values.0.into(),
        clear: c.clear.map_or_else(Vec::new, |fields| fields.0),
    });
    let confirmations: Vec<_> = confirmations.collect();
    let done = enrichment::confirm(app, who, &args.instance_id, &confirmations).await?;
    Ok(results(&done, args.verbose))
}

fn results(done: &[Enriched], verbose: bool) -> Value {
    let show = Show::written(verbose);
    let results: Vec<_> = done.iter().map(|e| views::enriched(e, show)).collect();
    json!({ "results": results })
}

async fn history(app: &impl ToolApp, who: Actor<'_>, args: History) -> Result<Value> {
    let events = enrichment::history(app, who, &args.txn_id).await?;
    let events: Vec<_> = events.iter().map(change).collect();
    Ok(json!({ "history": events }))
}

fn change(e: &db::HouseholdEnrichmentEvent) -> Value {
    let fields = e.fields.iter();
    let fields: Vec<_> = fields.filter_map(|f| enrich::Field::parse(f)).collect();
    let after = &e.after;
    let splits = after.splits.iter().map(|part| {
        json!({
            "amountCents": part.amount_cents,
            "note": part.note,
            "category": part.values.category,
        })
    });
    json!({
        "id": e.id,
        "createdAt": e.created_at,
        "action": e.action.name(),
        "source": e.source.name(),
        "confidence": e.confidence,
        "fields": field_names(&fields),
        "after": {
            "kind": after.kind.map(Choice::name),
            "category": after.category,
            "merchantId": after.merchant_id,
            "tags": after.tags,
            "beneficiaryPersonId": after.beneficiary_person_id,
            "essential": after.essential,
            "business": after.business,
            "eventId": after.event_id,
            "spread": after.spread.as_ref().map(Spread::from),
        },
        "linksAfter": {
            "transferTxnId": after.transfer_txn_id,
            "refundOfTxnId": after.refund_of_txn_id,
            "refundedByTxnIds": after.refunded_by_txn_ids,
            "splits": splits.collect::<Vec<_>>(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::args::read_object;

    #[test]
    fn what_to_clear_is_a_list_or_one_and_never_null() {
        let read = |clear: Value| {
            let given = json!({ "txnId": "t", "clear": clear });
            let read = read_object::<Confirmed>("c", &given);
            read.map(|c| c.clear.map_or(0, |fields| fields.0.len()))
        };
        assert_eq!(read(json!(["KIND", "TAGS"])), Ok(2));
        assert_eq!(read(json!("KIND")), Ok(1));
        assert_eq!(
            read(json!(null)),
            Err("\"c.clear\" is the wrong type".into())
        );
    }

    #[test]
    fn categories_are_found_by_every_word() {
        let ids = |query| matching(query).map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids("").len(), category::CATEGORIES.len());
        let one = category::CATEGORIES[0];
        let shouted = format!("{} {}", one.label, one.group_label).to_uppercase();
        assert!(ids(&shouted).contains(&one.id));
        assert!(ids(&format!("{shouted} nonsense")).is_empty());
    }
}
