//! MCP tools for finance instances: clients, projects, billable items,
//! invoices and expenses.
//! Every tool runs one fixed GraphQL document as the caller (see
//! [`super::tool`]), so authorization is the site's: only a real member of an
//! **finance** instance can use them, a superuser without a membership sees
//! nothing (the same boundary as tickets), and a support instance is refused by
//! the resolver's own kind check.
//!
//! **Only `send_invoice` and `send_credit_note` send email** (to the client,
//! with the PDF attached), and their descriptions say so. The other things to
//! be careful with are `finalize_invoice` and `issue_credit_note`: both are
//! strictly one-way (no void, no un-finalize, no deleting a credit note),
//! assign the next number in their sequence, and freeze what they print, so
//! their descriptions say so and they take an explicit date with no default.
//!
//! **Invoicing without the pool:** `create_invoice` and `add_invoice_items`
//! take `newItems` — lines entered directly on the draft, validated exactly as
//! `create_billable_item` would and created already on it in the same
//! transaction — so an agent can cut an invoice in one call without first
//! recording each line as an UNBILLED item. `itemIds` (existing unbilled items)
//! still works, alone or alongside.
//!
//! **Importing existing invoices** needs nothing extra: billable-item dates,
//! `issueDate` and `paidDate` all accept any past date, and `finalize_invoice`
//! takes an optional owner-only `number` — any number not already used in the
//! instance — so an imported invoice keeps its original number and date in the
//! same irreversible call. `issue_credit_note` takes one the same way.
//!
//! **Brands** (`list_brands`): an instance can issue under more than one name
//! (see CLAUDE.md's "Brands" entry). A project's `brandId` picks the name its
//! invoices print; an expense has its own. Every list and report takes an
//! optional `brandId` filter, `"default"` meaning the default brand. Adding or
//! changing a brand (`addBrand`/`updateBrand`) is owner-level instance
//! settings and deliberately not a tool.
//!
//! **Deliberately not exposed:** `updateFinanceSettings`,
//! `setNextInvoiceNumber`/`setNextCreditNoteNumber` and `setNumberFormat`
//! (owner-level instance settings — change them in the web app;
//! `finalize_invoice`'s and `issue_credit_note`'s `number` cover what an import
//! needs), and the raw invoice snapshot.
//!
//! **Receipts** take two tools around an upload the agent makes itself:
//! `create_expense_receipt_upload` returns a short-lived presigned PUT (the
//! same `createExpenseReceiptUpload` the web app uses), the agent PUTs the
//! file there with the `Content-Type` it named, and
//! `attach_expense_receipt` attaches the key. The tools accept only
//! `RECEIPT_CONTENT_TYPES` (checked again on attach); the server checks the
//! upload exists, is at most 20 MB, and belongs to that expense. Detaching
//! and downloading stay in the web app.
//!
//! Money is integers: `unitPriceCents` is GST-exclusive cents, and a quantity is
//! a decimal **string** with at most 2 decimal places (`"1.5"`) that only the
//! server parses — a JSON number is accepted and converted, never computed with.

use serde_json::{Value, json};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

use super::tool::{ToolContext, ToolOutcome, missing_argument};

const CLIENT_FIELDS: &str = "id name abn address email paymentTermsDays \
     effectivePaymentTermsDays archived createdAt updatedAt";

const PROJECT_FIELDS: &str = "id name reference defaultUnitPriceCents archived createdAt updatedAt \
     client { id name email } brand { brandId name }";

const BRAND_FIELDS: &str = "brandId name email phone address paymentDetails archived isDefault";

const BRAND_FILTER_DESCRIPTION: &str = "Only this brand's (an id from list_brands; \
     \"default\" for the default brand).";

const ITEM_FIELDS: &str = "id kind date description quantity unit unitPriceCents amountCents \
     gstFree status project { id name }";

const EXPENSE_FIELDS: &str = "id date category description supplier amountCents gstCents \
     businessUsePercent gstNotClaimable asset claimableGstCents taxLabel deductibleCents distanceKm rateCentsPerKm \
     project { id name } brand { brandId name } rebilledItem { id status } \
     receipts { id filename contentType size uploadedAt }";

const CREDIT_NOTE_FIELDS: &str = "id displayNumber issueDate reason title subtotalCents gstCents \
     totalCents currency createdAt sentAt sentTo invoice { id displayNumber } brand { brandId name } \
     lines { description amountCents discount gstFree }";

/// `ExpenseCategoryType`'s values, for the tools' input schemas.
const EXPENSE_CATEGORIES: [&str; 23] = [
    "MATERIALS",
    "SUBCONTRACTORS",
    "LEASE",
    "RENT",
    "INTEREST",
    "VEHICLE_FUEL",
    "VEHICLE_KM",
    "REPAIRS_MAINTENANCE",
    "TOOLS_EQUIPMENT",
    "TRAVEL",
    "MEALS_ENTERTAINMENT",
    "SOFTWARE_SUBSCRIPTIONS",
    "PHONE_INTERNET",
    "UTILITIES",
    "OFFICE_SUPPLIES",
    "PROFESSIONAL_FEES",
    "INSURANCE",
    "ADVERTISING_MARKETING",
    "BANK_FEES",
    "TRAINING",
    "LICENCES_MEMBERSHIPS",
    "POSTAGE_FREIGHT",
    "OTHER",
];

/// The receipt file types the MCP tools accept — what the web app's file
/// picker offers (`image/*,application/pdf`), narrowed to formats a receipt
/// realistically comes in.
const RECEIPT_CONTENT_TYPES: [&str; 6] = [
    "application/pdf",
    "image/jpeg",
    "image/png",
    "image/heic",
    "image/webp",
    "image/gif",
];

/// How long `create_expense_receipt_upload`'s URL lasts, for its output.
const RECEIPT_UPLOAD_EXPIRY_SECS: u64 = crate::storage::PRESIGN_EXPIRY.as_secs();

const EXPENSE_WRITE_DESCRIPTION: &str = "Record an expense in a FINANCE instance, \
     optionally against one of its projects. Two shapes, chosen by `category`: a PURCHASE \
     (every category except VEHICLE_KM) needs `supplier` and `amountCents` (GST-inclusive — \
     what was paid) plus optional `gstCents` (the GST included; omit for a GST-free \
     purchase), `businessUsePercent` (1-100, default 100: the share that was for the \
     business — the GST report counts only that share) and `gstNotClaimable` (GST was paid \
     but can't be claimed back: entertainment, or bought before GST registration); a \
     VEHICLE_KM trip needs `distanceKm` and a `description` of its business \
     purpose, and must not have supplier/amount/GST/business use — its amount is distance x the ATO \
     cents-per-km rate for the trip date's financial year, looked up for you. A car claimed \
     by cents per km can't also claim its fuel (VEHICLE_FUEL). Each category reports under one \
     line of the ATO business schedule (`taxLabel`): MATERIALS is cost of sales (stock and \
     materials that go into what's sold), SUBCONTRACTORS contractors, LEASE/RENT/INTEREST/\
     REPAIRS_MAINTENANCE their own lines, VEHICLE_FUEL/VEHICLE_KM motor vehicle, and the \
     rest all other expenses. Expenses are never \
     invoiced; one on a project can be passed on to the client with `rebill_expense`. \
     Sends no email.";

/// What a list of invoices shows. `get_invoice` adds the frozen-or-live detail.
const INVOICE_SUMMARY_FIELDS: &str = "id status number displayNumber issueDate dueDate paidDate \
     overdue daysOverdue title reference subtotalCents gstCents totalCents paidCents \
     creditedCents balanceCents currency createdAt finalizedAt sentAt \
     project { id name client { id name } } brand { brandId name }";

const INVOICE_DETAIL_FIELDS: &str = "id status number displayNumber issueDate dueDate paidDate \
     overdue daysOverdue title reference ownReference notes totalsProblem subtotalCents \
     gstCents totalCents paidCents creditedCents balanceCents currency gstRegistered \
     paymentDetails createdAt finalizedAt sentAt sentTo \
     project { id name client { id name email } } brand { brandId name } \
     billTo { name abn address } seller { name legalName abn address phone email } \
     lines { date description quantity unit unitPriceCents amountCents discount gstFree } \
     items { id kind date description quantity unit unitPriceCents amountCents gstFree status } \
     payments { id date amountCents note } \
     creditNotes { id displayNumber issueDate reason totalCents }";

const DEFAULT_PAGE_SIZE: i64 = 20;
const MAX_PAGE_SIZE: i64 = 50;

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

fn project_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "client": { "type": "object", "description": "The client its invoices bill (id, name, email)." },
            "reference": { "type": ["string", "null"], "description": "Printed on its invoices, unless an invoice sets its own." },
            "defaultUnitPriceCents": { "type": ["integer", "null"], "description": "GST-exclusive rate a new item gets when it names no price." },
            "archived": { "type": "boolean" },
            "createdAt": { "type": "integer", "description": "Unix seconds." },
            "updatedAt": { "type": "integer", "description": "Unix seconds." },
            "brand": { "type": "object", "description": "The brand its invoices go out under." },
        },
    })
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

fn item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "date": { "type": "string", "description": "YYYY-MM-DD." },
            "description": { "type": "string" },
            "kind": { "type": "string", "enum": ["CHARGE", "DISCOUNT"] },
            "quantity": { "type": "string", "description": "Decimal string, e.g. \"1.5\"." },
            "unit": { "type": ["string", "null"], "description": "What the quantity counts, e.g. \"hrs\"." },
            "unitPriceCents": { "type": "integer", "description": "GST-exclusive, in cents; for a DISCOUNT, the amount it takes off." },
            "amountCents": { "type": "integer", "description": "round-half-up(quantity x unit price), in cents; negative for a DISCOUNT." },
            "gstFree": { "type": "boolean", "description": "No GST on this line." },
            "status": { "type": "string", "enum": ["UNBILLED", "DRAFT", "INVOICED"] },
            "project": { "type": "object", "properties": { "id": { "type": "string" }, "name": { "type": "string" } } },
        },
    })
}

fn invoice_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "status": { "type": "string", "enum": ["DRAFT", "FINALIZED"] },
            "number": { "type": ["integer", "null"], "description": "Null for a draft." },
            "displayNumber": { "type": ["string", "null"], "description": "As printed, in the instance's number format when finalized, e.g. \"INV-0008\"; null for a draft." },
            "issueDate": { "type": ["string", "null"], "description": "YYYY-MM-DD; null for a draft." },
            "dueDate": { "type": ["string", "null"], "description": "YYYY-MM-DD; null for a draft." },
            "paidDate": { "type": ["string", "null"], "description": "YYYY-MM-DD the balance reached zero (payments and credit notes); null while anything is owed." },
            "overdue": { "type": "boolean" },
            "daysOverdue": { "type": ["integer", "null"] },
            "paidCents": { "type": "integer" },
            "creditedCents": { "type": "integer", "description": "Sum of its credit notes, GST-inclusive." },
            "balanceCents": { "type": "integer", "description": "total - credited - paid." },
            "sentAt": { "type": ["integer", "null"], "description": "Unix seconds send_invoice last mailed it." },
            "title": { "type": "string" },
            "reference": { "type": ["string", "null"], "description": "The reference printed: the invoice's own, else its project's." },
            "ownReference": { "type": ["string", "null"], "description": "The invoice's own reference (e.g. a PO number); null when it prints its project's." },
            "notes": { "type": ["string", "null"], "description": "Printed above the payment details." },
            "totalsProblem": { "type": ["string", "null"], "description": "Why this draft can't be finalized as it stands (its discounts outweigh its charges), else null." },
            "subtotalCents": { "type": "integer" },
            "gstCents": { "type": "integer" },
            "totalCents": { "type": "integer" },
            "currency": { "type": "string" },
            "createdAt": { "type": "integer" },
            "finalizedAt": { "type": ["integer", "null"] },
            "project": { "type": "object" },
            "brand": { "type": "object", "description": "The brand it goes out under." },
        },
    })
}

fn listing_schema(key: &str, item: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            key: { "type": "array", "items": item },
            "hasNextPage": { "type": "boolean" },
            "endCursor": { "type": ["string", "null"] },
        },
        "required": [key, "hasNextPage"],
    })
}

pub(super) fn wrap(key: &str, value: Value) -> Value {
    json!({ "type": "object", "properties": { key: value }, "required": [key] })
}

fn paging_props() -> Value {
    json!({
        "first": { "type": "integer", "minimum": 1, "maximum": MAX_PAGE_SIZE, "default": DEFAULT_PAGE_SIZE },
        "after": { "type": "string", "description": "`endCursor` from the previous page." },
    })
}

pub fn catalogue() -> Vec<Value> {
    let item_input = json!({
        "date": { "type": "string", "description": "YYYY-MM-DD." },
        "description": { "type": "string", "description": "Multi-line; lines starting `* ` or `- ` print as bullets." },
        "quantity": { "type": "string", "description": "Decimal, at most 2 decimal places, > 0 and <= 1,000,000. e.g. \"1.5\"." },
        "unitPriceCents": { "type": "integer", "description": "GST-exclusive price in cents, 0 to 1,000,000,000. Optional for a CHARGE: a new item takes its project's defaultUnitPriceCents; an update keeps the current price. For a DISCOUNT, the amount it takes off (required, above 0)." },
        "gstFree": { "type": "boolean", "default": false, "description": "No GST on this line even when the business is GST-registered. On a DISCOUNT: it comes off the GST-free lines rather than the taxable ones." },
        "unit": { "type": "string", "description": "What the quantity counts, printed after it: e.g. \"hrs\", \"ea\". Optional; not on a DISCOUNT." },
        "kind": { "type": "string", "enum": ["CHARGE", "DISCOUNT"], "default": "CHARGE", "description": "DISCOUNT is a fixed amount taken off the invoice: quantity must be \"1\" and unitPriceCents is the amount off. It prints and counts as a negative line." },
    });
    let mut update_item_props = item_input.clone();
    update_item_props["id"] = json!({ "type": "string" });
    // Lines entered directly on a draft (`newItems` on create_invoice and
    // add_invoice_items): create_billable_item's fields, minus the project.
    let new_items_prop = json!({
        "type": "array",
        "description": "Lines to enter directly on the invoice, each created already on it             (they never sit in the project's UNBILLED pool) — no need to create_billable_item             first. Same fields and rules as create_billable_item: an omitted unitPriceCents on             a CHARGE takes the project's default rate. Refused for an archived project.",
        "items": {
            "type": "object",
            "properties": item_input.clone(),
            "required": ["date", "description", "quantity"],
        },
    });
    let expense_props = json!({
        "projectId": { "type": "string", "description": "Optional — omit for an expense not tied to a project." },
        "brandId": { "type": "string", "description": "The brand it counts toward (from list_brands); omit for the default brand. Usually its project's brand." },
        "date": { "type": "string", "description": "YYYY-MM-DD." },
        "category": { "type": "string", "enum": EXPENSE_CATEGORIES },
        "description": { "type": "string", "description": "Optional for a purchase; the business purpose of a VEHICLE_KM trip (required there)." },
        "supplier": { "type": "string", "description": "Purchases only (required there)." },
        "amountCents": { "type": "integer", "description": "Purchases only: GST-inclusive cents paid, 1 to 1,000,000,000." },
        "gstCents": { "type": "integer", "description": "Purchases only: GST included in amountCents (usually amount / 11). Omit if GST-free." },
        "businessUsePercent": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Purchases only: the share that was for the business; default 100." },
        "gstNotClaimable": { "type": "boolean", "default": false, "description": "Purchases only: GST was paid but can't be claimed back (entertainment, or bought before GST registration)." },
        "asset": { "type": "boolean", "default": false, "description": "Purchases only: a depreciating asset — something durable (laptop, tool, desk; typically over $300), not a running cost. Kept out of expense totals and listed for the accountant to write off or depreciate; a G10 capital purchase on the BAS." },
        "distanceKm": { "type": "string", "description": "VEHICLE_KM only: km, at most 1 decimal place, up to 5000. e.g. \"12.5\"." },
    });
    let mut create_expense_props = expense_props.clone();
    create_expense_props["instanceId"] = json!({ "type": "string" });
    let mut update_expense_props = expense_props;
    update_expense_props["id"] = json!({ "type": "string" });

    vec![
        json!({
            "name": "list_brands",
            "title": "List brands",
            "description": "List the brands (names the business invoices under — e.g. the \
                owner's legal name and a registered business name, same ABN) of a FINANCE \
                instance: the default brand (id \"default\", the instance's own finance \
                settings) first, then the others. A project's brand decides the seller name \
                its invoices print; reports and lists can be filtered by brand. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": { "instanceId": { "type": "string" } },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("brands", json!({ "type": "array", "items": brand_schema() })),
            "annotations": { "title": "List brands", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "list_clients",
            "title": "List clients",
            "description": "List the clients (who the business bills: name, ABN, address, email, \
                payment terms) of a FINANCE instance, sorted by name. Every project belongs to \
                one client, and its invoices bill that client. Archived clients are hidden \
                unless `includeArchived` is true. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "includeArchived": { "type": "boolean", "default": false },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("clients", json!({ "type": "array", "items": client_schema() })),
            "annotations": { "title": "List clients", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "create_client",
            "title": "Create client",
            "description": "Create a client in a FINANCE instance. `name` is required and prints \
                as the invoice's \"Invoice to\", with `abn` and `address`; `email` is where \
                send_invoice mails by default; `paymentTermsDays` (0-365) overrides the \
                instance's terms. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "name": { "type": "string" },
                    "abn": { "type": "string" },
                    "address": { "type": "string" },
                    "email": { "type": "string" },
                    "paymentTermsDays": { "type": "integer" },
                },
                "required": ["instanceId", "name"],
            },
            "outputSchema": wrap("client", client_schema()),
            "annotations": { "title": "Create client", "idempotentHint": false },
        }),
        json!({
            "name": "update_client",
            "title": "Update client",
            "description": "Change a client. Only the fields you pass change; an empty string \
                clears an optional one, and `paymentTermsDays: null` reverts to the instance's \
                terms. `archived` true hides it from new projects. Draft invoices of its \
                projects pick up the change; finalized ones were frozen and don't.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "abn": { "type": "string" },
                    "address": { "type": "string" },
                    "email": { "type": "string" },
                    "paymentTermsDays": { "type": ["integer", "null"] },
                    "archived": { "type": "boolean" },
                },
                "required": ["id"],
            },
            "outputSchema": wrap("client", client_schema()),
            "annotations": { "title": "Update client", "idempotentHint": true },
        }),
        json!({
            "name": "list_projects",
            "title": "List projects",
            "description": "List the projects (jobs, each billed to one client) in a FINANCE \
                instance you are a member of, sorted by name. Archived projects are hidden \
                unless `includeArchived` is true. Get `instanceId` from `whoami` (only \
                instances of kind FINANCE apply). Finance tools send no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "includeArchived": { "type": "boolean", "default": false },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("projects", json!({ "type": "array", "items": project_schema() })),
            "annotations": { "title": "List projects", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "create_project",
            "title": "Create project",
            "description": "Create a project in a FINANCE instance: a job billable items and \
                invoices are grouped under, billed to one client (`clientId`, from list_clients \
                — create the client first if it's new). `name` and `clientId` are required.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "clientId": { "type": "string" },
                    "name": { "type": "string" },
                    "reference": { "type": "string", "description": "e.g. a site address; prints on its invoices unless an invoice sets its own." },
                    "defaultUnitPriceCents": { "type": "integer", "description": "GST-exclusive rate new items get when they name no price." },
                    "brandId": { "type": "string", "description": "The brand its invoices go out under (from list_brands); omit for the default brand." },
                },
                "required": ["instanceId", "clientId", "name"],
            },
            "outputSchema": wrap("project", project_schema()),
            "annotations": { "title": "Create project", "idempotentHint": false },
        }),
        json!({
            "name": "update_project",
            "title": "Update project",
            "description": "Change a project. Only the fields you pass change; the rest keep \
                their current value. Set `archived` to true to retire a project (an archived \
                project takes no new billable items), false to restore it. Already-finalized \
                invoices are unaffected: they were frozen when finalized.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "clientId": { "type": "string", "description": "Move it to another client; changes its drafts, never a finalized invoice." },
                    "name": { "type": "string" },
                    "reference": { "type": "string", "description": "Empty string clears it." },
                    "defaultUnitPriceCents": { "type": ["integer", "null"], "description": "null clears it." },
                    "brandId": { "type": "string", "description": "Move it to this brand (from list_brands; \"default\" for the default brand). Changes its drafts, never a finalized invoice." },
                    "archived": { "type": "boolean" },
                },
                "required": ["id"],
            },
            "outputSchema": wrap("project", project_schema()),
            "annotations": { "title": "Update project", "idempotentHint": true },
        }),
        json!({
            "name": "list_billable_items",
            "title": "List billable items",
            "description": "List billable items (work to be invoiced) in a FINANCE instance, \
                newest first, optionally for one project. `filter`: UNBILLED (not on any \
                invoice yet — what you can put on a new invoice), BILLED (on a draft or \
                finalized invoice) or ALL. Each item's `status` is UNBILLED, DRAFT or INVOICED. \
                Results are paged: pass `endCursor` as `after` for the next page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "projectId": { "type": "string" },
                    "filter": { "type": "string", "enum": ["ALL", "UNBILLED", "BILLED"], "default": "ALL" },
                    "first": paging_props()["first"].clone(),
                    "after": paging_props()["after"].clone(),
                },
                "required": ["instanceId"],
            },
            "outputSchema": listing_schema("items", item_schema()),
            "annotations": { "title": "List billable items", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "create_billable_item",
            "title": "Create billable item",
            "description": "Record a unit of billable work against a project (it stays UNBILLED \
                until put on an invoice), or a fixed-amount DISCOUNT to put on an invoice with \
                it. The amount is computed for you: quantity x unit price, rounded half-up to \
                the cent (negative for a discount). Refused for an archived project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "projectId": { "type": "string" },
                    "kind": item_input["kind"].clone(),
                    "date": item_input["date"].clone(),
                    "description": item_input["description"].clone(),
                    "quantity": item_input["quantity"].clone(),
                    "unit": item_input["unit"].clone(),
                    "unitPriceCents": item_input["unitPriceCents"].clone(),
                    "gstFree": item_input["gstFree"].clone(),
                },
                "required": ["projectId", "date", "description", "quantity"],
            },
            "outputSchema": wrap("item", item_schema()),
            "annotations": { "title": "Create billable item", "idempotentHint": false },
        }),
        json!({
            "name": "update_billable_item",
            "title": "Update billable item",
            "description": "Replace a billable item's kind, date, description, quantity, unit, \
                unit price and GST-free flag (a full replace: an omitted gstFree becomes false, \
                an omitted unit is cleared, an omitted kind is CHARGE; an omitted \
                unitPriceCents keeps the current price). Refused if the item is on a FINALIZED \
                invoice; an item on a draft invoice can still be edited and the draft updates.",
            "inputSchema": {
                "type": "object",
                "properties": update_item_props,
                "required": ["id", "date", "description", "quantity"],
            },
            "outputSchema": wrap("item", item_schema()),
            "annotations": { "title": "Update billable item", "idempotentHint": true },
        }),
        json!({
            "name": "delete_billable_item",
            "title": "Delete billable item",
            "description": "Permanently delete a billable item. Refused if it is on any invoice, \
                draft or finalized — remove it from the draft first. Deleting an item made by \
                rebill_expense frees that expense to be re-billed.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
            },
            "outputSchema": wrap("deletedId", json!({ "type": "string" })),
            "annotations": { "title": "Delete billable item", "destructiveHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "list_expenses",
            "title": "List expenses",
            "description": "List expenses (money the business spent, and cents-per-km vehicle \
                trips) in a FINANCE instance, newest first, optionally for one project and/or \
                one `category`. Results are paged: pass `endCursor` as `after` for the next page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "projectId": { "type": "string" },
                    "category": { "type": "string", "enum": EXPENSE_CATEGORIES },
                    "brandId": { "type": "string", "description": BRAND_FILTER_DESCRIPTION },
                    "first": paging_props()["first"].clone(),
                    "after": paging_props()["after"].clone(),
                },
                "required": ["instanceId"],
            },
            "outputSchema": listing_schema("expenses", expense_schema()),
            "annotations": { "title": "List expenses", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "create_expense",
            "title": "Create expense",
            "description": EXPENSE_WRITE_DESCRIPTION,
            "inputSchema": {
                "type": "object",
                "properties": create_expense_props,
                "required": ["instanceId", "date", "category"],
            },
            "outputSchema": wrap("expense", expense_schema()),
            "annotations": { "title": "Create expense", "idempotentHint": false },
        }),
        json!({
            "name": "update_expense",
            "title": "Update expense",
            "description": format!(
                "Replace an expense (a full replace: pass every field it should keep — an \
                 omitted projectId, gstCents or description is cleared, and an omitted brandId \
                 means the default brand). {EXPENSE_WRITE_DESCRIPTION}"
            ),
            "inputSchema": {
                "type": "object",
                "properties": update_expense_props,
                "required": ["id", "date", "category"],
            },
            "outputSchema": wrap("expense", expense_schema()),
            "annotations": { "title": "Update expense", "idempotentHint": true },
        }),
        json!({
            "name": "delete_expense",
            "title": "Delete expense",
            "description": "Permanently delete an expense. Refused while it is re-billed (delete \
                its billable item first).",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
            },
            "outputSchema": wrap("deletedId", json!({ "type": "string" })),
            "annotations": { "title": "Delete expense", "destructiveHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "create_expense_receipt_upload",
            "title": "Start a receipt upload",
            "description": format!(
                "Step 1 of attaching a receipt file to an expense in a FINANCE instance. \
                 Returns `uploadUrl`, a presigned URL that EXPIRES IN {} MINUTES, and the \
                 `key` to pass to attach_expense_receipt. Upload the file yourself with an \
                 HTTP PUT to `uploadUrl`: the raw file bytes as the body and a `Content-Type` \
                 header exactly equal to the `contentType` you gave here (the URL is signed \
                 for it, so a different header is rejected). Then call attach_expense_receipt \
                 (step 2) — an upload isn't on the expense until it's attached. `contentType` \
                 must be one of the listed types, and is checked again on attach; the file must \
                 be at most 20 MB, and an expense holds at most {} receipts. If the URL has \
                 expired, call this again for a new one. Sends no email.",
                RECEIPT_UPLOAD_EXPIRY_SECS / 60,
                crate::db::MAX_EXPENSE_RECEIPTS
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "expenseId": { "type": "string" },
                    "filename": { "type": "string", "description": "The file's name, e.g. \"2026-10-27_jb-hifi.pdf\". Unsafe characters are replaced." },
                    "contentType": { "type": "string", "enum": RECEIPT_CONTENT_TYPES },
                },
                "required": ["expenseId", "filename", "contentType"],
            },
            "outputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Pass to attach_expense_receipt." },
                    "uploadUrl": { "type": "string", "description": "PUT the file here." },
                    "method": { "type": "string" },
                    "headers": { "type": "object", "description": "Headers the PUT must send." },
                    "expiresInSeconds": { "type": "integer" },
                },
            },
            "annotations": { "title": "Start a receipt upload", "idempotentHint": false, "openWorldHint": false },
        }),
        json!({
            "name": "attach_expense_receipt",
            "title": "Attach an uploaded receipt",
            "description": "Step 2 of attaching a receipt: after PUTting the file to the \
                `uploadUrl` from create_expense_receipt_upload, attach it to the expense with \
                the returned `key` and the same `contentType`. Adds it to the expense's \
                receipts (it doesn't replace earlier ones). Refused if the file \
                hasn't been uploaded (or the URL expired before it was), is over 20 MB, its \
                `contentType` isn't one of the listed types, the key came from a different \
                expense, or it's already attached. Removing a receipt is done in the web app. \
                Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "expenseId": { "type": "string" },
                    "key": { "type": "string", "description": "From create_expense_receipt_upload." },
                    "contentType": { "type": "string", "enum": RECEIPT_CONTENT_TYPES },
                },
                "required": ["expenseId", "key", "contentType"],
            },
            "outputSchema": wrap("expense", expense_schema()),
            "annotations": { "title": "Attach an uploaded receipt", "idempotentHint": false },
        }),
        json!({
            "name": "get_vehicle_km_summary",
            "title": "Vehicle km this financial year",
            "description": "Your own cents-per-km vehicle trips (VEHICLE_KM expenses) in an \
                FINANCE instance for one Australian financial year, against the ATO cap of \
                5,000 business km per car. `financialYear` is the year it starts in (2026 = \
                1 July 2026 to 30 June 2027); defaults to the current one. Informational: \
                nothing stops a trip past the cap.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "financialYear": { "type": "integer" },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("summary", json!({
                "type": "object",
                "properties": {
                    "financialYear": { "type": "integer" },
                    "financialYearLabel": { "type": "string", "description": "e.g. \"2026–27\"." },
                    "totalKm": { "type": "string" },
                    "capKm": { "type": "integer" },
                    "rateCentsPerKm": { "type": ["integer", "null"] },
                },
            })),
            "annotations": { "title": "Vehicle km this financial year", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "list_invoices",
            "title": "List invoices",
            "description": "List invoices in a FINANCE instance, newest first, optionally for \
                one project. `filter`: DRAFT, UNPAID (finalized, something still owed), OVERDUE \
                (unpaid and past its due date), PAID or ALL. \
                Summaries only — use `get_invoice` for the lines and seller/bill-to detail. \
                Results are paged: pass `endCursor` as `after` for the next page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "projectId": { "type": "string" },
                    "filter": { "type": "string", "enum": ["ALL", "DRAFT", "UNPAID", "OVERDUE", "PAID"], "default": "ALL" },
                    "brandId": { "type": "string", "description": BRAND_FILTER_DESCRIPTION },
                    "first": paging_props()["first"].clone(),
                    "after": paging_props()["after"].clone(),
                },
                "required": ["instanceId"],
            },
            "outputSchema": listing_schema("invoices", invoice_schema()),
            "annotations": { "title": "List invoices", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "get_invoice",
            "title": "Get invoice",
            "description": "Fetch one invoice in full: totals, due date, payments, credit notes, \
                balance, the printed lines, seller and bill-to blocks, payment details, and its \
                current items. A FINALIZED invoice \
                shows exactly what was frozen when it was finalized; a DRAFT shows a live \
                preview that changes as items and settings change.",
            "inputSchema": {
                "type": "object",
                "properties": { "invoiceId": { "type": "string" } },
                "required": ["invoiceId"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Get invoice", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "create_invoice",
            "title": "Create draft invoice",
            "description": "Start a DRAFT invoice for a project, with its lines entered \
                directly (`newItems`), taken from the project's existing UNBILLED items \
                (`itemIds`, see `list_billable_items`), or both — at least one line in all, at \
                most 50. A draft has no number and can be freely changed or deleted (deleting \
                it returns its lines, new ones included, to UNBILLED); nothing is final until \
                `finalize_invoice`. Optional `reference` (e.g. the client's PO number, printed \
                in place of the project's) and `notes` (printed above the payment details). \
                Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "projectId": { "type": "string" },
                    "newItems": new_items_prop.clone(),
                    "itemIds": { "type": "array", "items": { "type": "string" }, "description": "Existing UNBILLED items of this project to put on the invoice." },
                    "reference": { "type": "string" },
                    "notes": { "type": "string" },
                },
                "required": ["projectId"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Create draft invoice", "idempotentHint": false },
        }),
        json!({
            "name": "update_invoice_details",
            "title": "Set a draft's reference and notes",
            "description": "Set a DRAFT invoice's own `reference` (e.g. a PO number, printed in \
                place of its project's) and `notes` (printed above the payment details). A full \
                replace: an omitted or empty one is cleared. Refused once finalized. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "reference": { "type": "string" },
                    "notes": { "type": "string" },
                },
                "required": ["invoiceId"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Set a draft's reference and notes", "idempotentHint": true },
        }),
        json!({
            "name": "add_invoice_items",
            "title": "Add items to a draft invoice",
            "description": "Add lines to a DRAFT invoice: new lines entered directly \
                (`newItems`), more of the project's UNBILLED items (`itemIds`), or both. To \
                change a line already on the draft use update_billable_item; to take one off, \
                remove_invoice_items. Refused on a finalized invoice. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "newItems": new_items_prop,
                    "itemIds": { "type": "array", "items": { "type": "string" }, "description": "Existing UNBILLED items of the invoice's project to attach." },
                },
                "required": ["invoiceId"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            // Not idempotent: each call with `newItems` creates new lines.
            "annotations": { "title": "Add items to a draft invoice", "idempotentHint": false },
        }),
        json!({
            "name": "remove_invoice_items",
            "title": "Remove items from a draft invoice",
            "description": "Detach items from a DRAFT invoice; they go back to UNBILLED. Removing \
                every item leaves an empty draft, which can't be finalized. Refused on a \
                finalized invoice.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "itemIds": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                },
                "required": ["invoiceId", "itemIds"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Remove items from a draft invoice", "idempotentHint": true },
        }),
        json!({
            "name": "delete_invoice",
            "title": "Delete draft invoice",
            "description": "Delete a DRAFT invoice outright; its items go back to UNBILLED. A \
                finalized invoice can never be deleted.",
            "inputSchema": {
                "type": "object",
                "properties": { "invoiceId": { "type": "string" } },
                "required": ["invoiceId"],
            },
            "outputSchema": wrap("deletedId", json!({ "type": "string" })),
            "annotations": { "title": "Delete draft invoice", "destructiveHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "finalize_invoice",
            "title": "Finalize invoice",
            "description": "**IRREVERSIBLE.** Finalize a DRAFT invoice: assigns the next invoice \
                number, freezes everything it prints (seller, bill-to, lines, totals, currency, \
                payment details) and locks its items. There is no void and no un-finalize, and \
                the number cannot be reused. Requires the instance's finance settings to \
                already have a business name. `issueDate` (YYYY-MM-DD) is required: confirm it \
                with the user rather than guessing. Only do this when the user has explicitly \
                asked to finalize this specific invoice; check it first with `get_invoice`.\n\n\
                Importing an existing invoice: give its original `issueDate` (past dates are \
                fine) and its original `number`. `number` is owner-only and may be any number \
                no invoice in the instance already has, in any order; a used one is refused and \
                leaves the invoice a draft. Automatic numbering carries on after the highest \
                number used. Without `number`, the next number in sequence is used. The number \
                prints in the instance's CURRENT number format (prefix and padding), and the \
                seller details, GST registration and payment text printed are the instance's \
                CURRENT finance settings — set them to what the original invoice showed before \
                importing it. Refused while its discounts outweigh its charges. \
                `dueDate` defaults to issueDate + the client's (else the instance's) payment \
                terms. A mistake is corrected afterwards with issue_credit_note. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "issueDate": { "type": "string", "description": "YYYY-MM-DD; may be in the past." },
                    "number": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Owner-only: use exactly this invoice number (e.g. 8 for \"INV-008\") \
                            instead of the next in sequence. For importing existing invoices; omit otherwise.",
                    },
                    "dueDate": { "type": "string", "description": "YYYY-MM-DD, on or after issueDate. Optional." },
                },
                "required": ["invoiceId", "issueDate"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Finalize invoice", "destructiveHint": true, "idempotentHint": false },
        }),
        json!({
            "name": "set_invoice_paid",
            "title": "Set invoice paid date",
            "description": "Mark a FINALIZED invoice paid in full on `paidDate` (YYYY-MM-DD) — \
                records one payment of its whole remaining balance — or remove every recorded \
                payment by omitting `paidDate`. For part-payments use record_invoice_payment. \
                Refused on a draft.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "paidDate": { "type": "string", "description": "YYYY-MM-DD; omit to mark unpaid." },
                },
                "required": ["invoiceId"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Set invoice paid date", "idempotentHint": true },
        }),
        json!({
            "name": "get_invoice_pdf_url",
            "title": "Get invoice PDF link",
            "description": "Get a time-limited download link for an invoice's PDF. A finalized \
                invoice's is rendered from exactly what was frozen at finalization; a draft's \
                shows its current content with DRAFT stamped across every page, for review \
                only — it is not an invoice to send. \
                The link is a presigned URL: hand it to the user, don't try to fetch it.",
            "inputSchema": {
                "type": "object",
                "properties": { "invoiceId": { "type": "string" } },
                "required": ["invoiceId"],
            },
            "outputSchema": wrap("url", json!({ "type": "string" })),
            "annotations": { "title": "Get invoice PDF link", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "get_tax_workbook_url",
            "title": "Get tax-year workbook link",
            "description": "Get a time-limited download link for a FINANCE instance's tax-year \
                workbook (.xlsx) for its accountant: one Australian financial year \
                (`financialYear` is the year it starts in — 2025 is 1 July 2025 to 30 June 2026), \
                with a Summary of income, cost of sales and expenses by the lines of the ATO's \
                Business and professional items schedule, and sheets itemising sales, payments, \
                credit notes, debtors at 30 June, expenses, assets and vehicle km. `basis` (default \
                CASH) decides whether income counts when paid or when invoiced. Covers the whole \
                business (every brand). A guide for the accountant, not tax advice. \
                The link is a presigned URL: hand it to the user, don't try to fetch it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "financialYear": { "type": "integer", "description": "The calendar year the financial year starts in, e.g. 2025 for FY 2025-26." },
                    "basis": { "type": "string", "enum": ["CASH", "ACCRUAL"], "default": "CASH" },
                },
                "required": ["instanceId", "financialYear"],
            },
            "outputSchema": wrap("url", json!({ "type": "string" })),
            "annotations": { "title": "Get tax-year workbook link", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "record_invoice_payment",
            "title": "Record invoice payment",
            "description": "Record money received against a FINALIZED invoice: `amountCents` \
                (GST-inclusive, no more than the balance owing) on `date` (YYYY-MM-DD), with an \
                optional `note`. The invoice becomes PAID when its balance reaches zero. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "date": { "type": "string" },
                    "amountCents": { "type": "integer" },
                    "note": { "type": "string" },
                },
                "required": ["invoiceId", "date", "amountCents"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Record invoice payment", "idempotentHint": false },
        }),
        json!({
            "name": "delete_invoice_payment",
            "title": "Delete invoice payment",
            "description": "Remove one recorded payment (get its id from get_invoice's \
                `payments`). The invoice goes back to UNPAID if anything is then owed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "paymentId": { "type": "string" },
                },
                "required": ["invoiceId", "paymentId"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Delete invoice payment", "destructiveHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "send_invoice",
            "title": "Email invoice to client",
            "description": "**SENDS EMAIL to the client, which cannot be unsent.** Email a \
                FINALIZED invoice with its PDF attached: to `to` (default: the project's client \
                email) and `cc`, at most 10 addresses, with an optional covering `message`. It \
                comes from the business name with replies going to the business email. Can be \
                sent again as a reminder. Only do this when the user has asked to send this \
                specific invoice, and confirm the recipients with them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "to": { "type": "array", "items": { "type": "string" } },
                    "cc": { "type": "array", "items": { "type": "string" } },
                    "message": { "type": "string" },
                },
                "required": ["invoiceId"],
            },
            "outputSchema": wrap("invoice", invoice_schema()),
            "annotations": { "title": "Email invoice to client", "destructiveHint": false, "idempotentHint": false, "openWorldHint": true },
        }),
        json!({
            "name": "issue_credit_note",
            "title": "Issue credit note",
            "description": "**IRREVERSIBLE.** Issue a credit note (an \"Adjustment Note\" for a \
                tax invoice) against a FINALIZED invoice — the only way to correct one. It gets \
                the next credit-note number (or, owner-only, exactly `number`, for importing an \
                existing credit note — any number not already used) and can never be edited or \
                deleted. `lines` are GST-exclusive \
                amounts to credit ({description, amountCents, gstFree}); omit them to credit the \
                whole invoice (only while nothing has been credited yet). GST is added at the \
                invoice's own rate. The credit can't exceed what's left uncredited; it reduces \
                the invoice's balance and marks it PAID if that reaches zero. `issueDate` and \
                `reason` are required: confirm them with the user. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "invoiceId": { "type": "string" },
                    "issueDate": { "type": "string", "description": "YYYY-MM-DD, not before the invoice's issue date." },
                    "reason": { "type": "string", "description": "Printed on the credit note." },
                    "number": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Owner-only: use exactly this credit-note number instead of the next \
                            in sequence. For importing existing credit notes; omit otherwise.",
                    },
                    "lines": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "description": { "type": "string" },
                                "amountCents": { "type": "integer" },
                                "gstFree": { "type": "boolean" },
                            },
                            "required": ["description", "amountCents"],
                        },
                    },
                },
                "required": ["invoiceId", "issueDate", "reason"],
            },
            "outputSchema": wrap("creditNote", credit_note_schema()),
            "annotations": { "title": "Issue credit note", "destructiveHint": true, "idempotentHint": false },
        }),
        json!({
            "name": "list_credit_notes",
            "title": "List credit notes",
            "description": "List credit notes in a FINANCE instance, newest first, optionally \
                for one invoice. Paged: pass `endCursor` as `after` for the next page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "invoiceId": { "type": "string" },
                    "brandId": { "type": "string", "description": BRAND_FILTER_DESCRIPTION },
                    "first": paging_props()["first"].clone(),
                    "after": paging_props()["after"].clone(),
                },
                "required": ["instanceId"],
            },
            "outputSchema": listing_schema("creditNotes", credit_note_schema()),
            "annotations": { "title": "List credit notes", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "get_credit_note_pdf_url",
            "title": "Get credit note PDF link",
            "description": "Get a time-limited download link for a credit note's PDF. Hand it to \
                the user; don't fetch it.",
            "inputSchema": {
                "type": "object",
                "properties": { "creditNoteId": { "type": "string" } },
                "required": ["creditNoteId"],
            },
            "outputSchema": wrap("url", json!({ "type": "string" })),
            "annotations": { "title": "Get credit note PDF link", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "send_credit_note",
            "title": "Email credit note to client",
            "description": "**SENDS EMAIL to the client, which cannot be unsent.** send_invoice \
                for a credit note: emails it with its PDF to `to` (default: the project's client \
                email) and `cc`. Only when the user has asked; confirm the recipients.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "creditNoteId": { "type": "string" },
                    "to": { "type": "array", "items": { "type": "string" } },
                    "cc": { "type": "array", "items": { "type": "string" } },
                    "message": { "type": "string" },
                },
                "required": ["creditNoteId"],
            },
            "outputSchema": wrap("creditNote", credit_note_schema()),
            "annotations": { "title": "Email credit note to client", "destructiveHint": false, "idempotentHint": false, "openWorldHint": true },
        }),
        json!({
            "name": "rebill_expense",
            "title": "Re-bill expense to client",
            "description": "Pass an expense on to its project's client: creates an UNBILLED \
                billable item for the expense's cost (ex GST when the business claims the GST back; \
                 the full amount when it isn't registered for GST) plus `markupPercent` (default \
                0), dated like the expense and linked to it so it can't be billed twice. \
                `description` defaults to the category and supplier. Refused for an expense \
                with no project or one already re-billed. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "expenseId": { "type": "string" },
                    "markupPercent": { "type": "string", "description": "e.g. \"10\" or \"12.5\"; 0-1000." },
                    "description": { "type": "string" },
                    "gstFree": { "type": "boolean", "default": false },
                },
                "required": ["expenseId"],
            },
            "outputSchema": wrap("item", item_schema()),
            "annotations": { "title": "Re-bill expense to client", "idempotentHint": false },
        }),
        json!({
            "name": "get_gst_report",
            "title": "GST / BAS report",
            "description": "The BAS figures for a FINANCE instance over `from`..`to` \
                (YYYY-MM-DD, at most two years): G1 total sales and 1A GST on sales (from \
                finalized invoices and credit notes by issue date for ACCRUAL, or from payments \
                received for CASH, with GST apportioned per payment), G11 non-capital purchases (the \
                business share of each purchase; vehicle trips aren't purchases), G10 capital \
                purchases (expenses marked as assets) and 1B GST on \
                purchases (only the claimable part) from expenses by date. Figures are in cents. Informational — check \
                with an accountant before lodging.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "basis": { "type": "string", "enum": ["CASH", "ACCRUAL"] },
                    "brandId": { "type": "string", "description": BRAND_FILTER_DESCRIPTION },
                },
                "required": ["instanceId", "from", "to", "basis"],
            },
            "outputSchema": wrap("report", json!({ "type": "object" })),
            "annotations": { "title": "GST / BAS report", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "get_receivables",
            "title": "Aged receivables",
            "description": "What clients owe a FINANCE instance: the outstanding total, \
                bucketed by days past due (current, 1-30, 31-60, 61-90, over 90), the total per \
                client, and every invoice with a balance, most overdue first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "brandId": { "type": "string", "description": BRAND_FILTER_DESCRIPTION },
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("receivables", json!({ "type": "object" })),
            "annotations": { "title": "Aged receivables", "readOnlyHint": true, "idempotentHint": true },
        }),
        json!({
            "name": "export_csv",
            "title": "Export CSV",
            "description": "A CSV export for an accountant over `from`..`to` (YYYY-MM-DD, at \
                most two years): INVOICES (by issue date), CREDIT_NOTES, PAYMENTS (by payment \
                date) or EXPENSES (by date). Returns the CSV text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "kind": { "type": "string", "enum": ["INVOICES", "CREDIT_NOTES", "PAYMENTS", "EXPENSES"] },
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "brandId": { "type": "string", "description": BRAND_FILTER_DESCRIPTION },
                },
                "required": ["instanceId", "kind", "from", "to"],
            },
            "outputSchema": wrap("csv", json!({ "type": "string" })),
            "annotations": { "title": "Export CSV", "readOnlyHint": true, "idempotentHint": true },
        }),
    ]
}

pub(super) fn string_arg<'a>(arguments: &'a Value, name: &str) -> Option<&'a str> {
    arguments.get(name).and_then(Value::as_str)
}

/// An optional whole-number `number` argument (`finalize_invoice`,
/// `issue_credit_note`).
fn number_arg(arguments: &Value) -> Result<Option<i32>, ToolOutcome> {
    match arguments.get("number") {
        None | Some(Value::Null) => Ok(None),
        Some(n) => n
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| ToolOutcome::error("number must be a whole number")),
    }
}

/// A decimal quantity, accepted as a string (preferred) or a JSON number. Only
/// the text is forwarded: the server does all the parsing and rounding.
fn quantity_arg(arguments: &Value) -> Option<String> {
    match arguments.get("quantity")? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `create_invoice`'s and `add_invoice_items`' lines: `itemIds` (existing
/// items, possibly none) and `newItems` (each a `BillableItemInput`). The
/// server enforces "at least one line"; this only rejects a new item missing
/// a required field, naming it, before the GraphQL call would.
fn invoice_lines_args(arguments: &Value) -> Result<(Vec<String>, Vec<Value>), ToolOutcome> {
    let item_ids = id_list(arguments, "itemIds").unwrap_or_default();
    let mut new_items = Vec::new();
    if let Some(lines) = arguments.get("newItems").and_then(Value::as_array) {
        for (i, line) in lines.iter().enumerate() {
            let (Some(_), Some(_), Some(quantity)) = (
                string_arg(line, "date"),
                string_arg(line, "description"),
                quantity_arg(line),
            ) else {
                return Err(missing_argument(&format!(
                    "newItems[{i}].date/description/quantity"
                )));
            };
            new_items.push(item_input(line, quantity));
        }
    }
    Ok((item_ids, new_items))
}

fn id_list(arguments: &Value, name: &str) -> Option<Vec<String>> {
    let items: Vec<String> = arguments
        .get(name)?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    (!items.is_empty()).then_some(items)
}

/// Move a mutation's root field to the tool's documented output key.
pub(super) fn rename(result: Result<Value, Vec<String>>, from: &str, to: &str) -> ToolOutcome {
    result
        .map(|mut data| json!({ to: data[from].take() }))
        .into()
}

/// A connection's nodes + paging info, under `key`.
fn unwrap_connection(result: Result<Value, Vec<String>>, from: &str, key: &str) -> ToolOutcome {
    result
        .map(|data| {
            let conn = &data[from];
            let nodes: Vec<Value> = conn["edges"]
                .as_array()
                .map(|edges| edges.iter().map(|e| e["node"].clone()).collect())
                .unwrap_or_default();
            json!({
                key: nodes,
                "hasNextPage": conn["pageInfo"]["hasNextPage"],
                "endCursor": conn["pageInfo"]["endCursor"],
            })
        })
        .into()
}

fn page_size(arguments: &Value) -> i64 {
    arguments
        .get("first")
        .and_then(Value::as_i64)
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE)
}

/// `None` when `name` isn't one of this module's tools.
pub async fn dispatch<A>(
    ctx: &ToolContext<'_, A>,
    name: &str,
    arguments: &Value,
) -> Option<ToolOutcome>
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    Some(match name {
        "list_brands" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            // Reached through the caller's own memberships, so a non-member
            // (a superuser included) finds nothing — the same boundary as
            // every other tool.
            let doc = format!(
                "query McpBrands {{ me {{ memberships {{ instance {{ id kind \
                 brands {{ {BRAND_FIELDS} }} }} }} }} }}"
            );
            match ctx.run(&doc, json!({})).await {
                Err(e) => ToolOutcome::Error(e),
                Ok(mut data) => {
                    let found = data["me"]["memberships"].as_array_mut().and_then(|ms| {
                        ms.iter_mut()
                            .map(|m| m["instance"].take())
                            .find(|i| i["id"] == instance_id)
                    });
                    match found {
                        None => {
                            ToolOutcome::error("Instance not found (or you are not a member of it)")
                        }
                        Some(i) if i["kind"] != "FINANCE" => {
                            ToolOutcome::error("Brands apply to FINANCE instances only")
                        }
                        Some(mut i) => ToolOutcome::Ok(json!({ "brands": i["brands"].take() })),
                    }
                }
            }
        }
        "list_clients" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let doc = format!(
                "query McpClients($instanceId: ID!, $archived: Boolean!) {{ \
                 clients(instanceId: $instanceId, includeArchived: $archived) {{ {CLIENT_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({
                        "instanceId": instance_id,
                        "archived": arguments.get("includeArchived").and_then(Value::as_bool).unwrap_or(false),
                    }),
                )
                .await,
                "clients",
                "clients",
            )
        }
        "create_client" => {
            let (Some(instance_id), Some(client_name)) = (
                string_arg(arguments, "instanceId"),
                string_arg(arguments, "name"),
            ) else {
                return Some(missing_argument("instanceId/name"));
            };
            let doc = format!(
                "mutation McpCreateClient($instanceId: ID!, $input: ClientInput!) {{ \
                 createClient(instanceId: $instanceId, input: $input) {{ {CLIENT_FIELDS} }} }}"
            );
            let input = json!({
                "name": client_name,
                "abn": string_arg(arguments, "abn"),
                "address": string_arg(arguments, "address"),
                "email": string_arg(arguments, "email"),
                "paymentTermsDays": arguments.get("paymentTermsDays").and_then(Value::as_i64),
            });
            rename(
                ctx.run(&doc, json!({ "instanceId": instance_id, "input": input }))
                    .await,
                "createClient",
                "client",
            )
        }
        "update_client" => update_client(ctx, arguments).await,
        "list_projects" => list_projects(ctx, arguments).await,
        "create_project" => create_project(ctx, arguments).await,
        "update_project" => update_project(ctx, arguments).await,
        "list_billable_items" => list_items(ctx, arguments).await,
        "create_billable_item" => create_item(ctx, arguments).await,
        "update_billable_item" => update_item(ctx, arguments).await,
        "delete_billable_item" => {
            let Some(id) = string_arg(arguments, "id") else {
                return Some(missing_argument("id"));
            };
            rename(
                ctx.run(
                    "mutation McpDeleteItem($id: ID!) { deleteBillableItem(id: $id) }",
                    json!({ "id": id }),
                )
                .await,
                "deleteBillableItem",
                "deletedId",
            )
        }
        "list_expenses" => list_expenses(ctx, arguments).await,
        "create_expense" | "update_expense" => write_expense(ctx, name, arguments).await,
        "delete_expense" => {
            let Some(id) = string_arg(arguments, "id") else {
                return Some(missing_argument("id"));
            };
            rename(
                ctx.run(
                    "mutation McpDeleteExpense($id: ID!) { deleteExpense(id: $id) }",
                    json!({ "id": id }),
                )
                .await,
                "deleteExpense",
                "deletedId",
            )
        }
        "create_expense_receipt_upload" | "attach_expense_receipt" => {
            receipt_tool(ctx, name, arguments).await
        }
        "get_vehicle_km_summary" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            rename(
                ctx.run(
                    "query McpVehicleKm($instanceId: ID!, $financialYear: Int) { \
                     vehicleKmSummary(instanceId: $instanceId, financialYear: $financialYear) { \
                     financialYear financialYearLabel totalKm capKm rateCentsPerKm } }",
                    json!({
                        "instanceId": instance_id,
                        "financialYear": arguments.get("financialYear").and_then(Value::as_i64),
                    }),
                )
                .await,
                "vehicleKmSummary",
                "summary",
            )
        }
        "list_invoices" => list_invoices(ctx, arguments).await,
        "get_invoice" => {
            let Some(id) = string_arg(arguments, "invoiceId") else {
                return Some(missing_argument("invoiceId"));
            };
            let doc = format!(
                "query McpInvoice($id: ID!) {{ invoice(id: $id) {{ {INVOICE_DETAIL_FIELDS} }} }}"
            );
            match ctx.run(&doc, json!({ "id": id })).await {
                Err(e) => ToolOutcome::Error(e),
                // `null` for a missing id and a non-member alike.
                Ok(data) if data["invoice"].is_null() => ToolOutcome::error(
                    "Invoice not found (or you are not a member of its instance)",
                ),
                Ok(mut data) => ToolOutcome::Ok(json!({ "invoice": data["invoice"].take() })),
            }
        }
        "create_invoice" => {
            let Some(project_id) = string_arg(arguments, "projectId") else {
                return Some(missing_argument("projectId"));
            };
            let (item_ids, new_items) = match invoice_lines_args(arguments) {
                Ok(lines) => lines,
                Err(outcome) => return Some(outcome),
            };
            let doc = format!(
                "mutation McpCreateInvoice($projectId: ID!, $itemIds: [ID!]!, \
                 $newItems: [BillableItemInput!]!, $reference: String, $notes: String) {{ \
                 createInvoice(projectId: $projectId, itemIds: $itemIds, newItems: $newItems, \
                 reference: $reference, notes: $notes) {{ {INVOICE_DETAIL_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({
                        "projectId": project_id,
                        "itemIds": item_ids,
                        "newItems": new_items,
                        "reference": string_arg(arguments, "reference"),
                        "notes": string_arg(arguments, "notes"),
                    }),
                )
                .await,
                "createInvoice",
                "invoice",
            )
        }
        "update_invoice_details" => {
            let Some(invoice_id) = string_arg(arguments, "invoiceId") else {
                return Some(missing_argument("invoiceId"));
            };
            let doc = format!(
                "mutation McpInvoiceDetails($id: ID!, $reference: String, $notes: String) {{ \
                 updateInvoiceDetails(invoiceId: $id, reference: $reference, notes: $notes) \
                 {{ {INVOICE_DETAIL_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({
                        "id": invoice_id,
                        "reference": string_arg(arguments, "reference"),
                        "notes": string_arg(arguments, "notes"),
                    }),
                )
                .await,
                "updateInvoiceDetails",
                "invoice",
            )
        }
        "add_invoice_items" => {
            let Some(invoice_id) = string_arg(arguments, "invoiceId") else {
                return Some(missing_argument("invoiceId"));
            };
            let (item_ids, new_items) = match invoice_lines_args(arguments) {
                Ok(lines) => lines,
                Err(outcome) => return Some(outcome),
            };
            let doc = format!(
                "mutation McpAddInvoiceItems($invoiceId: ID!, $itemIds: [ID!]!, \
                 $newItems: [BillableItemInput!]!) {{ addInvoiceItems(invoiceId: $invoiceId, \
                 itemIds: $itemIds, newItems: $newItems) {{ {INVOICE_DETAIL_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({
                        "invoiceId": invoice_id,
                        "itemIds": item_ids,
                        "newItems": new_items,
                    }),
                )
                .await,
                "addInvoiceItems",
                "invoice",
            )
        }
        "remove_invoice_items" => {
            let (Some(invoice_id), Some(item_ids)) = (
                string_arg(arguments, "invoiceId"),
                id_list(arguments, "itemIds"),
            ) else {
                return Some(missing_argument("invoiceId/itemIds"));
            };
            let doc = format!(
                "mutation McpRemoveInvoiceItems($invoiceId: ID!, $itemIds: [ID!]!) {{ \
                 removeInvoiceItems(invoiceId: $invoiceId, itemIds: $itemIds) \
                 {{ {INVOICE_DETAIL_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({ "invoiceId": invoice_id, "itemIds": item_ids }),
                )
                .await,
                "removeInvoiceItems",
                "invoice",
            )
        }
        "delete_invoice" => {
            let Some(id) = string_arg(arguments, "invoiceId") else {
                return Some(missing_argument("invoiceId"));
            };
            rename(
                ctx.run(
                    "mutation McpDeleteInvoice($id: ID!) { deleteInvoice(invoiceId: $id) }",
                    json!({ "id": id }),
                )
                .await,
                "deleteInvoice",
                "deletedId",
            )
        }
        "finalize_invoice" => {
            let (Some(id), Some(date)) = (
                string_arg(arguments, "invoiceId"),
                string_arg(arguments, "issueDate"),
            ) else {
                return Some(missing_argument("invoiceId/issueDate"));
            };
            let number = match number_arg(arguments) {
                Ok(n) => n,
                Err(e) => return Some(e),
            };
            let doc = format!(
                "mutation McpFinalize($id: ID!, $date: String!, $number: Int, $due: String) {{ \
                 finalizeInvoice(invoiceId: $id, issueDate: $date, number: $number, dueDate: $due) \
                 {{ {INVOICE_DETAIL_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({
                        "id": id,
                        "date": date,
                        "number": number,
                        "due": string_arg(arguments, "dueDate"),
                    }),
                )
                .await,
                "finalizeInvoice",
                "invoice",
            )
        }
        "set_invoice_paid" => {
            let Some(id) = string_arg(arguments, "invoiceId") else {
                return Some(missing_argument("invoiceId"));
            };
            let doc = format!(
                "mutation McpPaid($id: ID!, $paid: String) {{ \
                 setInvoicePaid(invoiceId: $id, paidDate: $paid) {{ {INVOICE_SUMMARY_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({ "id": id, "paid": string_arg(arguments, "paidDate") }),
                )
                .await,
                "setInvoicePaid",
                "invoice",
            )
        }
        "get_invoice_pdf_url" => {
            let Some(id) = string_arg(arguments, "invoiceId") else {
                return Some(missing_argument("invoiceId"));
            };
            rename(
                ctx.run(
                    "mutation McpPdf($id: ID!) { downloadInvoicePdf(invoiceId: $id) }",
                    json!({ "id": id }),
                )
                .await,
                "downloadInvoicePdf",
                "url",
            )
        }
        "get_tax_workbook_url" => {
            let (Some(instance_id), Some(year)) = (
                string_arg(arguments, "instanceId"),
                arguments.get("financialYear").and_then(Value::as_i64),
            ) else {
                return Some(missing_argument("instanceId/financialYear"));
            };
            rename(
                ctx.run(
                    "mutation McpTaxWorkbook($i: ID!, $y: Int!, $basis: ReportBasisType!) { \
                     downloadTaxWorkbook(instanceId: $i, financialYear: $y, basis: $basis) }",
                    json!({
                        "i": instance_id,
                        "y": year,
                        "basis": string_arg(arguments, "basis").unwrap_or("CASH"),
                    }),
                )
                .await,
                "downloadTaxWorkbook",
                "url",
            )
        }
        "record_invoice_payment" => {
            let (Some(id), Some(date), Some(amount)) = (
                string_arg(arguments, "invoiceId"),
                string_arg(arguments, "date"),
                arguments.get("amountCents").and_then(Value::as_i64),
            ) else {
                return Some(missing_argument("invoiceId/date/amountCents"));
            };
            let doc = format!(
                "mutation McpPay($id: ID!, $input: RecordPaymentInput!) {{ \
                 recordInvoicePayment(invoiceId: $id, input: $input) {{ {INVOICE_DETAIL_FIELDS} }} }}"
            );
            let input = json!({ "date": date, "amountCents": amount, "note": string_arg(arguments, "note") });
            rename(
                ctx.run(&doc, json!({ "id": id, "input": input })).await,
                "recordInvoicePayment",
                "invoice",
            )
        }
        "delete_invoice_payment" => {
            let (Some(id), Some(payment_id)) = (
                string_arg(arguments, "invoiceId"),
                string_arg(arguments, "paymentId"),
            ) else {
                return Some(missing_argument("invoiceId/paymentId"));
            };
            let doc = format!(
                "mutation McpUnpay($id: ID!, $p: ID!) {{ \
                 deleteInvoicePayment(invoiceId: $id, paymentId: $p) {{ {INVOICE_DETAIL_FIELDS} }} }}"
            );
            rename(
                ctx.run(&doc, json!({ "id": id, "p": payment_id })).await,
                "deleteInvoicePayment",
                "invoice",
            )
        }
        "send_invoice" | "send_credit_note" => {
            let (arg, field, fields, out) = if name == "send_invoice" {
                (
                    "invoiceId",
                    "sendInvoice",
                    INVOICE_SUMMARY_FIELDS,
                    "invoice",
                )
            } else {
                (
                    "creditNoteId",
                    "sendCreditNote",
                    CREDIT_NOTE_FIELDS,
                    "creditNote",
                )
            };
            let Some(id) = string_arg(arguments, arg) else {
                return Some(missing_argument(arg));
            };
            let input = json!({
                "to": id_list(arguments, "to").unwrap_or_default(),
                "cc": id_list(arguments, "cc").unwrap_or_default(),
                "message": string_arg(arguments, "message"),
            });
            let doc = format!(
                "mutation McpSend($id: ID!, $input: SendDocumentInput) {{ \
                 {field}({arg}: $id, input: $input) {{ {fields} }} }}"
            );
            rename(
                ctx.run(&doc, json!({ "id": id, "input": input })).await,
                field,
                out,
            )
        }
        "issue_credit_note" => {
            let (Some(id), Some(date), Some(reason)) = (
                string_arg(arguments, "invoiceId"),
                string_arg(arguments, "issueDate"),
                string_arg(arguments, "reason"),
            ) else {
                return Some(missing_argument("invoiceId/issueDate/reason"));
            };
            let doc = format!(
                "mutation McpCredit($id: ID!, $input: CreditNoteInput!) {{ \
                 issueCreditNote(invoiceId: $id, input: $input) {{ {CREDIT_NOTE_FIELDS} }} }}"
            );
            let lines = arguments.get("lines").filter(|l| l.is_array()).cloned();
            let number = match number_arg(arguments) {
                Ok(n) => n,
                Err(e) => return Some(e),
            };
            let input =
                json!({ "issueDate": date, "reason": reason, "lines": lines, "number": number });
            rename(
                ctx.run(&doc, json!({ "id": id, "input": input })).await,
                "issueCreditNote",
                "creditNote",
            )
        }
        "list_credit_notes" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            let doc = format!(
                "query McpCreditNotes($instanceId: ID!, $invoiceId: ID, $brandId: ID, $first: Int!, \
                 $after: String) {{ creditNotes(instanceId: $instanceId, invoiceId: $invoiceId, \
                 brandId: $brandId, first: $first, after: $after) {{ \
                 edges {{ node {{ {CREDIT_NOTE_FIELDS} }} }} pageInfo {{ hasNextPage endCursor }} }} }}"
            );
            unwrap_connection(
                ctx.run(
                    &doc,
                    json!({
                        "instanceId": instance_id,
                        "invoiceId": string_arg(arguments, "invoiceId"),
                        "brandId": string_arg(arguments, "brandId"),
                        "first": page_size(arguments),
                        "after": string_arg(arguments, "after"),
                    }),
                )
                .await,
                "creditNotes",
                "creditNotes",
            )
        }
        "get_credit_note_pdf_url" => {
            let Some(id) = string_arg(arguments, "creditNoteId") else {
                return Some(missing_argument("creditNoteId"));
            };
            rename(
                ctx.run(
                    "mutation McpCreditPdf($id: ID!) { downloadCreditNotePdf(creditNoteId: $id) }",
                    json!({ "id": id }),
                )
                .await,
                "downloadCreditNotePdf",
                "url",
            )
        }
        "rebill_expense" => {
            let Some(id) = string_arg(arguments, "expenseId") else {
                return Some(missing_argument("expenseId"));
            };
            let markup = match arguments.get("markupPercent") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            };
            let doc = format!(
                "mutation McpRebill($id: ID!, $markup: String, $description: String, $gstFree: Boolean!) {{ \
                 rebillExpense(expenseId: $id, markupPercent: $markup, description: $description, \
                 gstFree: $gstFree) {{ {ITEM_FIELDS} }} }}"
            );
            rename(
                ctx.run(
                    &doc,
                    json!({
                        "id": id,
                        "markup": markup,
                        "description": string_arg(arguments, "description"),
                        "gstFree": arguments.get("gstFree").and_then(Value::as_bool).unwrap_or(false),
                    }),
                )
                .await,
                "rebillExpense",
                "item",
            )
        }
        "get_gst_report" => {
            let (Some(instance_id), Some(from), Some(to), Some(basis)) = (
                string_arg(arguments, "instanceId"),
                string_arg(arguments, "from"),
                string_arg(arguments, "to"),
                string_arg(arguments, "basis"),
            ) else {
                return Some(missing_argument("instanceId/from/to/basis"));
            };
            rename(
                ctx.run(
                    "query McpGst($i: ID!, $from: String!, $to: String!, $basis: ReportBasisType!, \
                     $brandId: ID) { gstReport(instanceId: $i, from: $from, to: $to, basis: $basis, \
                     brandId: $brandId) { from to basis \
                     gstRegistered currency salesCents gstOnSalesCents purchasesCents capitalPurchasesCents \
                     gstOnPurchasesCents netGstCents invoiceCount creditNoteCount paymentCount \
                     expenseCount } }",
                    json!({
                        "i": instance_id, "from": from, "to": to, "basis": basis,
                        "brandId": string_arg(arguments, "brandId"),
                    }),
                )
                .await,
                "gstReport",
                "report",
            )
        }
        "get_receivables" => {
            let Some(instance_id) = string_arg(arguments, "instanceId") else {
                return Some(missing_argument("instanceId"));
            };
            rename(
                ctx.run(
                    "query McpReceivables($i: ID!, $brandId: ID) { \
                     receivables(instanceId: $i, brandId: $brandId) { asOf currency \
                     totalCents currentCents days1To30Cents days31To60Cents days61To90Cents \
                     daysOver90Cents byClient { client { id name } outstandingCents \
                     overdueCents invoiceCount } invoices { id displayNumber issueDate dueDate \
                     daysOverdue totalCents balanceCents project { id name client { name } } } } }",
                    json!({ "i": instance_id, "brandId": string_arg(arguments, "brandId") }),
                )
                .await,
                "receivables",
                "receivables",
            )
        }
        "export_csv" => {
            let (Some(instance_id), Some(kind), Some(from), Some(to)) = (
                string_arg(arguments, "instanceId"),
                string_arg(arguments, "kind"),
                string_arg(arguments, "from"),
                string_arg(arguments, "to"),
            ) else {
                return Some(missing_argument("instanceId/kind/from/to"));
            };
            rename(
                ctx.run(
                    "query McpExport($i: ID!, $kind: CsvExportType!, $from: String!, $to: String!, \
                     $brandId: ID) { financeExport(instanceId: $i, kind: $kind, from: $from, \
                     to: $to, brandId: $brandId) }",
                    json!({
                        "i": instance_id, "kind": kind, "from": from, "to": to,
                        "brandId": string_arg(arguments, "brandId"),
                    }),
                )
                .await,
                "financeExport",
                "csv",
            )
        }
        _ => return None,
    })
}

async fn list_projects<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(instance_id) = string_arg(arguments, "instanceId") else {
        return missing_argument("instanceId");
    };
    let include_archived = arguments
        .get("includeArchived")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let doc = format!(
        "query McpProjects($instanceId: ID!, $archived: Boolean!) {{ \
         projects(instanceId: $instanceId, includeArchived: $archived) {{ {PROJECT_FIELDS} }} }}"
    );
    rename(
        ctx.run(
            &doc,
            json!({ "instanceId": instance_id, "archived": include_archived }),
        )
        .await,
        "projects",
        "projects",
    )
}

async fn create_project<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let (Some(instance_id), Some(name), Some(client_id)) = (
        string_arg(arguments, "instanceId"),
        string_arg(arguments, "name"),
        string_arg(arguments, "clientId"),
    ) else {
        return missing_argument("instanceId/name/clientId");
    };
    let doc = format!(
        "mutation McpCreateProject($instanceId: ID!, $input: CreateProjectInput!) {{ \
         createProject(instanceId: $instanceId, input: $input) {{ {PROJECT_FIELDS} }} }}"
    );
    let input = json!({
        "clientId": client_id,
        "name": name,
        "reference": string_arg(arguments, "reference"),
        "defaultUnitPriceCents": arguments.get("defaultUnitPriceCents").and_then(Value::as_i64),
        "brandId": string_arg(arguments, "brandId"),
    });
    rename(
        ctx.run(&doc, json!({ "instanceId": instance_id, "input": input }))
            .await,
        "createProject",
        "project",
    )
}

/// `updateProject` is a full replace, so read the current record (as the caller —
/// a non-member finds nothing, exactly as over GraphQL) and merge the passed
/// fields over it. An empty string clears an optional field.
async fn update_project<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(id) = string_arg(arguments, "id") else {
        return missing_argument("id");
    };
    let read = format!("query McpProject($id: ID!) {{ project(id: $id) {{ {PROJECT_FIELDS} }} }}");
    let current = match ctx.run(&read, json!({ "id": id })).await {
        Err(e) => return ToolOutcome::Error(e),
        Ok(data) if data["project"].is_null() => {
            return ToolOutcome::error(
                "Project not found (or you are not a member of its instance)",
            );
        }
        Ok(data) => data["project"].clone(),
    };
    let pick = |field: &str| -> Value {
        match arguments.get(field).and_then(Value::as_str) {
            Some("") => Value::Null,
            Some(s) => json!(s),
            None => current[field].clone(),
        }
    };
    // A number field: an explicit `null` clears it, absent keeps it.
    let pick_number = |field: &str| -> Value {
        match arguments.get(field) {
            Some(v) if v.is_null() || v.is_i64() => v.clone(),
            _ => current[field].clone(),
        }
    };
    let input = json!({
        "name": arguments.get("name").and_then(Value::as_str).map(Value::from).unwrap_or_else(|| current["name"].clone()),
        "clientId": string_arg(arguments, "clientId")
            .map(Value::from)
            .unwrap_or_else(|| current["client"]["id"].clone()),
        "reference": pick("reference"),
        "defaultUnitPriceCents": pick_number("defaultUnitPriceCents"),
        "brandId": string_arg(arguments, "brandId")
            .map(Value::from)
            .unwrap_or_else(|| current["brand"]["brandId"].clone()),
        "archived": arguments.get("archived").and_then(Value::as_bool).unwrap_or_else(|| current["archived"].as_bool().unwrap_or(false)),
    });
    let doc = format!(
        "mutation McpUpdateProject($id: ID!, $input: UpdateProjectInput!) {{ \
         updateProject(id: $id, input: $input) {{ {PROJECT_FIELDS} }} }}"
    );
    rename(
        ctx.run(&doc, json!({ "id": id, "input": input })).await,
        "updateProject",
        "project",
    )
}

/// `updateClient` is a full replace — read, merge, write, like
/// [`update_project`].
async fn update_client<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(id) = string_arg(arguments, "id") else {
        return missing_argument("id");
    };
    let read = format!("query McpClient($id: ID!) {{ client(id: $id) {{ {CLIENT_FIELDS} }} }}");
    let current = match ctx.run(&read, json!({ "id": id })).await {
        Err(e) => return ToolOutcome::Error(e),
        Ok(data) if data["client"].is_null() => {
            return ToolOutcome::error(
                "Client not found (or you are not a member of its instance)",
            );
        }
        Ok(data) => data["client"].clone(),
    };
    let pick = |field: &str| -> Value {
        match arguments.get(field).and_then(Value::as_str) {
            Some("") => Value::Null,
            Some(s) => json!(s),
            None => current[field].clone(),
        }
    };
    let input = json!({
        "name": string_arg(arguments, "name").map(Value::from).unwrap_or_else(|| current["name"].clone()),
        "abn": pick("abn"),
        "address": pick("address"),
        "email": pick("email"),
        "paymentTermsDays": match arguments.get("paymentTermsDays") {
            Some(v) if v.is_null() || v.is_i64() => v.clone(),
            _ => current["paymentTermsDays"].clone(),
        },
    });
    let archived = arguments
        .get("archived")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| current["archived"].as_bool().unwrap_or(false));
    let doc = format!(
        "mutation McpUpdateClient($id: ID!, $input: ClientInput!, $archived: Boolean!) {{ \
         updateClient(id: $id, input: $input, archived: $archived) {{ {CLIENT_FIELDS} }} }}"
    );
    rename(
        ctx.run(
            &doc,
            json!({ "id": id, "input": input, "archived": archived }),
        )
        .await,
        "updateClient",
        "client",
    )
}

/// `BillableItemInput` from a tool's arguments; the server validates it.
fn item_input(arguments: &Value, quantity: String) -> Value {
    json!({
        "kind": string_arg(arguments, "kind").unwrap_or("CHARGE"),
        "date": string_arg(arguments, "date"),
        "description": string_arg(arguments, "description"),
        "quantity": quantity,
        "unit": string_arg(arguments, "unit"),
        "unitPriceCents": arguments.get("unitPriceCents").and_then(Value::as_i64),
        "gstFree": arguments.get("gstFree").and_then(Value::as_bool).unwrap_or(false),
    })
}

async fn list_items<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(instance_id) = string_arg(arguments, "instanceId") else {
        return missing_argument("instanceId");
    };
    let doc = format!(
        "query McpItems($instanceId: ID!, $projectId: ID, $filter: BillableItemFilterType!, \
         $first: Int!, $after: String) {{ billableItems(instanceId: $instanceId, \
         projectId: $projectId, filter: $filter, first: $first, after: $after) {{ \
         edges {{ node {{ {ITEM_FIELDS} }} }} pageInfo {{ hasNextPage endCursor }} }} }}"
    );
    unwrap_connection(
        ctx.run(
            &doc,
            json!({
                "instanceId": instance_id,
                "projectId": string_arg(arguments, "projectId"),
                "filter": string_arg(arguments, "filter").unwrap_or("ALL"),
                "first": page_size(arguments),
                "after": string_arg(arguments, "after"),
            }),
        )
        .await,
        "billableItems",
        "items",
    )
}

async fn create_item<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let (Some(project_id), Some(_), Some(_), Some(quantity)) = (
        string_arg(arguments, "projectId"),
        string_arg(arguments, "date"),
        string_arg(arguments, "description"),
        quantity_arg(arguments),
    ) else {
        return missing_argument("projectId/date/description/quantity");
    };
    let doc = format!(
        "mutation McpCreateItem($projectId: ID!, $input: BillableItemInput!) {{ \
         createBillableItem(projectId: $projectId, input: $input) {{ {ITEM_FIELDS} }} }}"
    );
    let input = item_input(arguments, quantity);
    rename(
        ctx.run(&doc, json!({ "projectId": project_id, "input": input }))
            .await,
        "createBillableItem",
        "item",
    )
}

async fn update_item<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let (Some(id), Some(_), Some(_), Some(quantity)) = (
        string_arg(arguments, "id"),
        string_arg(arguments, "date"),
        string_arg(arguments, "description"),
        quantity_arg(arguments),
    ) else {
        return missing_argument("id/date/description/quantity");
    };
    let doc = format!(
        "mutation McpUpdateItem($id: ID!, $input: BillableItemInput!) {{ \
         updateBillableItem(id: $id, input: $input) {{ {ITEM_FIELDS} }} }}"
    );
    let input = item_input(arguments, quantity);
    rename(
        ctx.run(&doc, json!({ "id": id, "input": input })).await,
        "updateBillableItem",
        "item",
    )
}

async fn list_invoices<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(instance_id) = string_arg(arguments, "instanceId") else {
        return missing_argument("instanceId");
    };
    let doc = format!(
        "query McpInvoices($instanceId: ID!, $projectId: ID, $filter: InvoiceFilterType!, \
         $brandId: ID, $first: Int!, $after: String) {{ invoices(instanceId: $instanceId, \
         projectId: $projectId, filter: $filter, brandId: $brandId, first: $first, \
         after: $after) {{ \
         edges {{ node {{ {INVOICE_SUMMARY_FIELDS} }} }} pageInfo {{ hasNextPage endCursor }} }} }}"
    );
    unwrap_connection(
        ctx.run(
            &doc,
            json!({
                "instanceId": instance_id,
                "projectId": string_arg(arguments, "projectId"),
                "filter": string_arg(arguments, "filter").unwrap_or("ALL"),
                "brandId": string_arg(arguments, "brandId"),
                "first": page_size(arguments),
                "after": string_arg(arguments, "after"),
            }),
        )
        .await,
        "invoices",
        "invoices",
    )
}

fn expense_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "date": { "type": "string", "description": "YYYY-MM-DD." },
            "category": { "type": "string", "enum": EXPENSE_CATEGORIES },
            "description": { "type": ["string", "null"] },
            "supplier": { "type": ["string", "null"], "description": "Null for a vehicle trip." },
            "amountCents": { "type": "integer", "description": "GST-inclusive cents paid; for a trip, distance x rate." },
            "gstCents": { "type": ["integer", "null"], "description": "GST included in amountCents; null when GST-free or a trip." },
            "businessUsePercent": { "type": "integer", "description": "The share that was for the business, 1-100." },
            "gstNotClaimable": { "type": "boolean" },
            "asset": { "type": "boolean", "description": "A depreciating asset, listed apart from expenses." },
            "claimableGstCents": { "type": "integer", "description": "The GST the GST report claims for it." },
            "taxLabel": { "type": "string", "description": "The ATO business-schedule line it's reported under." },
            "deductibleCents": { "type": "integer", "description": "The business share less GST claimed back; for an asset, its cost for the accountant to depreciate." },
            "distanceKm": { "type": ["string", "null"], "description": "A trip's km, e.g. \"12.5\"; null for a purchase." },
            "rateCentsPerKm": { "type": ["integer", "null"], "description": "The ATO rate the trip was claimed at." },
            "project": { "type": ["object", "null"], "properties": { "id": { "type": "string" }, "name": { "type": "string" } } },
            "brand": { "type": "object", "description": "The brand it counts toward." },
            "rebilledItem": { "type": ["object", "null"], "description": "The billable item rebill_expense made from it." },
            "receipts": { "type": "array", "description": "Uploaded receipt files (id, filename, contentType, size, uploadedAt)." },
        },
    })
}

fn credit_note_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "displayNumber": { "type": "string", "description": "e.g. \"CN-001\"." },
            "issueDate": { "type": "string" },
            "reason": { "type": "string" },
            "title": { "type": "string", "description": "\"Adjustment Note\" or \"Credit Note\"." },
            "subtotalCents": { "type": "integer" },
            "gstCents": { "type": "integer" },
            "totalCents": { "type": "integer", "description": "GST-inclusive amount taken off the invoice's balance." },
            "currency": { "type": "string" },
            "invoice": { "type": "object" },
            "lines": { "type": "array" },
        },
    })
}

/// The `ExpenseInput` fields, forwarded as given — the server does all the
/// validation. `distanceKm` may be a string (preferred) or a JSON number.
fn expense_input(arguments: &Value) -> Value {
    let distance_km = match arguments.get("distanceKm") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    json!({
        "projectId": string_arg(arguments, "projectId"),
        "brandId": string_arg(arguments, "brandId"),
        "date": string_arg(arguments, "date"),
        "category": string_arg(arguments, "category"),
        "description": string_arg(arguments, "description"),
        "supplier": string_arg(arguments, "supplier"),
        "amountCents": arguments.get("amountCents").and_then(Value::as_i64),
        "gstCents": arguments.get("gstCents").and_then(Value::as_i64),
        "businessUsePercent": arguments.get("businessUsePercent").and_then(Value::as_i64),
        "gstNotClaimable": arguments.get("gstNotClaimable").and_then(Value::as_bool).unwrap_or(false),
        "asset": arguments.get("asset").and_then(Value::as_bool).unwrap_or(false),
        "distanceKm": distance_km,
    })
}

async fn list_expenses<A>(ctx: &ToolContext<'_, A>, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(instance_id) = string_arg(arguments, "instanceId") else {
        return missing_argument("instanceId");
    };
    let doc = format!(
        "query McpExpenses($instanceId: ID!, $projectId: ID, $category: ExpenseCategoryType, \
         $brandId: ID, $first: Int!, $after: String) {{ expenses(instanceId: $instanceId, \
         projectId: $projectId, category: $category, brandId: $brandId, first: $first, \
         after: $after) {{ \
         edges {{ node {{ {EXPENSE_FIELDS} }} }} pageInfo {{ hasNextPage endCursor }} }} }}"
    );
    unwrap_connection(
        ctx.run(
            &doc,
            json!({
                "instanceId": instance_id,
                "projectId": string_arg(arguments, "projectId"),
                "category": string_arg(arguments, "category"),
                "brandId": string_arg(arguments, "brandId"),
                "first": page_size(arguments),
                "after": string_arg(arguments, "after"),
            }),
        )
        .await,
        "expenses",
        "expenses",
    )
}

/// The receipt tools' `contentType`, if it's one they accept.
fn receipt_content_type(arguments: &Value) -> Result<&str, ToolOutcome> {
    match string_arg(arguments, "contentType") {
        None => Err(missing_argument("contentType")),
        Some(t) if RECEIPT_CONTENT_TYPES.contains(&t) => Ok(t),
        Some(t) => Err(ToolOutcome::error(format!(
            "A receipt must be one of {} (got \"{t}\")",
            RECEIPT_CONTENT_TYPES.join(", ")
        ))),
    }
}

async fn receipt_tool<A>(ctx: &ToolContext<'_, A>, name: &str, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    let Some(expense_id) = string_arg(arguments, "expenseId") else {
        return missing_argument("expenseId");
    };
    let content_type = match receipt_content_type(arguments) {
        Ok(t) => t,
        Err(e) => return e,
    };
    if name == "create_expense_receipt_upload" {
        let Some(filename) = string_arg(arguments, "filename") else {
            return missing_argument("filename");
        };
        match ctx
            .run(
                "mutation McpReceiptUpload($id: ID!, $filename: String!, $contentType: String!) { \
                 createExpenseReceiptUpload(expenseId: $id, filename: $filename, \
                 contentType: $contentType) { key uploadUrl } }",
                json!({ "id": expense_id, "filename": filename, "contentType": content_type }),
            )
            .await
        {
            Err(e) => ToolOutcome::Error(e),
            Ok(mut data) => {
                let mut upload = data["createExpenseReceiptUpload"].take();
                upload["method"] = json!("PUT");
                upload["headers"] = json!({ "Content-Type": content_type });
                upload["expiresInSeconds"] = json!(RECEIPT_UPLOAD_EXPIRY_SECS);
                ToolOutcome::Ok(upload)
            }
        }
    } else {
        let Some(key) = string_arg(arguments, "key") else {
            return missing_argument("key");
        };
        let doc = format!(
            "mutation McpAttachReceipt($id: ID!, $key: String!, $contentType: String!) {{ \
             attachExpenseReceipt(expenseId: $id, key: $key, contentType: $contentType) \
             {{ {EXPENSE_FIELDS} }} }}"
        );
        rename(
            ctx.run(
                &doc,
                json!({ "id": expense_id, "key": key, "contentType": content_type }),
            )
            .await,
            "attachExpenseReceipt",
            "expense",
        )
    }
}

async fn write_expense<A>(ctx: &ToolContext<'_, A>, name: &str, arguments: &Value) -> ToolOutcome
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    if string_arg(arguments, "date").is_none() || string_arg(arguments, "category").is_none() {
        return missing_argument("date/category");
    }
    let input = expense_input(arguments);
    let (doc, field, vars) = if name == "create_expense" {
        let Some(instance_id) = string_arg(arguments, "instanceId") else {
            return missing_argument("instanceId");
        };
        (
            format!(
                "mutation McpCreateExpense($instanceId: ID!, $input: ExpenseInput!) {{ \
                 createExpense(instanceId: $instanceId, input: $input) {{ {EXPENSE_FIELDS} }} }}"
            ),
            "createExpense",
            json!({ "instanceId": instance_id, "input": input }),
        )
    } else {
        let Some(id) = string_arg(arguments, "id") else {
            return missing_argument("id");
        };
        (
            format!(
                "mutation McpUpdateExpense($id: ID!, $input: ExpenseInput!) {{ \
                 updateExpense(id: $id, input: $input) {{ {EXPENSE_FIELDS} }} }}"
            ),
            "updateExpense",
            json!({ "id": id, "input": input }),
        )
    };
    rename(ctx.run(&doc, vars).await, field, "expense")
}
