//! A household's people: who holds its accounts, and who spending is for.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::household::service::people::{self, PersonInput};
use crate::mcp::args::{Choice, choices, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_household_people",
            "List household people",
            "List the people of a HOUSEHOLD instance (account holders, and who spending is for), \
             by name. Archived people are hidden unless `includeArchived` is true. Get \
             `instanceId` from `whoami` (instances of kind HOUSEHOLD).",
            list,
        )
        .returns(|| wrap("people", json!({ "type": "array", "items": schema() }))),
        Tool::write(
            "create_household_person",
            "Add household person",
            "Add a person to a HOUSEHOLD instance: an ADULT (typically an account holder) or a \
             CHILD.",
            create,
        )
        .returns(|| wrap("person", schema())),
        Tool::write(
            "update_household_person",
            "Update household person",
            "Change a household person. Only the fields you pass change. There is no delete; \
             `archived` true hides them.",
            update,
        )
        .returns(|| wrap("person", schema()))
        .idempotent(true),
    ]
}

choices! {
    db::HouseholdPersonKind { Adult => "ADULT", Child => "CHILD" }
}

tool_args! {
    struct List {
        instance_id: String,
        include_archived: bool,
    }

    struct Create {
        instance_id: String,
        name: String,
        kind: db::HouseholdPersonKind,
    }

    struct Update {
        id: String,
        name: Option<String>,
        kind: Option<db::HouseholdPersonKind>,
        archived: Option<bool>,
    }
}

async fn list(app: &impl ToolApp, who: Actor<'_>, args: List) -> Result<Value> {
    let people = people::list(app, who, &args.instance_id, args.include_archived).await?;
    let people: Vec<_> = people.iter().map(view).collect();
    Ok(json!({ "people": people }))
}

async fn create(app: &impl ToolApp, who: Writer<'_>, args: Create) -> Result<Value> {
    let input = PersonInput {
        name: args.name,
        kind: args.kind,
    };
    let person = people::create(app, who, &args.instance_id, &input).await?;
    Ok(json!({ "person": view(&person) }))
}

/// `people::update` replaces the whole person, so what isn't given is taken
/// from the current one.
async fn update(app: &impl ToolApp, who: Writer<'_>, args: Update) -> Result<Value> {
    let Some(current) = people::get(app, *who, &args.id).await? else {
        bail!("Person not found (or you are not a member of their household)");
    };
    let input = PersonInput {
        name: args.name.unwrap_or(current.fields.name),
        kind: args.kind.unwrap_or(current.fields.kind),
    };
    let archived = args.archived.unwrap_or(current.archived);
    let person = people::update(app, who, &args.id, &input, archived).await?;
    Ok(json!({ "person": view(&person) }))
}

fn view(p: &db::HouseholdPerson) -> Value {
    json!({
        "id": p.id,
        "name": p.fields.name,
        "kind": p.fields.kind.name(),
        "archived": p.archived,
        "createdAt": p.created_at,
        "updatedAt": p.updated_at,
    })
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "kind": { "type": "string", "enum": db::HouseholdPersonKind::names() },
            "archived": { "type": "boolean" },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "updatedAt": { "type": "integer", "description": "Unix seconds." },
        },
    })
}
