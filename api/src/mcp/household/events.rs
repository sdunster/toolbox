//! The one-offs (a trip, a build) a transaction can belong to.

use anyhow::Result;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::service::events;
use crate::mcp::args::tool_args;
use crate::mcp::typed::{Tool, ToolApp, wrap};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_household_events",
            "List events",
            "The events of a HOUSEHOLD instance, by name: the one-offs (a trip, a build, a \
             funeral) a transaction can belong to so it is left out of baseline spending. Each \
             has a `description` saying what belongs to it - dates, places, the kinds of \
             transaction - READ IT before giving a transaction an event. A transaction's \
             `eventId` is an event's `id`. Archived events are listed only when \
             `includeArchived` is true. Any member can read.",
            list,
        )
        .returns(|| wrap("events", json!({ "type": "array", "items": schema() }))),
        Tool::write(
            "create_household_event",
            "Add an event",
            "Add an event to a HOUSEHOLD instance: a one-off (a trip, a build) whose spending is \
             left out of the baseline. Only at the user's request or with their agreement - call \
             list_household_events first and reuse one that exists. Names are unique in the \
             household, ignoring case. Put what belongs to the event in `description` (dates, \
             places, who, the kinds of transaction), so transactions can be matched to it later. \
             Any member. Sends no email.",
            create,
        )
        .returns(|| wrap("event", schema()))
        .idempotence_unstated(),
        Tool::write(
            "update_household_event",
            "Change an event",
            "Rename a household event, change its description, or archive it. Only the fields \
             you pass change; an empty `description` removes it. Every transaction in the event \
             shows the new name. An archived event is hidden and can no longer be given to a \
             transaction, but those that have it keep it. An event can't be deleted. Any member. \
             Sends no email.",
            update,
        )
        .returns(|| wrap("event", schema()))
        .idempotent(true),
    ]
}

tool_args! {
    struct List {
        instance_id: String,
        include_archived: bool,
    }

    struct Create, reading: Typed {
        instance_id: String,
        name: String = "At most 60 characters.",
        description: Option<String> = "At most 500 characters.",
    }

    struct Update, reading: Typed {
        instance_id: String,
        id: String,
        name: Option<String> = "At most 60 characters.",
        description: Option<String> =
            "At most 500 characters; replaces the whole description.",
        archived: Option<bool>,
    }
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let events = events::list(app, who, &args.instance_id, args.include_archived).await?;
    let events: Vec<_> = events.iter().map(view).collect();
    Ok(json!({ "events": events }))
}

async fn create(app: &impl ToolApp, who: Writer<'_>, args: Create) -> Result<Value> {
    let description = args.description.as_deref();
    let event = events::create(app, who, &args.instance_id, &args.name, description).await?;
    Ok(json!({ "event": view(&event) }))
}

async fn update(app: &impl ToolApp, who: Writer<'_>, args: Update) -> Result<Value> {
    let event = events::update(
        app,
        who,
        &args.instance_id,
        &args.id,
        args.name.as_deref(),
        args.description.as_deref(),
        args.archived,
    )
    .await?;
    Ok(json!({ "event": view(&event) }))
}

fn view(e: &db::HouseholdEvent) -> Value {
    json!({
        "id": e.id,
        "name": e.name,
        "description": e.description,
        "archived": e.archived,
        "createdAt": e.created_at,
        "updatedAt": e.updated_at,
    })
}

fn schema() -> Value {
    json!({ "type": "object", "properties": {
        "id": { "type": "string" },
        "name": { "type": "string" },
        "description": { "type": ["string", "null"] },
        "archived": { "type": "boolean" },
        "createdAt": { "type": "integer" },
        "updatedAt": { "type": "integer" },
    } })
}
