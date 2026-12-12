//! MCP tools for a household's investments: holdings, their history, prices
//! and the tax-year export. Each runs one fixed GraphQL document as the
//! caller (see `mcp::tool`); none sends email.
//!
//! A write answers with a holding's summary (units, figures, problems) and
//! its entries' ids, not its whole history — `get_household_holding` is for
//! that, or `verbose: true`.

use serde_json::{Value, json};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

use super::finance::{rename, string_arg, wrap};
use super::tool::{ToolContext, ToolOutcome, missing_argument};

const FIGURES: &str = "costBaseCents investedCents boughtCents marketValueCents unrealisedCents \
    unrealisedTaxableCents realisedCents incomeCents totalReturnCents totalReturnBps";

const GAIN_FIELDS: &str = "holdingId eventId kind personId date acquired units ownerCount \
    proceedsCents costBaseCents gainCents treatment";

fn summary_fields() -> String {
    format!(
        "id symbol name currency ownerPersonIds accountId units unitPrice priceDate \
         figures {{ {FIGURES} }} annualisedReturnBps problems"
    )
}

fn full_fields() -> String {
    format!(
        "{} notes parcels {{ buyEventId bought units costBaseCents investedCents \
         owners {{ personId acquired costBaseCents heldTwelveMonths }} }} \
         gains {{ {GAIN_FIELDS} }} \
         events {{ id kind date units unitPrice amountCents feesCents \
         parcels {{ buyEventId units }} newUnits oldUnits personIds frankedCents \
         frankingCreditCents taxWithheldCents fxRate note }}",
        summary_fields()
    )
}

/// What a write answers with: the summary and the entries' ids.
fn written_fields(arguments: &Value) -> String {
    if arguments.get("verbose").and_then(Value::as_bool) == Some(true) {
        full_fields()
    } else {
        format!("{} events {{ id kind date }}", summary_fields())
    }
}

const FIGURES_HELP: &str = "`figures` are AUD cents for the WHOLE holding: costBaseCents is the \
    tax cost base of what is held now; investedCents what was really paid for it (they differ \
    after a residency reset or a cost base adjustment); marketValueCents and everything built on \
    it is null until a price is recorded (set_household_prices); totalReturnBps is the total \
    return (unrealised + realised + dividends) as basis points of everything ever paid \
    (1234 = 12.34%); annualisedReturnBps is money-weighted per year, null in the first year. \
    `problems` says what makes the figures doubtful: pass them on to the user.";

fn holding_props() -> Value {
    json!({
        "symbol": { "type": "string", "description": "e.g. `VAS.AX`, `AAPL`. Stored uppercase; \
            use the same one for everybody's holding of it." },
        "name": { "type": "string" },
        "currency": { "type": "string", "description": "ISO code it trades in. Default AUD." },
        "ownerPersonIds": { "type": "array", "items": { "type": "string" }, "minItems": 1,
            "description": "From list_household_people: one person, or two or more who own it \
                JOINTLY in equal shares." },
        "accountId": { "type": "string", "description": "The household brokerage account it is \
            held in. Optional." },
        "notes": { "type": "string" },
    })
}

fn event_props() -> serde_json::Map<String, Value> {
    let props = json!({
        "kind": { "type": "string", "enum": ["BUY", "SELL", "SPLIT", "BECAME_RESIDENT",
            "CEASED_RESIDENT", "RETURN_OF_CAPITAL", "COST_BASE_ADJUSTMENT", "DIVIDEND"],
            "description": "BUY also covers shares from a dividend reinvestment (record the \
                DIVIDEND too) and vested employee shares (at market value on the vesting day). \
                BECAME_RESIDENT: the owner became an Australian tax resident, so cost base and \
                acquisition date reset to market value that day. CEASED_RESIDENT: a deemed sale \
                at market value that day, unless the owner chose to disregard that gain (then \
                don't record it, and tell the user to ask their accountant). \
                COST_BASE_ADJUSTMENT: the AMIT amount on a fund's annual tax statement." },
        "date": { "type": "string", "description": "YYYY-MM-DD. For a trade the CONTRACT date, \
            not settlement." },
        "units": { "type": "string", "description": "BUY/SELL: how many, as a decimal string. \
            SPLIT: optional, the whole holding afterwards if rounding changed it." },
        "unitPrice": { "type": "string", "description": "BUY/SELL: this or amountCents. \
            Residency changes (required): market value of one unit that day." },
        "amountCents": { "type": "integer", "description": "In the holding's currency. BUY/SELL: \
            total before fees. RETURN_OF_CAPITAL: cash paid. COST_BASE_ADJUSTMENT: signed, \
            negative lowers it. DIVIDEND: before tax withheld, franking credits not included." },
        "feesCents": { "type": "integer", "description": "BUY/SELL: brokerage, GST included." },
        "parcels": { "type": "array", "description": "SELL: which purchases were sold, adding up \
            to `units`. Left out, the oldest are sold first.",
            "items": { "type": "object", "properties": {
                "buyEventId": { "type": "string" },
                "units": { "type": "string" },
            }, "required": ["buyEventId", "units"] } },
        "newUnits": { "type": "integer", "description": "SPLIT: 4 for a 4-for-1." },
        "oldUnits": { "type": "integer", "description": "SPLIT: 1 for a 4-for-1." },
        "personIds": { "type": "array", "items": { "type": "string" }, "description": "Residency \
            changes on a joint holding: whose it was. Left out, every owner's." },
        "frankedCents": { "type": "integer", "description": "DIVIDEND: the franked part of \
            amountCents." },
        "frankingCreditCents": { "type": "integer", "description": "DIVIDEND." },
        "taxWithheldCents": { "type": "integer", "description": "DIVIDEND: e.g. US withholding \
            tax, part of amountCents." },
        "fxRate": { "type": "string", "description": "Units of the holding's currency per 1 AUD \
            that day. Left out, the loaded RBA rate is used (USD only); needed for other \
            currencies and for days before the first rate loaded." },
        "note": { "type": "string", "description": "At most 300 characters." },
    });
    match props {
        Value::Object(m) => m,
        _ => Default::default(),
    }
}

fn verbose() -> Value {
    json!({ "type": "boolean", "default": false, "description": "Return each holding's whole \
        history, parcels and gains, not just its summary." })
}

pub fn catalogue() -> Vec<Value> {
    let instance = json!({ "type": "string" });
    let holding = json!({ "type": "object" });
    let holdings = json!({ "type": "array", "items": { "type": "object" } });
    let person = json!({ "type": "string", "description": "Only holdings this person owns or \
        part-owns." });
    let year = json!({ "type": "integer", "description": "The calendar year it STARTS in: 2025 \
        is 1 July 2025 - 30 June 2026." });
    let mut new_event = event_props();
    new_event.insert("holdingId".into(), json!({ "type": "string" }));
    let mut changed_event = event_props();
    for name in ["instanceId", "holdingId", "eventId"] {
        changed_event.insert(name.into(), json!({ "type": "string" }));
    }
    changed_event.insert("verbose".into(), verbose());
    let with = |props: Value, more: Value| -> Value {
        let (Value::Object(mut a), Value::Object(b)) = (props, more) else {
            return Value::Null;
        };
        a.extend(b);
        Value::Object(a)
    };
    let read = |title: &str| json!({ "title": title, "readOnlyHint": true });
    vec![
        json!({
            "name": "list_household_portfolio",
            "title": "List a household's investments",
            "description": format!("Shares and funds a HOUSEHOLD instance holds, with units, cost \
                base, value and return for each, totals per set of owners (`groups`: one person, \
                or several for joint holdings) and overall. {FIGURES_HELP} For one holding's \
                history and parcels use get_household_holding."),
            "inputSchema": { "type": "object", "properties": {
                "instanceId": instance, "personId": person,
            }, "required": ["instanceId"] },
            "outputSchema": wrap("portfolio", json!({ "type": "object" })),
            "annotations": read("List a household's investments"),
        }),
        json!({
            "name": "get_household_holding",
            "title": "Get one holding",
            "description": format!("One holding with its whole history (`events`, whose ids the \
                other tools take), the parcels still held with each owner's cost base and \
                acquisition date, and every gain so far. {FIGURES_HELP}"),
            "inputSchema": { "type": "object", "properties": {
                "holdingId": { "type": "string" },
            }, "required": ["holdingId"] },
            "outputSchema": wrap("holding", json!({ "type": ["object", "null"] })),
            "annotations": read("Get one holding"),
        }),
        json!({
            "name": "create_household_holding",
            "title": "Add a holding",
            "description": "Add a holding to a HOUSEHOLD instance: one security owned by one \
                person, or jointly. The same security owned by different people (or by one \
                person alone and also jointly) is a separate holding each. It starts empty: \
                record what was bought with add_household_holding_events. Ask the user who owns \
                it if they haven't said; owners can't change once there is a history. Any \
                member. Sends no email.",
            "inputSchema": { "type": "object",
                "properties": with(holding_props(), json!({ "instanceId": instance })),
                "required": ["instanceId", "symbol", "name", "ownerPersonIds"] },
            "outputSchema": wrap("holding", holding.clone()),
            "annotations": { "title": "Add a holding" },
        }),
        json!({
            "name": "update_household_holding",
            "title": "Change a holding's details",
            "description": "Replace a holding's details: every field is written, so pass the \
                ones that stay the same too (an omitted optional one is cleared). Use it for a \
                ticker change. Owners and currency are fixed once it has a history.",
            "inputSchema": { "type": "object",
                "properties": with(holding_props(), json!({ "holdingId": { "type": "string" } })),
                "required": ["holdingId", "symbol", "name", "ownerPersonIds"] },
            "outputSchema": wrap("holding", holding.clone()),
            "annotations": { "title": "Change a holding's details", "idempotentHint": true },
        }),
        json!({
            "name": "delete_household_holding",
            "title": "Delete an empty holding",
            "description": "Delete a holding that has no history, added by mistake. One that was \
                sold is kept: its gains are part of a tax year.",
            "inputSchema": { "type": "object", "properties": {
                "holdingId": { "type": "string" },
            }, "required": ["holdingId"] },
            "outputSchema": wrap("id", json!({ "type": "string" })),
            "annotations": { "title": "Delete an empty holding", "destructiveHint": true },
        }),
        json!({
            "name": "add_household_holding_events",
            "title": "Record trades and other events",
            "description": "Record what happened to a household's holdings: buys, sales, splits, \
                changes of tax residency, returns of capital, dividends. Up to 50 entries on any \
                of its holdings, ALL OR NOTHING; order doesn't matter, as each applies on its \
                date. A split or a residency change happens to EVERY holding it concerns: give \
                one entry per holding (for a residency change, every holding the person held \
                that day, each with its own market value, and the same date). Refused when the \
                history wouldn't add up (selling more than was held that day) or when an \
                identical entry exists, so a repeated call can't double anything. Use figures \
                from a contract note or statement, or the user's own; never estimate one. Any \
                member. Sends no email.",
            "inputSchema": { "type": "object", "properties": {
                "instanceId": instance,
                "events": { "type": "array", "minItems": 1, "maxItems": 50, "items": {
                    "type": "object", "properties": new_event,
                    "required": ["holdingId", "kind", "date"],
                } },
                "allowDuplicates": { "type": "boolean", "default": false, "description": "Only \
                    when there really were two identical trades that day." },
                "verbose": verbose(),
            }, "required": ["instanceId", "events"] },
            "outputSchema": wrap("holdings", holdings.clone()),
            "annotations": { "title": "Record trades and other events" },
        }),
        json!({
            "name": "update_household_holding_event",
            "title": "Correct an entry",
            "description": "Replace one entry in a holding's history (id from \
                get_household_holding). Pass the whole entry as it should be, not just what \
                changed. Every later figure is worked out again.",
            "inputSchema": { "type": "object", "properties": changed_event,
                "required": ["holdingId", "eventId", "kind", "date"] },
            "outputSchema": wrap("holding", holding.clone()),
            "annotations": { "title": "Correct an entry", "idempotentHint": true },
        }),
        json!({
            "name": "remove_household_holding_event",
            "title": "Remove an entry",
            "description": "Remove an entry recorded by mistake; it can't be brought back. To \
                fix one, use update_household_holding_event. Never use it to record a sale.",
            "inputSchema": { "type": "object", "properties": {
                "holdingId": { "type": "string" }, "eventId": { "type": "string" },
                "verbose": verbose(),
            }, "required": ["holdingId", "eventId"] },
            "outputSchema": wrap("holding", holding),
            "annotations": { "title": "Remove an entry", "destructiveHint": true },
        }),
        json!({
            "name": "set_household_prices",
            "title": "Record current prices",
            "description": "Record current prices for a household's holdings, by symbol (each \
                applies to everybody's holding of it). Toolbox fetches no prices itself. Give a \
                price you looked up or were told, in the holding's own currency, with the day \
                it is for. One older than the price already recorded is ignored.",
            "inputSchema": { "type": "object", "properties": {
                "instanceId": instance,
                "prices": { "type": "array", "minItems": 1, "items": { "type": "object",
                    "properties": {
                        "symbol": { "type": "string" },
                        "date": { "type": "string", "description": "YYYY-MM-DD" },
                        "unitPrice": { "type": "string" },
                    }, "required": ["symbol", "date", "unitPrice"] } },
                "verbose": verbose(),
            }, "required": ["instanceId", "prices"] },
            "outputSchema": wrap("holdings", holdings),
            "annotations": { "title": "Record current prices", "idempotentHint": true },
        }),
        json!({
            "name": "get_household_investment_tax_year",
            "title": "Capital gains and dividends for a tax year",
            "description": "One Australian financial year of a household's investments, per \
                person (a joint holding's figures are shared equally): gains before and after \
                losses and the 50% discount, net capital gain, losses carried forward, dividends \
                and franking credits, and every gain and dividend behind them, in AUD cents. \
                Only what is recorded in Toolbox: it knows no other gains or earlier losses. The \
                net figures are null from 2027-28, when indexation replaces the discount. It is \
                a guide for an accountant, not tax advice: say so, and pass on `problems`.",
            "inputSchema": { "type": "object", "properties": {
                "instanceId": instance, "financialYear": year, "personId": person,
            }, "required": ["instanceId", "financialYear"] },
            "outputSchema": wrap("taxYear", json!({ "type": "object" })),
            "annotations": read("Capital gains and dividends for a tax year"),
        }),
        json!({
            "name": "get_household_investment_workbook_url",
            "title": "Get the investment workbook for an accountant",
            "description": "A short-lived link to an .xlsx of one financial year of a \
                household's investments for an accountant: a summary per person, every capital \
                gain and dividend, the parcels held at 30 June with their cost bases, the \
                year's transactions, and notes. Give the link to the user. Sends no email.",
            "inputSchema": { "type": "object", "properties": {
                "instanceId": instance, "financialYear": year, "personId": person,
            }, "required": ["instanceId", "financialYear"] },
            "outputSchema": wrap("url", json!({ "type": "string" })),
            "annotations": read("Get the investment workbook for an accountant"),
        }),
    ]
}

/// The arguments named in `props`, as a GraphQL input object.
fn pick(
    arguments: &Value,
    props: impl IntoIterator<Item = String>,
) -> serde_json::Map<String, Value> {
    props
        .into_iter()
        .filter_map(|k| {
            let v = arguments.get(&k).filter(|v| !v.is_null())?.clone();
            Some((k, v))
        })
        .collect()
}

fn event_input(arguments: &Value) -> Value {
    Value::Object(pick(arguments, event_props().into_iter().map(|(k, _)| k)))
}

fn holding_input(arguments: &Value) -> Value {
    let props = match holding_props() {
        Value::Object(m) => m,
        _ => Default::default(),
    };
    Value::Object(pick(arguments, props.into_iter().map(|(k, _)| k)))
}

pub async fn dispatch<A>(
    ctx: &ToolContext<'_, A>,
    name: &str,
    arguments: &Value,
) -> Option<ToolOutcome>
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    macro_rules! need {
        ($name:literal) => {
            match string_arg(arguments, $name) {
                Some(v) => v,
                None => return Some(missing_argument($name)),
            }
        };
    }
    let written = written_fields(arguments);
    let person = string_arg(arguments, "personId");
    let year = arguments.get("financialYear").and_then(Value::as_i64);
    Some(match name {
        "list_household_portfolio" => {
            let doc = format!(
                "query McpPortfolio($i: ID!, $p: ID) {{ \
                 householdPortfolio(instanceId: $i, personId: $p) {{ \
                 holdings {{ {} }} groups {{ ownerPersonIds figures {{ {FIGURES} }} }} \
                 totals {{ {FIGURES} }} problems }} }}",
                summary_fields()
            );
            let vars = json!({ "i": need!("instanceId"), "p": person });
            rename(ctx.run(&doc, vars).await, "householdPortfolio", "portfolio")
        }
        "get_household_holding" => {
            let doc = format!(
                "query McpHolding($id: ID!) {{ householdHolding(id: $id) {{ {} }} }}",
                full_fields()
            );
            let vars = json!({ "id": need!("holdingId") });
            rename(ctx.run(&doc, vars).await, "householdHolding", "holding")
        }
        "create_household_holding" => {
            let doc = format!(
                "mutation McpCreateHolding($i: ID!, $input: HouseholdHoldingInput!) {{ \
                 createHouseholdHolding(instanceId: $i, input: $input) {{ {} }} }}",
                summary_fields()
            );
            let vars = json!({ "i": need!("instanceId"), "input": holding_input(arguments) });
            rename(
                ctx.run(&doc, vars).await,
                "createHouseholdHolding",
                "holding",
            )
        }
        "update_household_holding" => {
            let doc = format!(
                "mutation McpUpdateHolding($id: ID!, $input: HouseholdHoldingInput!) {{ \
                 updateHouseholdHolding(id: $id, input: $input) {{ {} }} }}",
                summary_fields()
            );
            let vars = json!({ "id": need!("holdingId"), "input": holding_input(arguments) });
            rename(
                ctx.run(&doc, vars).await,
                "updateHouseholdHolding",
                "holding",
            )
        }
        "delete_household_holding" => {
            let doc = "mutation McpDeleteHolding($id: ID!) { deleteHouseholdHolding(id: $id) }";
            let vars = json!({ "id": need!("holdingId") });
            rename(ctx.run(doc, vars).await, "deleteHouseholdHolding", "id")
        }
        "add_household_holding_events" => {
            let Some(events) = arguments.get("events").and_then(Value::as_array) else {
                return Some(missing_argument("events"));
            };
            let mut inputs = Vec::new();
            for e in events {
                let Some(id) = string_arg(e, "holdingId") else {
                    return Some(ToolOutcome::error("Every entry needs a holdingId"));
                };
                inputs.push(json!({ "holdingId": id, "event": event_input(e) }));
            }
            let doc = format!(
                "mutation McpAddHoldingEvents($i: ID!, \
                 $events: [HouseholdNewHoldingEventInput!]!, $dup: Boolean!) {{ \
                 addHouseholdHoldingEvents(instanceId: $i, events: $events, \
                 allowDuplicates: $dup) {{ {written} }} }}"
            );
            let dup = arguments.get("allowDuplicates").and_then(Value::as_bool);
            let vars = json!({
                "i": need!("instanceId"),
                "events": inputs,
                "dup": dup.unwrap_or(false),
            });
            rename(
                ctx.run(&doc, vars).await,
                "addHouseholdHoldingEvents",
                "holdings",
            )
        }
        "update_household_holding_event" => {
            let doc = format!(
                "mutation McpUpdateHoldingEvent($h: ID!, $e: ID!, \
                 $event: HouseholdHoldingEventInput!) {{ updateHouseholdHoldingEvent(\
                 holdingId: $h, eventId: $e, event: $event) {{ {written} }} }}"
            );
            let vars = json!({
                "h": need!("holdingId"),
                "e": need!("eventId"),
                "event": event_input(arguments),
            });
            rename(
                ctx.run(&doc, vars).await,
                "updateHouseholdHoldingEvent",
                "holding",
            )
        }
        "remove_household_holding_event" => {
            let doc = format!(
                "mutation McpRemoveHoldingEvent($h: ID!, $e: ID!) {{ \
                 removeHouseholdHoldingEvent(holdingId: $h, eventId: $e) {{ {written} }} }}"
            );
            let vars = json!({ "h": need!("holdingId"), "e": need!("eventId") });
            rename(
                ctx.run(&doc, vars).await,
                "removeHouseholdHoldingEvent",
                "holding",
            )
        }
        "set_household_prices" => {
            let Some(prices) = arguments.get("prices").filter(|v| v.is_array()) else {
                return Some(missing_argument("prices"));
            };
            let doc = format!(
                "mutation McpSetPrices($i: ID!, $prices: [HouseholdPriceInput!]!) {{ \
                 setHouseholdPrices(instanceId: $i, prices: $prices) {{ {written} }} }}"
            );
            let vars = json!({ "i": need!("instanceId"), "prices": prices });
            rename(ctx.run(&doc, vars).await, "setHouseholdPrices", "holdings")
        }
        "get_household_investment_tax_year" => {
            let Some(year) = year else {
                return Some(missing_argument("financialYear"));
            };
            let doc = format!(
                "query McpInvestmentYear($i: ID!, $y: Int!, $p: ID) {{ \
                 householdInvestmentTaxYear(instanceId: $i, financialYear: $y, personId: $p) {{ \
                 financialYear people {{ personId discountGainsCents otherGainsCents \
                 totalGainsCents lossesCents foreignResidentGainsCents \
                 lossesBroughtForwardCents lossesAppliedCents discountCents \
                 netCapitalGainCents lossesCarriedForwardCents dividendsCents frankedCents \
                 unfrankedCents frankingCreditsCents taxWithheldCents }} \
                 gains {{ {GAIN_FIELDS} }} dividends {{ holdingId eventId personId date \
                 amountCents frankedCents frankingCreditCents taxWithheldCents counted }} \
                 problems }} }}"
            );
            let vars = json!({ "i": need!("instanceId"), "y": year, "p": person });
            rename(
                ctx.run(&doc, vars).await,
                "householdInvestmentTaxYear",
                "taxYear",
            )
        }
        "get_household_investment_workbook_url" => {
            let Some(year) = year else {
                return Some(missing_argument("financialYear"));
            };
            let doc = "mutation McpInvestmentWorkbook($i: ID!, $y: Int!, $p: ID) { \
                downloadHouseholdInvestmentWorkbook(instanceId: $i, financialYear: $y, \
                personId: $p) }";
            let vars = json!({ "i": need!("instanceId"), "y": year, "p": person });
            rename(
                ctx.run(doc, vars).await,
                "downloadHouseholdInvestmentWorkbook",
                "url",
            )
        }
        _ => return None,
    })
}
