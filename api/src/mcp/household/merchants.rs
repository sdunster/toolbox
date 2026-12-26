//! Who a household's transactions were with.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::service::merchants;
use crate::mcp::args::tool_args;
use crate::mcp::typed::{Tool, ToolApp, wrap};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_household_merchants",
            "List merchants",
            "The merchants of a HOUSEHOLD instance, by name: who transactions were with, under \
             one name however the bank words it. Any member can read.",
            list,
        )
        .returns(|| wrap("merchants", json!({ "type": "array", "items": schema() }))),
        Tool::write(
            "create_household_merchant",
            "Add a merchant",
            "Add a merchant to a HOUSEHOLD instance. Names are unique in the household, ignoring \
             case - call list_household_merchants first and reuse one that exists \
             (\"Woolworths\", not one per store). Any member. Sends no email.",
            create,
        )
        .returns(|| wrap("merchant", schema()))
        .idempotence_unstated(),
        Tool::write(
            "update_household_merchant",
            "Rename a merchant",
            "Rename a household merchant. Every transaction linked to it shows the new name. Any \
             member. Sends no email.",
            rename,
        )
        .returns(|| wrap("merchant", schema()))
        .idempotent(true),
    ]
}

tool_args! {
    struct List {
        instance_id: String,
    }

    struct Create {
        instance_id: String,
        name: String,
    }

    struct Rename {
        id: String,
        name: String,
    }
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let merchants = merchants::list(app, who, &args.instance_id).await?;
    let merchants: Vec<_> = merchants.iter().map(view).collect();
    Ok(json!({ "merchants": merchants }))
}

async fn create(app: &impl ToolApp, who: Writer<'_>, args: Create) -> Result<Value> {
    let merchant = merchants::create(app, who, &args.instance_id, &args.name).await?;
    Ok(json!({ "merchant": view(&merchant) }))
}

async fn rename(app: &impl ToolApp, who: Writer<'_>, args: Rename) -> Result<Value> {
    let merchant = merchants::rename(app, who, &args.id, &args.name).await?;
    Ok(json!({ "merchant": view(&merchant) }))
}

fn view(m: &db::HouseholdMerchant) -> Value {
    json!({
        "id": m.id,
        "name": m.name,
        "createdAt": m.created_at,
        "updatedAt": m.updated_at,
    })
}

fn schema() -> Value {
    json!({ "type": "object", "properties": {
        "id": { "type": "string" },
        "name": { "type": "string" },
        "createdAt": { "type": "integer" },
        "updatedAt": { "type": "integer" },
    } })
}
