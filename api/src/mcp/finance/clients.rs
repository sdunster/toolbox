//! Brands and clients: who invoices go out from, and who they bill.

use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::access::{Actor, Writer};
use crate::db;
use crate::finance::service::clients::{self, ClientInput};
use crate::finance::service::settings;
use crate::mcp::args::{Patch, tool_args};
use crate::mcp::typed::{Tool, ToolApp, wrap};

use super::linked::instance_of;

pub fn tools<A: ToolApp>() -> Vec<Tool<A>> {
    vec![
        Tool::read(
            "list_brands",
            "List brands",
            "List the brands (names the business invoices under — e.g. the \
             owner's legal name and a registered business name, same ABN) of a FINANCE \
             instance: the default brand (id \"default\", the instance's own finance \
             settings) first, then the others. A project's brand decides the seller name \
             its invoices print; reports and lists can be filtered by brand. Sends no email.",
            list_brands,
        )
        .returns(|| {
            wrap(
                "brands",
                json!({ "type": "array", "items": brand_schema() }),
            )
        }),
        Tool::read(
            "list_clients",
            "List clients",
            "List the clients (who the business bills: name, ABN, address, email, \
             payment terms) of a FINANCE instance, sorted by name. Every project belongs to \
             one client, and its invoices bill that client. Archived clients are hidden \
             unless `includeArchived` is true. Sends no email.",
            list_clients,
        )
        .returns(|| {
            wrap(
                "clients",
                json!({ "type": "array", "items": client_schema() }),
            )
        }),
        Tool::write(
            "create_client",
            "Create client",
            "Create a client in a FINANCE instance. `name` is required and prints \
             as the invoice's \"Invoice to\", with `abn` and `address`; `email` is where \
             send_invoice mails by default; `paymentTermsDays` (0-365) overrides the \
             instance's terms. Sends no email.",
            create_client,
        )
        .returns(|| wrap("client", client_schema())),
        Tool::write(
            "update_client",
            "Update client",
            "Change a client. Only the fields you pass change; an empty string \
             clears an optional one, and `paymentTermsDays: null` reverts to the instance's \
             terms. `archived` true hides it from new projects. Draft invoices of its \
             projects pick up the change; finalized ones were frozen and don't.",
            update_client,
        )
        .returns(|| wrap("client", client_schema()))
        .idempotent(true),
    ]
}

tool_args! {
    struct ListBrands {
        instance_id: String,
    }

    struct ListClients {
        instance_id: String,
        include_archived: bool,
    }

    struct CreateClient {
        instance_id: String,
        name: String,
        abn: Option<String>,
        address: Option<String>,
        email: Option<String>,
        payment_terms_days: Option<i32>,
    }

    struct UpdateClient {
        id: String,
        name: Option<String>,
        abn: Patch<String>,
        address: Patch<String>,
        email: Patch<String>,
        payment_terms_days: Patch<i32>,
        archived: Option<bool>,
    }
}

async fn list_brands(app: &impl ToolApp, who: Actor<'_>, args: ListBrands) -> Result<Value> {
    let instance = settings::get(app, who, &args.instance_id).await?;
    let Some(instance) = instance.filter(|i| !i.deleted) else {
        bail!("Instance not found (or you are not a member of it)");
    };
    if instance.kind != db::InstanceKind::Finance {
        bail!("Brands apply to FINANCE instances only");
    }
    let brands: Vec<_> = settings::brands(&instance)
        .into_iter()
        .map(BrandView::from)
        .collect();
    Ok(json!({ "brands": brands }))
}

async fn list_clients(app: &impl ToolApp, who: Actor<'_>, args: ListClients) -> Result<Value> {
    let rows = clients::list(app, who, &args.instance_id, args.include_archived).await?;
    let instance = instance_of(app, who, &args.instance_id).await?;
    let clients: Vec<_> = rows.iter().map(|c| ClientView::new(c, &instance)).collect();
    Ok(json!({ "clients": clients }))
}

async fn create_client(app: &impl ToolApp, who: Writer<'_>, args: CreateClient) -> Result<Value> {
    let input = ClientInput {
        name: args.name,
        abn: args.abn,
        address: args.address,
        email: args.email,
        payment_terms_days: args.payment_terms_days,
    };
    let client = clients::create(app, who, &args.instance_id, input).await?;
    one(app, *who, &client).await
}

/// `clients::update` replaces the whole client, so what isn't given is taken
/// from the current one.
async fn update_client(app: &impl ToolApp, who: Writer<'_>, args: UpdateClient) -> Result<Value> {
    let Some(current) = clients::get(app, *who, &args.id).await? else {
        bail!("Client not found (or you are not a member of its instance)");
    };
    let fields = current.fields;
    let input = ClientInput {
        name: args.name.unwrap_or(fields.name),
        abn: args.abn.over(fields.abn),
        address: args.address.over(fields.address),
        email: args.email.over(fields.email),
        payment_terms_days: args
            .payment_terms_days
            .over(fields.payment_terms_days.map(|d| d as i32)),
    };
    let archived = args.archived.unwrap_or(current.archived);
    let client = clients::update(app, who, &args.id, input, archived).await?;
    one(app, *who, &client).await
}

async fn one(app: &impl ToolApp, who: Actor<'_>, client: &db::Client) -> Result<Value> {
    let instance = instance_of(app, who, &client.instance_id).await?;
    Ok(json!({ "client": ClientView::new(client, &instance) }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BrandView {
    is_default: bool,
    brand_id: String,
    name: String,
    email: Option<String>,
    phone: Option<String>,
    address: Option<String>,
    payment_details: Option<String>,
    archived: bool,
}

impl From<db::Brand> for BrandView {
    fn from(b: db::Brand) -> Self {
        Self {
            is_default: b.id == db::DEFAULT_BRAND_ID,
            brand_id: b.id,
            name: b.name,
            email: b.email,
            phone: b.phone,
            address: b.address,
            payment_details: b.payment_details,
            archived: b.archived,
        }
    }
}

fn brand_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "brandId": { "type": "string", "description": "\"default\" for the default brand." },
            "name": { "type": "string" },
            "email": { "type": ["string", "null"] },
            "phone": { "type": ["string", "null"] },
            "address": { "type": ["string", "null"] },
            "paymentDetails": { "type": ["string", "null"] },
            "archived": { "type": "boolean", "description": "Can't be chosen for new projects or expenses." },
            "isDefault": { "type": "boolean", "description": "The instance's own finance settings." },
        },
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClientView<'a> {
    id: &'a str,
    name: &'a str,
    abn: Option<&'a str>,
    address: Option<&'a str>,
    email: Option<&'a str>,
    payment_terms_days: Option<u32>,
    effective_payment_terms_days: u32,
    archived: bool,
    created_at: u64,
    updated_at: u64,
}

impl<'a> ClientView<'a> {
    fn new(client: &'a db::Client, instance: &db::Instance) -> Self {
        Self {
            id: &client.id,
            name: &client.fields.name,
            abn: client.fields.abn.as_deref(),
            address: client.fields.address.as_deref(),
            email: client.fields.email.as_deref(),
            payment_terms_days: client.fields.payment_terms_days,
            effective_payment_terms_days: client.payment_terms_days(instance),
            archived: client.archived,
            created_at: client.created_at,
            updated_at: client.updated_at,
        }
    }
}

fn client_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string", "description": "Printed as the invoice's \"Invoice to\"." },
            "abn": { "type": ["string", "null"] },
            "address": { "type": ["string", "null"] },
            "email": { "type": ["string", "null"], "description": "Where send_invoice mails by default." },
            "paymentTermsDays": { "type": ["integer", "null"], "description": "This client's own payment terms; null uses the instance's." },
            "effectivePaymentTermsDays": { "type": "integer", "description": "The terms its invoices actually get." },
            "archived": { "type": "boolean" },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "updatedAt": { "type": "integer", "description": "Unix seconds." },
        },
    })
}
