//! AUD/USD exchange rates, by which reports put a USD account in AUD.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::fx::PAIR_AUDUSD;
use crate::household::service::fx;
use crate::mcp::args::tool_args;
use crate::mcp::typed::{Tool, ToolApp, wrap};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::write(
            "import_fx_rates",
            "Import AUD/USD exchange rates",
            "Load historical AUD/USD exchange rates into a HOUSEHOLD instance from the Reserve \
             Bank of Australia's table F11.1 (Exchange Rates - Daily) CSV, passed inline as \
             `csv` (the file's full text, from \
             https://www.rba.gov.au/statistics/tables/csv/f11.1-data.csv). OWNER ONLY: a plain \
             agent is refused. Idempotent: a date already loaded is overwritten, so re-importing \
             a newer file is safe. Rows without a published rate are skipped and counted; a file \
             that can't be parsed writes nothing. Sends no email. Fine for the RBA file (about \
             150 KB) but an operator can load larger or older files with the CLI (`cli household \
             fx-import`), which is better for bulk loads. Returns how many dates were written \
             and the date range.",
            import,
        )
        .returns(|| {
            wrap(
                "result",
                json!({ "type": "object", "properties": {
                    "pair": { "type": "string" },
                    "imported": { "type": "integer", "description": "Distinct dates written." },
                    "skipped": { "type": "integer", "description": "Rows with no usable rate." },
                    "firstDate": { "type": ["string", "null"] },
                    "lastDate": { "type": ["string", "null"] },
                } }),
            )
        })
        .idempotent(true),
        Tool::read(
            "get_fx_rate",
            "Get exchange rate",
            "The AUD/USD exchange rate in force on `date` for a HOUSEHOLD instance: the nearest \
             published rate dated on or before it (weekends and public holidays have none), or \
             null when no rate that early is loaded. `rate` is USD per 1 AUD; to convert USD to \
             AUD, divide by it. Use `rateMicros` (integer) for arithmetic. Any member can read.",
            on_or_before,
        )
        .returns(|| wrap("rate", json!({ "anyOf": [schema(), { "type": "null" }] }))),
        Tool::read(
            "list_fx_rates",
            "List exchange rates",
            "The AUD/USD exchange rates dated from `from` to `to` inclusive (YYYY-MM-DD, at most \
             two years apart), oldest first, for a HOUSEHOLD instance. Business days only. Any \
             member can read.",
            list,
        )
        .returns(|| wrap("rates", json!({ "type": "array", "items": schema() }))),
    ]
}

tool_args! {
    struct Import {
        instance_id: String,
        csv: String = "The RBA F11.1 CSV text.",
    }

    struct OnOrBefore {
        instance_id: String,
        date: String = "YYYY-MM-DD.",
        pair: Option<String> => { "enum": [PAIR_AUDUSD], "default": PAIR_AUDUSD },
    }

    struct List {
        instance_id: String,
        from: String = "YYYY-MM-DD.",
        to: String = "YYYY-MM-DD.",
        pair: Option<String> => { "enum": [PAIR_AUDUSD], "default": PAIR_AUDUSD },
    }
}

async fn import(app: &impl ToolApp, who: Writer<'_>, args: Import) -> Result<Value> {
    let r = fx::import(app, who, &args.instance_id, &args.csv).await?;
    Ok(json!({ "result": {
        "pair": r.pair,
        "imported": r.imported,
        "skipped": r.skipped,
        "firstDate": r.first_date,
        "lastDate": r.last_date,
    } }))
}

async fn on_or_before(app: &impl ToolApp, who: Actor<'_>, args: OnOrBefore) -> Result<Value> {
    let pair = args.pair.as_deref().unwrap_or(PAIR_AUDUSD);
    let rate = fx::rate_on_or_before(app, who, &args.instance_id, &args.date, pair).await?;
    Ok(json!({ "rate": rate.as_ref().map(view) }))
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let pair = args.pair.as_deref().unwrap_or(PAIR_AUDUSD);
    let rates = fx::rates_in_range(app, who, &args.instance_id, &args.from, &args.to, pair).await?;
    let rates: Vec<_> = rates.iter().map(view).collect();
    Ok(json!({ "rates": rates }))
}

fn view(r: &db::FxRate) -> Value {
    json!({
        "pair": r.pair,
        "date": r.date,
        "rate": r.rate,
        "rateMicros": r.rate_micros,
        "source": r.source,
    })
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "pair": { "type": "string", "description": "AUDUSD: base AUD, quote USD." },
            "date": { "type": "string", "description": "YYYY-MM-DD, the rate's own date \
                (earlier than the date asked for when that day had no rate)." },
            "rate": { "type": "string", "description": "USD per 1 AUD, as published, e.g. \"0.6828\"." },
            "rateMicros": { "type": "integer", "description": "rate x 1,000,000 (682800 for 0.6828)." },
            "source": { "type": "string", "description": "e.g. rba_f11." },
        },
    })
}
