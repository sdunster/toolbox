//! Arguments the household tools share: the enrichment a transaction, a part of
//! one or a rule can be given, and `verbose`.

use serde_json::{Map, Value, json};

use crate::db;
use crate::household::service::enrichment::{EnrichmentInput, SpreadInput};
use crate::mcp::args::{Id, OrOne, object_schema, tool_args};

/// What `verbose` does on a tool that changes transactions.
pub const VERBOSE: &str = "Return each transaction in full. By default only its `id` comes back \
    (with applied/skipped/changed), which is what you want when working through many.";

tool_args! {
    /// The values an enrichment sets. A value that isn't understood is refused,
    /// never left out: the caller would take it as set.
    pub struct Enrichment, reading: Exact {
        kind: Option<db::TxnKind> = "What it is for reporting. SPEND: a purchase or bill. INCOME: \
            salary, dividends, business income. TRANSFER: money moving between accounts (a loan \
            repayment from the offset, a transfer to a partner's account) - never spending by \
            itself. REFUND: money back for an earlier purchase. FEE: a bank fee. INTEREST: \
            interest charged or earned. INVESTMENT: buying or selling shares/ETFs. TAX: a tax \
            payment or refund. NOTICE: a zero-amount line the bank uses for a message.",
        category: Option<String> = "An id from list_household_categories, e.g. food.groceries.",
        merchant_id: Option<Id> = "An id from list_household_merchants (create_household_merchant \
            adds one).",
        tags: Option<OrOne<String>> = "Free-form, lowercased; at most 10. Replaces the whole list.",
        beneficiary_person_id: Option<Id> = "Who it was for, from list_household_people; leave \
            out when it was for the household.",
        essential: Option<bool> = "Essential (true) or discretionary (false) spending.",
        business: Option<bool> = "For the sole-trader business rather than the household.",
        event_id: Option<Id> = "The one-off it belongs to (a trip, a build), so it can be left \
            out of baseline spending: an id from list_household_events (create_household_event \
            adds one).",
        spread: Option<Spread> = "The days one payment covers, when that is more than the day it \
            was paid: a year's insurance or registration, a two-year licence, a yearly \
            subscription, a quarterly bill. Spending reports then count it over those days, pro \
            rata by day, instead of as one spike. Give EITHER `months` - counted from the \
            transaction's posted date, forward by default (12 months paid on 14 March cover 14 \
            March to 13 March), or back to it with `backward: true` for a bill paid in arrears (a \
            quarter's electricity) - OR `from` and `to` (both inclusive) when you know the actual \
            period, e.g. from the policy or the invoice. Stored as dates. At most three years. \
            Only SPEND and REFUND are spread; not allowed on a linked transfer. On a rule, \
            `months` only. Don't spread an ordinary monthly bill.",
    }

    pub struct Spread, reading: Exact {
        months: Option<i32> => { "minimum": 1, "maximum": 36 },
        backward: Option<bool> = "With `months`: they end on the posted date." => { "default": false },
        from: Option<String> = "YYYY-MM-DD.",
        to: Option<String> = "YYYY-MM-DD.",
    }
}

impl From<Enrichment> for EnrichmentInput {
    fn from(e: Enrichment) -> Self {
        Self {
            kind: e.kind,
            category: e.category,
            merchant_id: e.merchant_id.map(|id| id.0),
            tags: e.tags.map(|tags| tags.0),
            beneficiary_person_id: e.beneficiary_person_id.map(|id| id.0),
            essential: e.essential,
            business: e.business,
            event_id: e.event_id.map(|id| id.0),
            spread: e.spread.map(|s| SpreadInput {
                from: s.from,
                to: s.to,
                months: s.months,
                backward: s.backward,
            }),
        }
    }
}

/// `verbose` in the schema of a tool in [`super::core`].
pub fn verbose_prop() -> Value {
    json!({ "type": "boolean", "default": false, "description": VERBOSE })
}

/// An [`Enrichment`] and its transaction, in the schema of a tool in
/// [`super::core`].
pub fn enrichment_props() -> Map<String, Value> {
    let mut schema = object_schema::<Enrichment>();
    let mut props = std::mem::take(&mut schema["properties"]);
    props["txnId"] = json!({ "type": "string" });
    match props {
        Value::Object(props) => props,
        _ => Map::new(),
    }
}
