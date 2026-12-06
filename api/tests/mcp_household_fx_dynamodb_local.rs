//! Integration tests for the household FX-rate MCP tools against **DynamoDB
//! Local**, through the real schema (`series-date-index`, `BatchWriteItem`)
//! and `mcp::handle_post` with real `mtoa_` tokens:
//!
//!   - an owner imports a (synthetic) RBA F11.1 CSV; re-importing is an
//!     idempotent upsert;
//!   - an on-or-before lookup falls back across a weekend and a holiday, and
//!     is `null` before the first rate;
//!   - range listing is inclusive and ascending;
//!   - an agent (non-owner) member can read but not import, a superuser
//!     without a membership sees nothing, and a finance instance is refused;
//!   - a file that doesn't parse writes nothing.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_fx_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db::{self, Handler as _};

/// A short, made-up F11.1 file in the published layout (BOM, metadata rows,
/// `Series ID` header, trailing blank lines). Thu 5 Jan, Fri 6 Jan, Mon 9 Jan
/// 2023, then Australia Day with no rate.
const CSV: &str = "\u{feff}F11.1  EXCHANGE RATES\n\
Title,A$1=USD,Trade-weighted Index May 1970 = 100,A$1=CNY\n\
Description,AUD/USD Exchange Rate; see notes for further detail.,Australian Dollar Trade-weighted Index,AUD/CNY Exchange Rate\n\
Frequency,Daily,Daily,Daily\n\
\n\
\n\
Source,WM/Reuters,RBA,RBA\n\
Publication date,04-Dec-2026,04-Dec-2026,04-Dec-2026\n\
Series ID,FXRUSD,FXRTWI,FXRCR\n\
05-Jan-2023,0.6815,61.50,4.6916\n\
06-Jan-2023,0.6900,61.70,4.7000\n\
09-Jan-2023,0.6950,61.90,4.7100\n\
26-Jan-2023,CLOSED,,\n\
\n\
\n";

struct World {
    f: Fixture,
    instance: String,
    finance_instance: String,
    owner_token: String,
    agent_token: String,
    outsider_token: String,
}

async fn world() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let f = fixture(&prefix).await;
    let (instance, _) = make_instance(&f, "mcp-fx", db::InstanceKind::Household).await;
    let (finance_instance, _) =
        make_instance(&f, "mcp-fx-finance", db::InstanceKind::Finance).await;
    let owner = make_user(&f, "mcp-fx-owner", false).await;
    let agent = make_user(&f, "mcp-fx-agent", false).await;
    let outsider = make_user(&f, "mcp-fx-outsider", true).await;
    add_member(&f, &owner, &instance, true).await;
    add_member(&f, &owner, &finance_instance, true).await;
    add_member(&f, &agent, &instance, false).await;
    Some(World {
        owner_token: access_token_for(&f, &owner).await,
        agent_token: access_token_for(&f, &agent).await,
        outsider_token: access_token_for(&f, &outsider).await,
        f,
        instance,
        finance_instance,
    })
}

async fn import(w: &World, token: &str, csv: &str) -> Result<Value, String> {
    call_tool(
        &w.f,
        token,
        "import_fx_rates",
        json!({"instanceId": w.instance, "csv": csv}),
    )
    .await
}

async fn rate_on(w: &World, token: &str, date: &str) -> Result<Value, String> {
    call_tool(
        &w.f,
        token,
        "get_fx_rate",
        json!({"instanceId": w.instance, "date": date}),
    )
    .await
}

#[tokio::test]
async fn import_is_idempotent_and_lookup_is_on_or_before() {
    let Some(w) = world().await else { return };

    let first = import(&w, &w.owner_token, CSV).await.unwrap();
    assert_eq!(first["result"]["pair"], "AUDUSD");
    assert_eq!(first["result"]["imported"], 3);
    assert_eq!(first["result"]["skipped"], 1);
    assert_eq!(first["result"]["firstDate"], "2023-01-05");
    assert_eq!(first["result"]["lastDate"], "2023-01-09");

    // The rows really are in the table, keyed as documented.
    let stored =
        w.f.db()
            .list_household_fx_rates(&w.instance, "AUDUSD", "2023-01-01", "2023-12-31")
            .await
            .unwrap();
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[0].rate, "0.6815");
    assert_eq!(stored[0].rate_micros, 681_500);
    assert_eq!(stored[0].source, "rba_f11");

    // Re-importing the same file changes nothing, and a revised rate
    // overwrites rather than duplicating.
    let again = import(&w, &w.owner_token, CSV).await.unwrap();
    assert_eq!(again["result"]["imported"], 3);
    let revised = CSV.replace("06-Jan-2023,0.6900", "06-Jan-2023,0.6925");
    import(&w, &w.owner_token, &revised).await.unwrap();
    let list = call_tool(
        &w.f,
        &w.owner_token,
        "list_fx_rates",
        json!({"instanceId": w.instance, "from": "2023-01-01", "to": "2023-12-31"}),
    )
    .await
    .unwrap();
    let rates = list["rates"].as_array().unwrap();
    assert_eq!(rates.len(), 3);
    assert_eq!(rates[1]["date"], "2023-01-06");
    assert_eq!(rates[1]["rate"], "0.6925");
    assert_eq!(rates[1]["rateMicros"], 692_500);

    // Exact day, then across a weekend, then across the holiday.
    let fri = rate_on(&w, &w.owner_token, "2023-01-06").await.unwrap();
    assert_eq!(fri["rate"]["date"], "2023-01-06");
    let sunday = rate_on(&w, &w.owner_token, "2023-01-08").await.unwrap();
    assert_eq!(sunday["rate"]["date"], "2023-01-06");
    assert_eq!(sunday["rate"]["rate"], "0.6925");
    let holiday = rate_on(&w, &w.owner_token, "2023-01-26").await.unwrap();
    assert_eq!(holiday["rate"]["date"], "2023-01-09");
    // Before the first rate, and long after the last (still the last).
    let early = rate_on(&w, &w.owner_token, "2023-01-04").await.unwrap();
    assert_eq!(early["rate"], Value::Null);
    let late = rate_on(&w, &w.owner_token, "2030-01-01").await.unwrap();
    assert_eq!(late["rate"]["date"], "2023-01-09");

    // Range is inclusive at both ends.
    let part = call_tool(
        &w.f,
        &w.owner_token,
        "list_fx_rates",
        json!({"instanceId": w.instance, "from": "2023-01-06", "to": "2023-01-09"}),
    )
    .await
    .unwrap();
    let dates: Vec<&str> = part["rates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["date"].as_str().unwrap())
        .collect();
    assert_eq!(dates, ["2023-01-06", "2023-01-09"]);
}

#[tokio::test]
async fn validation_errors_reach_the_caller_and_write_nothing() {
    let Some(w) = world().await else { return };

    let err = import(&w, &w.owner_token, "Title,A$1=USD\n05-Jan-2023,0.68\n")
        .await
        .unwrap_err();
    assert!(err.contains("Series ID"), "{err}");
    let err = import(&w, &w.owner_token, "Series ID,FXRTWI\n05-Jan-2023,61\n")
        .await
        .unwrap_err();
    assert!(err.contains("FXRUSD"), "{err}");
    let err = import(
        &w,
        &w.owner_token,
        "Series ID,FXRUSD\n05-Jan-2023,0.6815\n06-Jan-2023,0.12345678\n",
    )
    .await
    .unwrap_err();
    assert!(err.contains("decimal places"), "{err}");
    let err = import(&w, &w.owner_token, "Series ID,FXRUSD\n")
        .await
        .unwrap_err();
    assert!(err.contains("no AUD/USD rates"), "{err}");
    // None of the refused files left a row behind (the second row of the
    // third file was valid on its own).
    let stored =
        w.f.db()
            .list_household_fx_rates(&w.instance, "AUDUSD", "2000-01-01", "2100-01-01")
            .await
            .unwrap();
    assert!(stored.is_empty());

    let err = call_tool(
        &w.f,
        &w.owner_token,
        "get_fx_rate",
        json!({"instanceId": w.instance, "date": "2023-01-06", "pair": "AUDNZD"}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("unsupported currency pair"), "{err}");
    let err = rate_on(&w, &w.owner_token, "6 Jan 2023").await.unwrap_err();
    assert!(err.contains("not a valid date"), "{err}");
    let err = call_tool(
        &w.f,
        &w.owner_token,
        "list_fx_rates",
        json!({"instanceId": w.instance, "from": "2023-01-09", "to": "2023-01-01"}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("on or before"), "{err}");
    let err = call_tool(
        &w.f,
        &w.owner_token,
        "list_fx_rates",
        json!({"instanceId": w.instance, "from": "2020-01-01", "to": "2023-01-01"}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("at most two years"), "{err}");
}

#[tokio::test]
async fn boundaries() {
    let Some(w) = world().await else { return };
    import(&w, &w.owner_token, CSV).await.unwrap();

    // An agent reads but can't import.
    let read = rate_on(&w, &w.agent_token, "2023-01-08").await.unwrap();
    assert_eq!(read["rate"]["date"], "2023-01-06");
    let list = call_tool(
        &w.f,
        &w.agent_token,
        "list_fx_rates",
        json!({"instanceId": w.instance, "from": "2023-01-01", "to": "2023-01-31"}),
    )
    .await
    .unwrap();
    assert_eq!(list["rates"].as_array().unwrap().len(), 3);
    let refused = import(&w, &w.agent_token, CSV).await.unwrap_err();
    assert!(refused.contains("owner"), "{refused}");

    // A superuser with no membership sees nothing, reading or writing.
    assert!(rate_on(&w, &w.outsider_token, "2023-01-08").await.is_err());
    assert!(import(&w, &w.outsider_token, CSV).await.is_err());

    // A finance instance is refused by the resolver's own kind check, for
    // its own owner too.
    for (tool, args) in [
        (
            "import_fx_rates",
            json!({"instanceId": w.finance_instance, "csv": CSV}),
        ),
        (
            "get_fx_rate",
            json!({"instanceId": w.finance_instance, "date": "2023-01-06"}),
        ),
        (
            "list_fx_rates",
            json!({"instanceId": w.finance_instance, "from": "2023-01-01", "to": "2023-01-31"}),
        ),
    ] {
        let err = call_tool(&w.f, &w.owner_token, tool, args)
            .await
            .unwrap_err();
        assert!(err.contains("expected kind"), "{tool}: {err}");
    }

    // The tools are listed.
    let list = rpc(&w.f, &w.owner_token, "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in ["import_fx_rates", "get_fx_rate", "list_fx_rates"] {
        assert!(names.contains(&expected), "{expected} missing");
    }
}
