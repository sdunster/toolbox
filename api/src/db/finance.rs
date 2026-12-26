//! Finance: clients, projects, billable items, expenses, invoices and credit
//! notes with their number sequences, and the brands and number format kept on
//! the instance row.

use super::{HasID, Instance, Result};
use std::future::Future;

/// How a finance instance prints its document numbers: an optional prefix
/// per sequence and a zero-padding width shared by both. Three optional
/// `instance` attributes (`invoice_number_prefix`, `credit_note_number_prefix`,
/// `number_padding`), each absent when at its default. Only the *display*
/// changes — numbers stay integers, unique per instance — and a document's
/// display number is frozen onto its row when it is issued, so changing the
/// format never relabels one already issued.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NumberFormat {
    /// Absent means no prefix (`"042"`).
    pub invoice_prefix: Option<String>,
    /// Absent means [`DEFAULT_CREDIT_NOTE_PREFIX`].
    pub credit_note_prefix: Option<String>,
    /// Absent means [`DEFAULT_NUMBER_PADDING`].
    pub padding: Option<u32>,
}

/// What a credit note's number is prefixed with when the instance sets none.
pub const DEFAULT_CREDIT_NOTE_PREFIX: &str = "CN-";
/// Zero-padding width when the instance sets none (`"042"`).
pub const DEFAULT_NUMBER_PADDING: u32 = 3;
/// Widest zero-padding `setNumberFormat` accepts.
pub const MAX_NUMBER_PADDING: u32 = 8;
/// Longest prefix `setNumberFormat` accepts.
pub const MAX_NUMBER_PREFIX_LEN: usize = 12;

impl NumberFormat {
    pub fn padding_or_default(&self) -> u32 {
        self.padding.unwrap_or(DEFAULT_NUMBER_PADDING)
    }

    pub fn invoice_prefix_or_default(&self) -> &str {
        self.invoice_prefix.as_deref().unwrap_or("")
    }

    pub fn credit_note_prefix_or_default(&self) -> &str {
        self.credit_note_prefix
            .as_deref()
            .unwrap_or(DEFAULT_CREDIT_NOTE_PREFIX)
    }

    /// `"INV-0042"` for prefix `INV-`, padding 4, number 42.
    pub fn invoice(&self, number: u32) -> String {
        let width = self.padding_or_default() as usize;
        format!("{}{number:0width$}", self.invoice_prefix_or_default())
    }

    /// `"CN-001"` by default.
    pub fn credit_note(&self, number: u32) -> String {
        let width = self.padding_or_default() as usize;
        format!("{}{number:0width$}", self.credit_note_prefix_or_default())
    }
}

/// Validate a number prefix: at most [`MAX_NUMBER_PREFIX_LEN`] characters of
/// letters, digits, space, `.`, `_` and `-` — it ends up in a PDF filename,
/// an S3 key and an email subject, so nothing that needs escaping. An empty
/// string is valid (no prefix).
pub fn validate_number_prefix(prefix: &str) -> std::result::Result<(), String> {
    if prefix.chars().count() > MAX_NUMBER_PREFIX_LEN {
        return Err(format!(
            "A number prefix can be at most {MAX_NUMBER_PREFIX_LEN} characters"
        ));
    }
    if !prefix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
    {
        return Err("A number prefix can only use letters, digits, spaces and . _ -".to_string());
    }
    Ok(())
}

/// The id the API gives the default brand — the instance's own finance
/// settings. Never stored: a row with no `brand_id` belongs to it. A stored
/// brand's id is a nanoid, which can't collide with this.
pub const DEFAULT_BRAND_ID: &str = "default";

/// Most extra brands one instance may have.
pub const MAX_BRANDS: usize = 20;

/// Another name the same seller invoices under — e.g. a registered business
/// name alongside the owner's legal name. Same ABN, GST registration,
/// currency and numbering as the instance; only the name and (optionally)
/// contact and payment details differ, each falling back to the instance's
/// when unset. See CLAUDE.md's "Brands" entry. `id` is a nanoid, unique
/// within the instance. There is no delete: `archived` (only ever `true` in
/// the JSON) hides it from pickers but keeps it in filters.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Brand {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_details: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

/// Which brand a listing or report is narrowed to: the default brand (rows
/// with no `brand_id`) or one stored brand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrandFilter<'a> {
    Default,
    Brand(&'a str),
}

impl<'a> BrandFilter<'a> {
    /// `"default"` means [`Self::Default`]; anything else names a brand.
    pub fn from_id(id: &'a str) -> Self {
        if id == DEFAULT_BRAND_ID {
            Self::Default
        } else {
            Self::Brand(id)
        }
    }

    /// Whether a row whose `brand_id` is `row_brand` belongs to this brand.
    pub fn matches(self, row_brand: Option<&str>) -> bool {
        match self {
            Self::Default => row_brand.is_none(),
            Self::Brand(id) => row_brand == Some(id),
        }
    }
}

/// Payment terms an invoice gets when neither its project nor its instance
/// sets any.
pub const DEFAULT_PAYMENT_TERMS_DAYS: u32 = 14;

/// Longest payment terms either setting accepts.
pub const MAX_PAYMENT_TERMS_DAYS: u32 = 365;

/// Validate a currency code: exactly 3 uppercase ASCII letters (e.g. `AUD`,
/// `USD`) — enough to catch a typo without maintaining a real ISO 4217 list,
/// matching how little validation `db::validate_slug` does for the same
/// reason.
pub fn validate_currency_code(code: &str) -> std::result::Result<(), String> {
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(format!(
            "{code:?} is not a valid currency code (must be 3 uppercase letters, e.g. AUD)"
        ));
    }
    Ok(())
}

/// A `client` row — who a finance instance bills: the bill-to identity
/// every invoice for one of its [`Project`]s prints (frozen into the
/// invoice's snapshot at finalization). Finance-only, like projects.
#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub id: String,
    pub instance_id: String,
    pub fields: ClientFields,
    /// Only ever written `true`. An archived client takes no new projects
    /// and is hidden from pickers; there is no delete.
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Every editable `client` attribute — `createClient`'s input and
/// `updateClient`'s full replace (which adds `archived`). Already trimmed
/// and validated; `None` means absent (create) or `REMOVE` (update).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ClientFields {
    pub name: String,
    pub abn: Option<String>,
    /// Multi-line (e.g. a street address across several lines).
    pub address: Option<String>,
    /// Where `sendInvoice`/`sendCreditNote` mail by default.
    pub email: Option<String>,
    /// Overrides [`Instance::payment_terms_days`] for this client's invoices.
    pub payment_terms_days: Option<u32>,
}

impl Client {
    /// The payment terms this client's invoices get: its own override, else
    /// the instance's (which has its own default).
    pub fn payment_terms_days(&self, instance: &Instance) -> u32 {
        self.fields
            .payment_terms_days
            .unwrap_or_else(|| instance.payment_terms_days_or_default())
    }
}

impl HasID for Client {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A `project` row — a job a finance instance bills one [`Client`] for.
/// Finance-only: every write path that creates or updates one rejects a
/// support instance via [`require_instance_kind`](super::require_instance_kind).
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: String,
    pub instance_id: String,
    /// The [`Client`] its invoices bill. Required. Changing it changes what
    /// its drafts bill; a finalized invoice froze its bill-to.
    pub client_id: String,
    pub name: String,
    /// Printed on its invoices, unless an invoice sets its own.
    pub reference: Option<String>,
    /// The GST-exclusive rate a new billable item on this project gets when
    /// it doesn't name one.
    pub default_unit_price_cents: Option<i64>,
    /// The [`Brand`] this project's invoices go out under; absent means the
    /// default brand (the instance's own settings).
    pub brand_id: Option<String>,
    /// Only ever written `true`; absent (`false`) is the default — same omit
    /// convention as `Instance::deleted`/`Instance::gst_registered`. Archiving
    /// hides a project from the default project list without deleting its
    /// billing history; there is no delete in v1.
    pub archived: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Every editable `project` attribute — `createProject`'s input and
/// `updateProject`'s full replace (which adds `archived`). Already trimmed
/// and validated; `None` means absent (create) or `REMOVE` (update).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ProjectFields {
    pub client_id: String,
    pub name: String,
    pub reference: Option<String>,
    pub default_unit_price_cents: Option<i64>,
    pub brand_id: Option<String>,
}

impl HasID for Project {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `project`. `Fields` is a full replace of every editable
/// attribute (`updateProject`'s write path, including `archived`) — there is
/// no delete in v1, so unlike `ticket`/`instance` there is no separate
/// soft-delete variant.
#[derive(Clone, Debug, PartialEq)]
pub enum ProjectUpdateShape<'a> {
    Fields {
        fields: &'a ProjectFields,
        archived: bool,
    },
}

/// A `billable_item` row — one line of work recorded against a [`Project`],
/// later collected onto an invoice. Money is integer throughout — see
/// `crate::finance::money`.
#[derive(Clone, Debug, PartialEq)]
pub struct BillableItem {
    pub id: String,
    /// Denormalised from the project so the instance-wide listing
    /// (`instance_id-date-index`) needs no join. Never changes: an item can't
    /// move between projects.
    pub instance_id: String,
    pub project_id: String,
    /// `YYYY-MM-DD`, always in exactly that form
    /// (`finance::validate_item_date`) — it is the listing GSIs' sort key,
    /// so the string order must be the date order.
    pub date: String,
    /// Trimmed, non-empty, ≤ 2000 chars, may be multi-line.
    pub description: String,
    /// Quantity × 100: `150` is 1.5. `0 < q ≤ 100_000_000`.
    pub quantity_hundredths: i64,
    /// GST-exclusive, `0 ≤ p ≤ 1_000_000_000`. Always positive for a
    /// discount, whose sign comes from [`Self::discount`].
    pub unit_price_cents: i64,
    /// What the quantity counts (`hrs`, `ea`, `m²`), printed after it.
    /// Never set on a discount. **`unit` is a DynamoDB reserved word** —
    /// aliased `#unit` in any expression.
    pub unit: Option<String>,
    /// A fixed-amount discount line: stored as `kind = "discount"` (absent
    /// for an ordinary charge), always quantity 1 with the discount as its
    /// unit price, and counted negative — see [`Self::amount_cents`].
    pub discount: bool,
    /// The invoice this item is on, if any — absent means unbilled.
    pub invoice_id: Option<String>,
    /// No GST is charged on this line even when the instance is
    /// GST-registered. Only ever written `true`.
    pub gst_free: bool,
    /// The expense this item re-bills, when it was made by `rebillExpense`.
    /// The expense carries the matching `billable_item_id`; both are written
    /// (and, on delete, cleared) in one transaction.
    pub source_expense_id: Option<String>,
    pub created_by_user_id: String,
    pub created_at: u64,
    pub updated_at: u64,
}

impl BillableItem {
    /// The line's signed amount in cents: quantity × unit price (round
    /// half-up), negative for a discount. Never stored, so it can't drift
    /// from its inputs.
    pub fn amount_cents(&self) -> i64 {
        let amount = crate::finance::money::line_amount_cents(
            self.quantity_hundredths,
            self.unit_price_cents,
        );
        if self.discount { -amount } else { amount }
    }
}

impl HasID for BillableItem {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Update shapes for `billable_item`. `Fields` is `updateBillableItem`'s
/// full replace of every editable attribute; `project_id`/`instance_id`/
/// `invoice_id` are never touched here.
#[derive(Clone, Debug, PartialEq)]
pub enum BillableItemUpdateShape<'a> {
    Fields {
        date: &'a str,
        description: &'a str,
        quantity_hundredths: i64,
        unit_price_cents: i64,
        unit: Option<&'a str>,
        discount: bool,
        gst_free: bool,
    },
}

/// A new billable item's fields — `create_billable_item`'s and
/// `rebill_expense`'s input, and the lines `create_invoice`/
/// `add_invoice_items` create directly on a draft.
#[derive(Clone, Debug, PartialEq)]
pub struct NewBillableItem<'a> {
    pub instance_id: &'a str,
    pub project_id: &'a str,
    pub date: &'a str,
    pub description: &'a str,
    pub quantity_hundredths: i64,
    pub unit_price_cents: i64,
    pub unit: Option<&'a str>,
    pub discount: bool,
    pub gst_free: bool,
    pub created_by_user_id: &'a str,
}

/// Which partition a billable-item listing reads: every item in an
/// instance (`instance_id-date-index`) or one project's
/// (`project_id-date-index`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BillableItemScope<'a> {
    Instance(&'a str),
    Project(&'a str),
}

/// The listing filter, applied as a DynamoDB `FilterExpression`:
/// `Unbilled` = `attribute_not_exists(invoice_id)`, `Billed` =
/// `attribute_exists(invoice_id)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BillableItemFilter {
    #[default]
    All,
    Unbilled,
    Billed,
}

/// Keyset cursor for a billable-item listing: `{date}:{id}`, shaped like
/// [`TicketCursor`](super::TicketCursor). Together with the listing's own scope (which supplies
/// the GSI hash key — `instance_id` or `project_id`), this is everything an
/// `ExclusiveStartKey` on either `*-date-index` needs: table key `id`, GSI
/// hash key, GSI sort key `date`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BillableItemCursor {
    pub date: String,
    pub id: String,
}

/// Forward-only (`first`/`after`), newest `date` first. `limit` is how many
/// matching rows to return at most — the resolver asks for one more than a
/// page to learn whether there's a next page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListBillableItemsPage {
    pub after: Option<BillableItemCursor>,
    pub limit: i32,
}

/// The line of the ATO's *Business and professional items* schedule (the
/// sole trader's business schedule on an individual return) an expense's
/// deduction is reported under. Only the expense labels a small
/// business actually uses are here — no wages, super, foreign-resident
/// withholding or payments to associated persons. Every
/// [`ExpenseCategory`] belongs to exactly one ([`ExpenseCategory::tax_label`]),
/// which is what lets the tax-year workbook total expenses the way the
/// schedule asks for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TaxLabel {
    CostOfSales,
    Contractors,
    LeaseExpenses,
    RentExpenses,
    InterestExpenses,
    MotorVehicle,
    RepairsMaintenance,
    AllOther,
}

impl TaxLabel {
    /// In the schedule's own order.
    pub const ALL: [Self; 8] = [
        Self::CostOfSales,
        Self::Contractors,
        Self::LeaseExpenses,
        Self::RentExpenses,
        Self::InterestExpenses,
        Self::MotorVehicle,
        Self::RepairsMaintenance,
        Self::AllOther,
    ];

    /// Its name in the interfaces (in upper case); never stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CostOfSales => "cost_of_sales",
            Self::Contractors => "contractors",
            Self::LeaseExpenses => "lease_expenses",
            Self::RentExpenses => "rent_expenses",
            Self::InterestExpenses => "interest_expenses",
            Self::MotorVehicle => "motor_vehicle",
            Self::RepairsMaintenance => "repairs_maintenance",
            Self::AllOther => "all_other",
        }
    }

    /// The schedule's wording — the same labels as the web app's
    /// `lib/expenses.ts`.
    pub fn label(self) -> &'static str {
        match self {
            Self::CostOfSales => "Cost of sales",
            Self::Contractors => "Contractor, sub-contractor and commission expenses",
            Self::LeaseExpenses => "Lease expenses",
            Self::RentExpenses => "Rent expenses",
            Self::InterestExpenses => "Interest expenses",
            Self::MotorVehicle => "Motor vehicle expenses",
            Self::RepairsMaintenance => "Repairs and maintenance",
            Self::AllOther => "All other expenses",
        }
    }
}

/// `expense.category`: one of a fixed list, built into the code rather than
/// configured per instance so totals stay comparable — see CLAUDE.md's
/// "Expenses" house rule. Stored as [`Self::as_str`]. Organised around the
/// ATO's business schedule: each category reports under exactly one
/// [`TaxLabel`], and the labels that are a single kind of spending are a
/// single category; only "All other expenses" is broken down further,
/// because that's where an accountant still wants to see what's what.
/// [`Self::VehicleKm`] is the one category with a different shape: a
/// cents-per-km trip ([`ExpenseDetail::VehicleKm`]) rather than a purchase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExpenseCategory {
    Materials,
    Subcontractors,
    Lease,
    Rent,
    Interest,
    VehicleFuel,
    VehicleKm,
    RepairsMaintenance,
    ToolsEquipment,
    Travel,
    MealsEntertainment,
    SoftwareSubscriptions,
    PhoneInternet,
    Utilities,
    OfficeSupplies,
    ProfessionalFees,
    Insurance,
    AdvertisingMarketing,
    BankFees,
    Training,
    LicencesMemberships,
    PostageFreight,
    Other,
}

impl ExpenseCategory {
    /// In picker order: grouped by [`TaxLabel`], in the schedule's order.
    pub const ALL: [Self; 23] = [
        Self::Materials,
        Self::Subcontractors,
        Self::Lease,
        Self::Rent,
        Self::Interest,
        Self::VehicleFuel,
        Self::VehicleKm,
        Self::RepairsMaintenance,
        Self::ToolsEquipment,
        Self::Travel,
        Self::MealsEntertainment,
        Self::SoftwareSubscriptions,
        Self::PhoneInternet,
        Self::Utilities,
        Self::OfficeSupplies,
        Self::ProfessionalFees,
        Self::Insurance,
        Self::AdvertisingMarketing,
        Self::BankFees,
        Self::Training,
        Self::LicencesMemberships,
        Self::PostageFreight,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Materials => "materials",
            Self::Subcontractors => "subcontractors",
            Self::Lease => "lease",
            Self::Rent => "rent",
            Self::Interest => "interest",
            Self::VehicleFuel => "vehicle_fuel",
            Self::VehicleKm => "vehicle_km",
            Self::RepairsMaintenance => "repairs_maintenance",
            Self::ToolsEquipment => "tools_equipment",
            Self::Travel => "travel",
            Self::MealsEntertainment => "meals_entertainment",
            Self::SoftwareSubscriptions => "software_subscriptions",
            Self::PhoneInternet => "phone_internet",
            Self::Utilities => "utilities",
            Self::OfficeSupplies => "office_supplies",
            Self::ProfessionalFees => "professional_fees",
            Self::Insurance => "insurance",
            Self::AdvertisingMarketing => "advertising_marketing",
            Self::BankFees => "bank_fees",
            Self::Training => "training",
            Self::LicencesMemberships => "licences_memberships",
            Self::PostageFreight => "postage_freight",
            Self::Other => "other",
        }
    }

    /// The stored string back to a category. `rent_utilities` was split
    /// into [`Self::Rent`] and [`Self::Utilities`]; a row written before
    /// that reads as utilities (the wider of the two), so it still loads.
    pub fn parse(s: &str) -> Option<Self> {
        if s == "rent_utilities" {
            return Some(Self::Utilities);
        }
        Self::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// Where the ATO's business schedule reports it.
    pub fn tax_label(self) -> TaxLabel {
        match self {
            Self::Materials => TaxLabel::CostOfSales,
            Self::Subcontractors => TaxLabel::Contractors,
            Self::Lease => TaxLabel::LeaseExpenses,
            Self::Rent => TaxLabel::RentExpenses,
            Self::Interest => TaxLabel::InterestExpenses,
            Self::VehicleFuel | Self::VehicleKm => TaxLabel::MotorVehicle,
            Self::RepairsMaintenance => TaxLabel::RepairsMaintenance,
            Self::ToolsEquipment
            | Self::Travel
            | Self::MealsEntertainment
            | Self::SoftwareSubscriptions
            | Self::PhoneInternet
            | Self::Utilities
            | Self::OfficeSupplies
            | Self::ProfessionalFees
            | Self::Insurance
            | Self::AdvertisingMarketing
            | Self::BankFees
            | Self::Training
            | Self::LicencesMemberships
            | Self::PostageFreight
            | Self::Other => TaxLabel::AllOther,
        }
    }

    /// What the CSV export and a re-billed line call it — the same labels
    /// as the web app's `lib/expenses.ts`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Materials => "Stock & materials for sale",
            Self::Subcontractors => "Contractors & subcontractors",
            Self::Lease => "Equipment & vehicle leases",
            Self::Rent => "Rent",
            Self::Interest => "Interest",
            Self::VehicleFuel => "Vehicle running costs",
            Self::VehicleKm => "Vehicle trip (cents per km)",
            Self::RepairsMaintenance => "Repairs & maintenance",
            Self::ToolsEquipment => "Small tools & equipment",
            Self::Travel => "Travel",
            Self::MealsEntertainment => "Meals & entertainment",
            Self::SoftwareSubscriptions => "Software & subscriptions",
            Self::PhoneInternet => "Phone & internet",
            Self::Utilities => "Utilities",
            Self::OfficeSupplies => "Office supplies",
            Self::ProfessionalFees => "Professional fees",
            Self::Insurance => "Insurance",
            Self::AdvertisingMarketing => "Advertising & marketing",
            Self::BankFees => "Bank & merchant fees",
            Self::Training => "Training & education",
            Self::LicencesMemberships => "Licences & memberships",
            Self::PostageFreight => "Postage & freight",
            Self::Other => "Other",
        }
    }
}

/// The shape-specific half of an expense. Which variant a row has is
/// decided by its category — [`ExpenseCategory::VehicleKm`] is always a
/// `VehicleKm`, every other category a `Purchase` — enforced by
/// `finance::expense::validate_expense_input`, the one constructor every
/// write path goes through.
#[derive(Clone, Debug, PartialEq)]
pub enum ExpenseDetail {
    /// Something bought, from a receipt.
    Purchase {
        supplier: String,
        /// GST-inclusive — what was actually paid. Stored as `total_cents`.
        total_cents: i64,
        /// The GST included in `total_cents`; absent for a GST-free purchase.
        gst_cents: Option<i64>,
        /// The share of the purchase that was for the business, `1..=99`;
        /// `None` (absent) means wholly for the business. Scales both the
        /// amount the reports count and the GST they claim.
        business_use_percent: Option<u32>,
        /// The GST was paid but can't be claimed back (entertainment, or
        /// bought before GST registration). Only ever written `true`.
        gst_not_claimable: bool,
        /// A depreciating asset — something durable (a laptop, a tool, a
        /// desk), not a running cost. Kept out of the expense totals: the
        /// accountant decides whether it's written off at once or
        /// depreciated, from the tax-year workbook's assets list. A capital
        /// purchase (G10) on the BAS. Stored as `asset`, only ever written
        /// `true`.
        asset: bool,
    },
    /// A business trip claimed by the ATO's cents-per-km method. Carries no
    /// GST. The amount is derived, never stored —
    /// [`crate::finance::vehicle::trip_amount_cents`].
    VehicleKm {
        distance_tenths_km: i64,
        /// Looked up from the ATO table by the trip's date at write time
        /// and stored, so a later table change never alters a saved trip.
        rate_cents_per_km: i64,
    },
}

/// Every editable attribute of an expense — `createExpense`'s input and
/// `updateExpense`'s full replace.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpenseFields {
    /// Optional — an expense need not belong to a project. Absent from the
    /// row (never `Null`) when unset, which is what keeps it out of the
    /// sparse `project_id-date-index`.
    pub project_id: Option<String>,
    /// `YYYY-MM-DD`, canonical — the listing GSIs' sort key, like
    /// `BillableItem::date`.
    pub date: String,
    pub category: ExpenseCategory,
    /// Optional for a purchase; required (the trip's business purpose) for
    /// a vehicle trip.
    pub description: Option<String>,
    pub detail: ExpenseDetail,
    /// The [`Brand`] this expense counts toward; absent means the default
    /// brand. Set directly, since an expense need not have a project.
    pub brand_id: Option<String>,
}

/// An `expense` row — money a finance instance spent, optionally against
/// one of its [`Project`]s. Never linked to an invoice.
#[derive(Clone, Debug, PartialEq)]
pub struct Expense {
    pub id: String,
    pub instance_id: String,
    pub fields: ExpenseFields,
    /// The billable item `rebillExpense` made from this expense, if any —
    /// set and cleared only together with that item's `source_expense_id`.
    /// An expense that has been re-billed can't be deleted.
    pub billable_item_id: Option<String>,
    /// Uploaded receipt files, oldest first, at most
    /// [`MAX_EXPENSE_RECEIPTS`]. Stored as one JSON string attribute
    /// (`receipts`), absent when empty.
    pub receipts: Vec<ExpenseReceipt>,
    /// Whoever logged it — for a vehicle trip, also whose 5,000 km running
    /// total it counts toward.
    pub created_by_user_id: String,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Most receipt files one expense may carry.
pub const MAX_EXPENSE_RECEIPTS: usize = 10;

/// A receipt file attached to an expense — stored under
/// `receipts/{instance_id}/{expense_id}/…` in the mail bucket. `id` is a
/// nanoid, unique within the expense — what `removeExpenseReceipt` names.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExpenseReceipt {
    pub id: String,
    pub s3_key: String,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
    pub uploaded_at: u64,
}

impl Expense {
    /// The GST included in what was paid: a purchase's `gst_cents`, or zero
    /// for a GST-free purchase and for every vehicle trip.
    pub fn gst_cents(&self) -> i64 {
        match &self.fields.detail {
            ExpenseDetail::Purchase { gst_cents, .. } => gst_cents.unwrap_or(0),
            ExpenseDetail::VehicleKm { .. } => 0,
        }
    }

    /// What the expense cost before GST.
    pub fn amount_ex_gst_cents(&self) -> i64 {
        self.total_cents() - self.gst_cents()
    }

    /// What the expense cost, in cents: the GST-inclusive amount paid for a
    /// purchase, or distance × rate for a trip.
    pub fn total_cents(&self) -> i64 {
        match &self.fields.detail {
            ExpenseDetail::Purchase { total_cents, .. } => *total_cents,
            ExpenseDetail::VehicleKm {
                distance_tenths_km,
                rate_cents_per_km,
            } => {
                crate::finance::vehicle::trip_amount_cents(*distance_tenths_km, *rate_cents_per_km)
            }
        }
    }

    /// The business share, `1..=100` — always 100 for a vehicle trip (its
    /// distance is already only the business kilometres).
    pub fn business_use_percent(&self) -> u32 {
        match &self.fields.detail {
            ExpenseDetail::Purchase {
                business_use_percent,
                ..
            } => business_use_percent.unwrap_or(100),
            ExpenseDetail::VehicleKm { .. } => 100,
        }
    }

    /// The business share of [`Self::total_cents`], rounded half-up.
    pub fn business_total_cents(&self) -> i64 {
        crate::finance::report::apportion(
            self.total_cents(),
            i64::from(self.business_use_percent()),
            100,
        )
    }

    /// The GST the business can claim back: none when the instance isn't
    /// registered for GST (`gst_registered`, [`Instance::gst_registered`])
    /// or the GST is marked not claimable, else the business share of
    /// [`Self::gst_cents`], rounded half-up.
    pub fn claimable_gst_cents(&self, gst_registered: bool) -> i64 {
        match &self.fields.detail {
            _ if !gst_registered => 0,
            ExpenseDetail::Purchase {
                gst_not_claimable: true,
                ..
            } => 0,
            _ => crate::finance::report::apportion(
                self.gst_cents(),
                i64::from(self.business_use_percent()),
                100,
            ),
        }
    }

    /// What the expense really cost the business: what was paid, less the
    /// GST claimed back on the BAS. That's the ex-GST amount for a
    /// GST-registered business's ordinary purchase, but the full amount
    /// when the business isn't registered or the GST can't be claimed
    /// (entertainment) — GST that never comes back is part of the cost.
    /// What re-billing passes on and what a project's expenses total.
    pub fn cost_cents(&self, gst_registered: bool) -> i64 {
        self.total_cents() - self.claimable_gst_cents(gst_registered)
    }

    /// The income-tax deduction: the business share of what was paid,
    /// less the GST claimed back on the BAS (claiming it twice would be
    /// double-dipping). For a business that isn't registered for GST that's
    /// the business share of the GST-inclusive amount; for a vehicle trip,
    /// distance × rate.
    ///
    /// For an [asset](Self::is_asset) it's the business share of its cost:
    /// what the accountant writes off or depreciates, not necessarily this
    /// year's deduction.
    pub fn deductible_cents(&self, gst_registered: bool) -> i64 {
        self.business_total_cents() - self.claimable_gst_cents(gst_registered)
    }

    /// Whether this purchase is a depreciating asset — see
    /// [`ExpenseDetail::Purchase::asset`]. Never true for a trip.
    pub fn is_asset(&self) -> bool {
        matches!(
            self.fields.detail,
            ExpenseDetail::Purchase { asset: true, .. }
        )
    }

    /// Whether this is a cents-per-km vehicle trip rather than a purchase.
    pub fn is_vehicle_trip(&self) -> bool {
        matches!(self.fields.detail, ExpenseDetail::VehicleKm { .. })
    }
}

impl HasID for Expense {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Which partition an expense listing reads — mirrors
/// [`BillableItemScope`]. `Project` reads the sparse
/// `project_id-date-index`, so an expense with no project never appears
/// in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpenseScope<'a> {
    Instance(&'a str),
    Project(&'a str),
}

/// Keyset cursor for an expense listing: `{date}:{id}` — the same shape,
/// for the same reason, as [`BillableItemCursor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpenseCursor {
    pub date: String,
    pub id: String,
}

/// Forward-only (`first`/`after`), newest `date` first — mirrors
/// [`ListBillableItemsPage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListExpensesPage {
    pub after: Option<ExpenseCursor>,
    pub limit: i32,
}

/// `invoice.status`. **Strictly one-way**: `Finalized` never reverts to
/// `Draft` — no void, no un-finalize, per CLAUDE.md's "Finance" house
/// rule. Afterward a finalized invoice only takes payments, credit notes
/// and sends, none of which change what it prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvoiceStatus {
    Draft,
    Finalized,
}

impl InvoiceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Finalized => "finalized",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "draft" => Some(Self::Draft),
            "finalized" => Some(Self::Finalized),
            _ => None,
        }
    }
}

/// An `invoice` row — a project's billable items collected for billing. See
/// CLAUDE.md's "Finance" house rule for the domain rules this shape
/// exists to support: `item_ids`/`version` back the transactional attach/
/// detach/finalize machinery in [`FinanceStore`]'s `invoice` methods; everything
/// from `number` onward is `None` until [`FinanceStore::finalize_invoice`] sets
/// it, once, forever.
#[derive(Clone, Debug, PartialEq)]
pub struct Invoice {
    pub id: String,
    pub instance_id: String,
    pub project_id: String,
    pub status: InvoiceStatus,
    /// Optimistic-concurrency counter. Bumped by every write that touches
    /// `item_ids` (`create_invoice`/`add_invoice_items`/
    /// `remove_invoice_items`) and by [`FinanceStore::update_billable_item`] when
    /// editing an item that sits on this (draft) invoice — so a concurrent
    /// `finalize_invoice`, which conditions on the version it read, fails
    /// cleanly rather than freezing a snapshot that's already stale.
    pub version: u64,
    /// The authoritative set of items on this invoice. Absent (empty)
    /// attribute is a String Set's only way to be "empty" — see the
    /// omit-optional-attributes house rule.
    pub item_ids: Vec<String>,
    pub created_by_user_id: String,
    pub created_at: u64,
    pub updated_at: u64,
    /// The listing GSIs' sort key — see [`invoice_list_key`] and
    /// [`draft_list_key`]. Set when the draft is created and replaced at
    /// finalization, so lists run in issue-date order however the invoices
    /// were entered.
    pub list_key: String,
    /// A PO number or reference for this invoice alone, printed in place of
    /// its project's `reference`. Editable only on a draft.
    pub reference: Option<String>,
    /// Free text printed above the payment details. Editable only on a
    /// draft.
    pub notes: Option<String>,
    /// Assigned once, at finalization, from the per-instance
    /// `last_invoice_number` counter or an owner's explicit choice. Absent
    /// for a draft.
    pub number: Option<u32>,
    /// `number` as printed, in the instance's [`NumberFormat`] at
    /// finalization — frozen with the snapshot, so a later format change
    /// never relabels it. Absent for a draft.
    pub display_number: Option<String>,
    /// `YYYY-MM-DD`. Absent for a draft; set once, at finalization, never
    /// changed afterward.
    pub issue_date: Option<String>,
    /// Frozen JSON (`finance::snapshot::InvoiceSnapshot`) of everything the invoice prints — set once, at finalization.
    /// Absent for a draft, whose printable content is instead built live
    /// (`finance::snapshot::build_snapshot`) from the project/instance/
    /// items as they stand right now.
    pub snapshot: Option<String>,
    /// Denormalised from the snapshot so listing/sorting never needs to
    /// parse JSON. Absent for a draft.
    pub total_cents: Option<i64>,
    pub finalized_at: Option<u64>,
    pub finalized_by_user_id: Option<String>,
    /// `YYYY-MM-DD` the balance reached zero (by payments, credit notes or
    /// both — `finance::ledger::settled_date`); absent while anything is
    /// owed. Never printed on the invoice itself.
    pub settled_date: Option<String>,
    /// The S3 key of this invoice's rendered PDF, once
    /// `downloadInvoicePdf` has rendered it for the first time. Absent for
    /// a draft, and absent for a finalized invoice that has never been
    /// downloaded. Set exactly once, by [`FinanceStore::set_invoice_pdf_key`] —
    /// rendering is deterministic from the frozen `snapshot`, so a
    /// concurrent double-render just overwrites this with the same key and
    /// identical bytes, never a real race. After a renderer change, `cli
    /// invoice regenerate-pdf` re-renders the object at this key in place.
    pub pdf_s3_key: Option<String>,
    /// `YYYY-MM-DD`. Absent for a draft; set once, at finalization (from
    /// `finalizeInvoice`'s `dueDate`, else issue date + the project's or
    /// instance's payment terms), and frozen into the snapshot too.
    pub due_date: Option<String>,
    /// GST in `total_cents`, denormalised from the snapshot like
    /// `total_cents` so reports never parse JSON. Absent for a draft.
    pub gst_cents: Option<i64>,
    /// Payments recorded against this (finalized) invoice, oldest first.
    /// Stored as one JSON string attribute (`payments`), absent when empty.
    pub payments: Vec<InvoicePayment>,
    /// Sum of every credit note issued against this invoice (GST-inclusive),
    /// and the GST part of it. Absent (zero) until the first credit note;
    /// written only by [`FinanceStore::create_credit_note`]'s transaction.
    pub credited_cents: i64,
    pub credited_gst_cents: i64,
    /// When `sendInvoice` last mailed it, and to whom.
    pub sent_at: Option<u64>,
    pub sent_to: Vec<String>,
    /// The [`Brand`] it goes out under, from its project: written when the
    /// draft is created and again at finalization, after which it never
    /// changes. Absent means the default brand.
    pub brand_id: Option<String>,
}

impl HasID for Invoice {
    fn id(&self) -> &str {
        &self.id
    }
}

/// The `counter` row id that reserves invoice `number` in an instance:
/// `{instance_id}#invoice#{number}`. Written once, by the transaction that
/// finalizes the invoice taking that number, and never removed (finalized
/// invoices are permanent). Shares the table with the per-instance counter
/// rows (whose id is the bare instance id) because both are number
/// allocation; an instance id never contains `#`, so the two can't collide.
pub fn invoice_number_reservation_id(instance_id: &str, number: u32) -> String {
    format!("{instance_id}#invoice#{number}")
}

/// The credit-note counterpart of [`invoice_number_reservation_id`]:
/// `{instance_id}#credit_note#{number}`, written by every credit note's
/// issuing transaction.
pub fn credit_note_number_reservation_id(instance_id: &str, number: u32) -> String {
    format!("{instance_id}#credit_note#{number}")
}

/// The `list_key` of an issued document (a finalized invoice, or any credit
/// note): `{issue_date}#{number:010}`, so a listing read newest-first runs by
/// issue date and, within a day, by number.
pub fn issued_list_key(issue_date: &str, number: u32) -> String {
    format!("{issue_date}#{number:010}")
}

/// A draft invoice's `list_key`: `{created date}#draft#{created_at:012}`. On
/// its creation day it sorts above every invoice issued that day (`d` sorts
/// after the digits), so a new draft shows first.
pub fn draft_list_key(created_at: u64) -> String {
    let date = chrono::DateTime::from_timestamp(i64::try_from(created_at).unwrap_or(0), 0)
        .unwrap_or_default()
        .format("%Y-%m-%d");
    format!("{date}#draft#{created_at:012}")
}

impl Invoice {
    /// Every payment recorded against this invoice, summed.
    pub fn paid_cents(&self) -> i64 {
        self.payments.iter().map(|p| p.amount_cents).sum()
    }

    /// What the client still owes: total − credited − paid. Negative when
    /// more has been paid and credited than was invoiced (a refund is due).
    /// Zero for a draft.
    pub fn balance_cents(&self) -> i64 {
        match self.total_cents {
            Some(total) => total - self.credited_cents - self.paid_cents(),
            None => 0,
        }
    }

    /// Unsettled (no `settled_date`), with a due date before `today`
    /// (`YYYY-MM-DD`). A draft is never overdue.
    pub fn is_overdue(&self, today: &str) -> bool {
        self.status == InvoiceStatus::Finalized
            && self.settled_date.is_none()
            && self.due_date.as_deref().is_some_and(|d| d < today)
    }
}

/// One payment received against an invoice. `id` is a nanoid, unique within
/// the invoice — what `deleteInvoicePayment` names.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InvoicePayment {
    pub id: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// GST-inclusive cents received, > 0.
    pub amount_cents: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub recorded_by_user_id: String,
    pub recorded_at: u64,
}

/// A `credit_note` row — an adjustment note against one finalized invoice.
/// Like an invoice it is numbered (its own `last_credit_note_number`
/// sequence) and its printable content is frozen in `snapshot` at the moment
/// it is issued; unlike an invoice it has no draft stage and can never be
/// changed or deleted. See CLAUDE.md's "Credit notes" house rule.
#[derive(Clone, Debug, PartialEq)]
pub struct CreditNote {
    pub id: String,
    pub instance_id: String,
    pub invoice_id: String,
    /// Denormalised from the invoice so a project's figures need no join.
    pub project_id: String,
    pub number: u32,
    /// `number` as printed (`CN-001`), in the instance's [`NumberFormat`]
    /// at issue — frozen, like an invoice's.
    pub display_number: String,
    /// `YYYY-MM-DD`.
    pub issue_date: String,
    /// [`issued_list_key`] — the listing GSIs' sort key.
    pub list_key: String,
    pub reason: String,
    /// Frozen `finance::snapshot::InvoiceSnapshot` JSON, with its
    /// `credit_note` block set.
    pub snapshot: String,
    pub subtotal_cents: i64,
    pub gst_cents: i64,
    pub total_cents: i64,
    pub created_by_user_id: String,
    pub created_at: u64,
    pub pdf_s3_key: Option<String>,
    pub sent_at: Option<u64>,
    pub sent_to: Vec<String>,
    /// Copied from its invoice's `brand_id`. Absent means the default brand.
    pub brand_id: Option<String>,
}

impl HasID for CreditNote {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A new draft invoice — `create_invoice`'s input.
#[derive(Clone, Debug, PartialEq)]
pub struct NewInvoice<'a> {
    pub instance_id: &'a str,
    pub project_id: &'a str,
    /// Existing unbilled items to attach; see [`FinanceStore::create_invoice`].
    pub item_ids: &'a [String],
    /// Lines entered directly on the draft, created already attached to it;
    /// see [`FinanceStore::create_invoice`]. `item_ids` and `new_items` together
    /// are non-empty.
    pub new_items: &'a [NewBillableItem<'a>],
    pub created_by_user_id: &'a str,
    pub brand_id: Option<&'a str>,
    pub reference: Option<&'a str>,
    pub notes: Option<&'a str>,
}

/// What `finalize_invoice` freezes onto the row.
#[derive(Clone, Debug, PartialEq)]
pub struct FinalizeInvoice<'a> {
    pub number: u32,
    pub display_number: &'a str,
    pub issue_date: &'a str,
    pub due_date: &'a str,
    pub snapshot_json: &'a str,
    pub total_cents: i64,
    pub gst_cents: i64,
    pub finalized_by_user_id: &'a str,
    /// `SET` when `Some`, `REMOVE`d when `None` (the default brand).
    pub brand_id: Option<&'a str>,
}

/// Which partition a credit-note listing reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreditNoteScope<'a> {
    Instance(&'a str),
    Invoice(&'a str),
}

/// Keyset cursor for a credit-note listing — same shape as [`InvoiceCursor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreditNoteCursor {
    pub list_key: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListCreditNotesPage {
    pub after: Option<CreditNoteCursor>,
    pub limit: i32,
}

/// Which partition an invoice listing reads — mirrors
/// [`BillableItemScope`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvoiceScope<'a> {
    Instance(&'a str),
    Project(&'a str),
}

/// `invoices`' filter. `Unpaid`/`Paid`/`Overdue` all imply `Finalized` — a
/// draft has no paid status. `Overdue` is unpaid with a `due_date` before
/// `today` (`YYYY-MM-DD`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvoiceListFilter {
    All,
    Draft,
    Unpaid,
    Paid,
    Overdue { today: String },
}

/// Keyset cursor for an invoice listing: `{list_key}:{id}`, mirroring
/// [`BillableItemCursor`]/[`TicketCursor`](super::TicketCursor). A `list_key` never contains `:`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvoiceCursor {
    pub list_key: String,
    pub id: String,
}

/// Forward-only (`first`/`after`), newest `list_key` first — mirrors
/// [`ListBillableItemsPage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListInvoicesPage {
    pub after: Option<InvoiceCursor>,
    pub limit: i32,
}

/// Storage for [finance](self).
pub trait FinanceStore: Sync {
    // ── client ────────────────────────────────────────────────────────────
    fn create_client(
        &self,
        instance_id: &str,
        fields: &ClientFields,
    ) -> impl Future<Output = Result<Client>> + Send;
    fn get_clients<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Client>>>> + Send;
    /// Every client of one instance, via `instance_id-index` — unpaginated,
    /// like [`Self::list_projects_by_instance`].
    fn list_clients_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<Client>>> + Send;
    /// Full replace of every editable attribute plus `archived` (`SET` when
    /// `true`, `REMOVE`d when `false`), conditioned on `attribute_exists(id)`.
    fn update_client(
        &self,
        id: &str,
        fields: &ClientFields,
        archived: bool,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── project ───────────────────────────────────────────────────────────
    #[allow(clippy::too_many_arguments)]
    fn create_project(
        &self,
        instance_id: &str,
        fields: &ProjectFields,
    ) -> impl Future<Output = Result<Project>> + Send;
    fn get_projects<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Project>>>> + Send;
    /// Every project for one instance, via `instance_id-index` — the
    /// projects list's data source. Unpaginated, matching
    /// `list_inbound_addresses_by_instance`: a finance instance's project
    /// list is small enough (clients/jobs, not a user-generated table) that
    /// a Relay connection would be overhead with no real page to turn.
    fn list_projects_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<Project>>> + Send;
    fn update_project(
        &self,
        id: &str,
        change: ProjectUpdateShape<'_>,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── billable_item ─────────────────────────────────────────────────────
    fn create_billable_item(
        &self,
        item: &NewBillableItem<'_>,
    ) -> impl Future<Output = Result<BillableItem>> + Send;
    /// `rebillExpense`'s write: `Put` a new billable item carrying
    /// `source_expense_id = expense_id`, and `SET billable_item_id` on the
    /// expense conditioned on `attribute_exists(id) AND
    /// attribute_not_exists(billable_item_id)`, in one transaction.
    /// `Ok(None)` (nothing written) when the expense is gone or was already
    /// re-billed.
    fn rebill_expense(
        &self,
        expense_id: &str,
        item: &NewBillableItem<'_>,
    ) -> impl Future<Output = Result<Option<BillableItem>>> + Send;
    fn get_billable_items<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<BillableItem>>>> + Send;
    /// Apply `change`. `invoice_id` must be the item's *current* `invoice_id`
    /// (the caller already has the row, from `require_billable_item_member`
    /// or equivalent) and decides which of two write shapes this uses:
    ///
    /// - `None` (unbilled item): a plain conditional `UpdateItem`
    ///   (`attribute_exists(id) AND attribute_not_exists(invoice_id)`) —
    ///   unchanged from before invoices existed.
    /// - `Some(invoice_id)` (item on a draft invoice — the caller is
    ///   expected to have already rejected a *finalized* one): a
    ///   `TransactWriteItems` that also bumps that invoice's `version`,
    ///   conditioned on the invoice still being `status = draft`. This is
    ///   what makes a concurrent `finalize_invoice` (which reads a `version`
    ///   before this call and conditions its write on it) fail cleanly
    ///   instead of freezing a snapshot mid-edit.
    ///
    /// Returns `Ok(false)` (nothing written) when either path's condition(s)
    /// fail — the row vanished, was put on an invoice between the caller's
    /// read and this write, or (the `Some` path) its invoice was finalized
    /// concurrently — so the caller can report a conflict instead of
    /// silently editing a billed/frozen line.
    fn update_billable_item(
        &self,
        id: &str,
        invoice_id: Option<&str>,
        change: BillableItemUpdateShape<'_>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Delete, with the same "exists and unbilled" condition and `Ok(false)`
    /// contract as [`Self::update_billable_item`]'s `None` path. Deleting an
    /// item on any invoice (draft or finalized) is refused — see
    /// CLAUDE.md's "Finance" house rule.
    ///
    /// `source_expense_id` must be the item's current one: when set, the
    /// delete is a transaction that also `REMOVE`s the expense's
    /// `billable_item_id` (conditioned on it still naming this item), so the
    /// expense can be re-billed again.
    fn delete_billable_item(
        &self,
        id: &str,
        source_expense_id: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// One page of billable items, newest `date` first (ties in DynamoDB's
    /// own index order, i.e. by `id`), keyset-paginated. `filter` is applied
    /// as a `FilterExpression`, which DynamoDB evaluates *after* `Limit` — so
    /// an implementation must keep querying until it has `page.limit`
    /// matching rows or the index is exhausted, never stop at the first
    /// short page.
    fn list_billable_items(
        &self,
        scope: BillableItemScope<'_>,
        filter: BillableItemFilter,
        page: ListBillableItemsPage,
    ) -> impl Future<Output = Result<Vec<BillableItem>>> + Send;
    /// Same contract as [`Self::get_billable_items`], but a strongly
    /// consistent `BatchGetItem` — used only by `finalize_invoice`'s own
    /// step 2 (CLAUDE.md's "finalize algorithm"), which must see every
    /// item's *just-written* `invoice_id`, not a possibly-stale replica.
    fn get_billable_items_consistent<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<BillableItem>>>> + Send;

    // ── expense ───────────────────────────────────────────────────────────
    //
    // `date` is a DynamoDB reserved word, aliased `#d` as for `billable_item`.
    //
    fn create_expense(
        &self,
        instance_id: &str,
        fields: &ExpenseFields,
        created_by_user_id: &str,
    ) -> impl Future<Output = Result<Expense>> + Send;
    fn get_expenses<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Expense>>>> + Send;
    /// Full-replace every editable attribute: present values are `SET`,
    /// absent optional ones `REMOVE`d (so switching a purchase to a trip
    /// drops `supplier`/`amount_cents`/`gst_cents`, and clearing a project
    /// drops the row out of `project_id-date-index`). `instance_id` and the
    /// `created_*` attributes never change. `Ok(false)` (nothing written)
    /// when the row no longer exists.
    fn update_expense(
        &self,
        id: &str,
        fields: &ExpenseFields,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// `Ok(false)` when the row no longer exists, or has been re-billed
    /// (`attribute_not_exists(billable_item_id)` is part of the condition).
    fn delete_expense(&self, id: &str) -> impl Future<Output = Result<bool>> + Send;
    /// Replace an expense's `receipts` (JSON; `REMOVE`d when empty),
    /// conditioned on the stored list still being `expected` (absent when
    /// empty) — the `set_brands` pattern, so two uploads at once can't lose
    /// one. `Ok(false)` when the row is gone or the list changed.
    fn set_expense_receipts(
        &self,
        id: &str,
        expected: &[ExpenseReceipt],
        receipts: &[ExpenseReceipt],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Every expense in `instance_id` dated `from..=to` (`YYYY-MM-DD`),
    /// oldest first — the reports' and CSV export's source.
    fn list_expenses_in_range(
        &self,
        instance_id: &str,
        from: &str,
        to: &str,
    ) -> impl Future<Output = Result<Vec<Expense>>> + Send;
    /// Every expense on one project (the sparse `project_id-date-index`),
    /// for the project's financial summary.
    fn list_all_expenses_by_project(
        &self,
        project_id: &str,
    ) -> impl Future<Output = Result<Vec<Expense>>> + Send;
    /// One page of expenses, newest `date` first, keyset-paginated —
    /// [`Self::list_billable_items`]'s contract exactly, including "keep
    /// querying until the page is full" when `category` adds a
    /// `FilterExpression`.
    fn list_expenses(
        &self,
        scope: ExpenseScope<'_>,
        category: Option<ExpenseCategory>,
        brand: Option<BrandFilter<'_>>,
        page: ListExpensesPage,
    ) -> impl Future<Output = Result<Vec<Expense>>> + Send;
    /// Total distance, in tenths of a km, of `user_id`'s vehicle trips in
    /// `instance_id` dated `from..=to` (`YYYY-MM-DD`) — the 5,000 km running
    /// total. Reads `instance_id-date-index` over that date range, filtered
    /// to `category = vehicle_km` and the user; bounded by one person's
    /// trips in one financial year.
    fn sum_vehicle_km_tenths(
        &self,
        instance_id: &str,
        user_id: &str,
        from: &str,
        to: &str,
    ) -> impl Future<Output = Result<i64>> + Send;

    // ── invoice ───────────────────────────────────────────────────────────
    //
    // `status`, `number`, `version`, and `snapshot` are DynamoDB reserved words: every
    // expression that names one aliases it (`#status`, `#num`, `#v`, `#snap`).
    //
    /// Batch-fetch by id, eventually consistent — the dataloader path
    /// (`Loader<InvoiceId>`, `BillableItem.invoice`/`.status`,
    /// `Invoice.project`-shaped lookups elsewhere) and `invoice(id)`'s data
    /// source. Use [`Self::get_invoice_consistent`] instead wherever the
    /// *current* `version`/`status`/`item_ids` drive a subsequent
    /// conditional write (every invoice mutation's authorization fetch).
    fn get_invoices<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<Invoice>>>> + Send;
    /// A strongly consistent `GetItem` by id — same reasoning as
    /// [`Self::get_billable_items_consistent`]: every invoice mutation reads
    /// the row, checks `status`/`version`, and conditions its write on what
    /// it just read, so a replica lagging behind the caller's own most
    /// recent write (e.g. two mutations back to back) must never be served
    /// here.
    fn get_invoice_consistent(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<Invoice>>> + Send;
    /// Create a draft invoice and attach `item_ids` to it in one
    /// `TransactWriteItems`: `Put` the invoice (`status = draft`, `version =
    /// 1`, `item_ids`) plus, for each item, `Update … SET invoice_id`
    /// conditioned on `attribute_not_exists(invoice_id) AND project_id =
    /// :project_id`. The invoice's own `Put` is conditioned on
    /// `attribute_not_exists(id)` (the same astronomically-unlikely nanoid
    /// guard every other `create_*` uses). Each of `new_items` is `Put` in
    /// the same transaction with `invoice_id` already set (conditioned on
    /// `attribute_not_exists(id)`), and its id appended to the invoice's
    /// `item_ids` after the existing ones — so a line entered directly on a
    /// draft is never, even briefly, an unbilled item in the project's
    /// pool. `item_ids` and `new_items` together must be non-empty, and
    /// `item_ids` is **not re-validated here** — the caller
    /// (`createInvoice`) is expected to have already checked every id
    /// belongs to `project_id` and is currently unbilled, for a clear error
    /// message; this call re-checks it atomically via the transaction's own
    /// per-item condition. Returns `Ok(None)` (nothing written) if that
    /// condition failed for any item — a race between the caller's check
    /// and this write, since the pre-check already covers the ordinary case.
    fn create_invoice(
        &self,
        invoice: &NewInvoice<'_>,
    ) -> impl Future<Output = Result<Option<Invoice>>> + Send;
    /// `updateInvoiceDetails`' write: `SET` (or `REMOVE`, when `None`) a
    /// draft's `reference` and `notes`, bumping `version`, conditioned on
    /// `status = draft AND version = expected_version` — so a finalize that
    /// read the older version fails instead of freezing stale details.
    /// `Ok(false)` on a condition failure.
    fn update_invoice_details(
        &self,
        invoice_id: &str,
        expected_version: u64,
        reference: Option<&str>,
        notes: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Add `item_ids` to a draft invoice: one `TransactWriteItems` that `ADD`s
    /// them to the invoice's `item_ids` set and bumps `version` (conditioned
    /// on `status = draft AND version = expected_version`), plus, for each
    /// item, `Update … SET invoice_id` conditioned on
    /// `attribute_not_exists(invoice_id) AND project_id = :project_id` — the
    /// same per-item condition as [`Self::create_invoice`] — and `Put`s
    /// each of `new_items` with `invoice_id` already set, its id added to
    /// `item_ids` too, exactly as `create_invoice` does. Returns the created
    /// items (empty when `new_items` is), or `Ok(None)` (nothing written)
    /// on any condition failure (the draft changed concurrently, or an item
    /// is no longer eligible).
    fn add_invoice_items(
        &self,
        invoice_id: &str,
        project_id: &str,
        item_ids: &[String],
        new_items: &[NewBillableItem<'_>],
        expected_version: u64,
    ) -> impl Future<Output = Result<Option<Vec<BillableItem>>>> + Send;
    /// Remove `item_ids` from a draft invoice: the mirror image of
    /// [`Self::add_invoice_items`] — `DELETE`s them from `item_ids` (same
    /// `status`/`version` condition and `version` bump) plus, for each item,
    /// `REMOVE invoice_id` conditioned on `invoice_id = :invoice_id`.
    /// Removing every item (an empty draft) is allowed; finalizing one is
    /// not (checked in the GraphQL layer, not here).
    fn remove_invoice_items(
        &self,
        invoice_id: &str,
        item_ids: &[String],
        expected_version: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Delete a draft invoice: `Delete` the invoice row (conditioned on
    /// `status = draft AND version = expected_version`) plus, for each of
    /// `item_ids` (the invoice's own, as the caller last read them),
    /// `REMOVE invoice_id` conditioned on `invoice_id = :invoice_id` — same
    /// per-item shape as [`Self::remove_invoice_items`].
    fn delete_invoice(
        &self,
        invoice_id: &str,
        item_ids: &[String],
        expected_version: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// The finalize write — step 6 of CLAUDE.md's "finalize algorithm". A
    /// `TransactWriteItems` of two updates: the invoice itself, conditioned
    /// on `status = draft AND version = expected_version`, setting
    /// `status=finalized`, `number`, `display_number`, `list_key`,
    /// `issue_date`, `snapshot`,
    /// `total_cents`, `finalized_at`, `finalized_by_user_id`, and bumping
    /// `version`; and the number's reservation row in `counter`
    /// ([`invoice_number_reservation_id`]), created conditioned on
    /// `attribute_not_exists(id)` — what makes a duplicate number impossible
    /// now that `finalizeInvoice(number:)` may claim a number below the
    /// counter. (Nothing is written to the items: every item's `invoice_id`
    /// already points at this invoice from the moment it was attached.)
    /// Every other step of the algorithm (reading the draft and its items,
    /// allocating `number`, building the snapshot) happens in the caller
    /// (`finance::service::invoices::finalize`) before this is called — a
    /// counter-allocated `number` having already been taken by the time this
    /// runs is exactly why a failed condition here leaves a *gap* in the
    /// numbering, never a duplicate (see `SCHEMA.md`'s "Known issues").
    /// `Ok(false)` if either condition fails — a concurrent edit, a second
    /// finalize racing this one, or the number already being used.
    ///
    /// Also writes `due_date` and `gst_cents` (denormalised from the
    /// snapshot, like `total_cents`).
    fn finalize_invoice(
        &self,
        instance_id: &str,
        invoice_id: &str,
        expected_version: u64,
        finalized: &FinalizeInvoice<'_>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Replace a finalized invoice's `payments` (JSON; `REMOVE`d when empty)
    /// and set (`Some`) or `REMOVE` (`None`) its `settled_date`, bumping
    /// `version`. Conditioned on `status = finalized AND version =
    /// expected_version`, so two people recording payments at once can't
    /// lose one. `Ok(false)` on a condition failure.
    fn set_invoice_payments(
        &self,
        invoice_id: &str,
        expected_version: u64,
        payments: &[InvoicePayment],
        settled_date: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Record that `sendInvoice` mailed this (finalized) invoice to `to`.
    fn set_invoice_sent(
        &self,
        invoice_id: &str,
        sent_at: u64,
        to: &[String],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Every finalized invoice in an instance or project, unpaged — the
    /// reports', CSV export's and project summary's source. Bounded by one
    /// business's invoice history.
    fn list_all_finalized_invoices(
        &self,
        scope: InvoiceScope<'_>,
    ) -> impl Future<Output = Result<Vec<Invoice>>> + Send;

    // ── credit_note ───────────────────────────────────────────────────────
    //
    // `number` and `snapshot` are reserved words, as on `invoice`.
    //
    /// Issue a credit note, in one `TransactWriteItems`: `Put` the note
    /// (`attribute_not_exists(id)`); on its invoice, `ADD
    /// credited_cents`/`credited_gst_cents` plus `version`, and `SET
    /// settled_date` when `settled_date` is `Some` (the credit settles the
    /// invoice) — conditioned on `status = finalized AND version =
    /// invoice_expected_version`; and the number's reservation row in
    /// `counter` ([`credit_note_number_reservation_id`],
    /// `attribute_not_exists(id)`). `Ok(false)` (nothing written) when any
    /// condition fails; a counter-allocated number is then a gap, like an
    /// invoice number.
    fn create_credit_note(
        &self,
        note: &CreditNote,
        invoice_expected_version: u64,
        settled_date: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn get_credit_notes<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<CreditNote>>>> + Send;
    fn get_credit_note_consistent(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<CreditNote>>> + Send;
    /// One page, newest `list_key` first — [`Self::list_invoices`]'s shape.
    fn list_credit_notes(
        &self,
        scope: CreditNoteScope<'_>,
        brand: Option<BrandFilter<'_>>,
        page: ListCreditNotesPage,
    ) -> impl Future<Output = Result<Vec<CreditNote>>> + Send;
    /// Every credit note in an instance or against one invoice, unpaged.
    fn list_all_credit_notes(
        &self,
        scope: CreditNoteScope<'_>,
    ) -> impl Future<Output = Result<Vec<CreditNote>>> + Send;
    /// `ADD last_credit_note_number 1` on the instance's `counter` row —
    /// the credit-note counterpart of [`Self::increment_invoice_counter`].
    fn increment_credit_note_counter(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<u64>> + Send;
    /// The credit-note counterpart of [`Self::get_invoice_counter`].
    fn get_credit_note_counter(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<u64>> + Send;
    /// The credit-note counterpart of [`Self::set_last_invoice_number`]:
    /// forward-only.
    fn set_last_credit_note_number(
        &self,
        instance_id: &str,
        new_value: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Whether `number` is already used by a credit note in this instance:
    /// a consistent `GetItem` of its reservation row. Advisory, like
    /// [`Self::invoice_number_used`].
    fn credit_note_number_used(
        &self,
        instance_id: &str,
        number: u32,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn set_credit_note_pdf_key(
        &self,
        id: &str,
        key: &str,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn set_credit_note_sent(
        &self,
        id: &str,
        sent_at: u64,
        to: &[String],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Cache a finalized invoice's rendered PDF key
    /// (`finance::service::documents::download_invoice_pdf`'s first render).
    /// Conditioned on `attribute_exists(id) AND status = finalized` — a
    /// draft has no PDF to cache a key for. `Ok(false)` if the row is
    /// missing or not finalized (shouldn't happen: the caller already read
    /// the row via `require_invoice_member` and rejected a draft before
    /// rendering). Rendering is deterministic from the frozen `snapshot`,
    /// so a second caller racing this one writes the same key — this is
    /// an unconditional `SET`, not a `attribute_not_exists` guard, on
    /// purpose.
    fn set_invoice_pdf_key(
        &self,
        invoice_id: &str,
        key: &str,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Re-stamp a draft's `brand_id` (`SET`, or `REMOVE` for the default
    /// brand) after its project moved to another brand, so
    /// `invoices(brandId:)` lists it under the brand it now shows.
    /// Conditioned on `status = draft`; doesn't bump `version`, which guards
    /// the item list, not the brand. `Ok(false)` when it was finalized or
    /// deleted in the meantime — finalization stamps the brand itself.
    fn set_draft_invoice_brand(
        &self,
        invoice_id: &str,
        brand_id: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Atomically allocate the next invoice number via `UpdateItem ADD` on
    /// `counter` (`id = instance_id`, attribute `last_invoice_number`) —
    /// the finance counterpart of [`super::SupportStore::increment_ticket_counter`], same
    /// gap-not-duplicate reasoning.
    fn increment_invoice_counter(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<u64>> + Send;
    /// Read the counter's current value without incrementing it — `0` if
    /// the attribute is absent (no invoice finalized yet). Backs
    /// `FinanceSettingsInfo.nextInvoiceNumber` (`= this + 1`), read lazily
    /// by that one field's resolver rather than on every `Instance` fetch.
    fn get_invoice_counter(&self, instance_id: &str) -> impl Future<Output = Result<u64>> + Send;
    /// `setNextInvoiceNumber`'s write path: set `last_invoice_number =
    /// new_value`, conditioned on `attribute_not_exists(last_invoice_number)
    /// OR last_invoice_number <= :new_value` — forward-only. `Ok(false)`
    /// when the condition fails ("can only move forward").
    fn set_last_invoice_number(
        &self,
        instance_id: &str,
        new_value: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Whether `number` is already used by an invoice in this instance — the
    /// check behind `finalizeInvoice(number:)`, which may claim any unused
    /// number, lower ones included: a consistent `GetItem` of its
    /// reservation row ([`invoice_number_reservation_id`], written by every
    /// [`Self::finalize_invoice`]). Advisory: the reservation's condition
    /// inside `finalize_invoice` is what actually prevents a duplicate.
    fn invoice_number_used(
        &self,
        instance_id: &str,
        number: u32,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// One page of an invoice listing, newest `list_key` first — mirrors
    /// [`Self::list_billable_items`] exactly, including the "no `Limit` on a
    /// filtered query" rule.
    fn list_invoices(
        &self,
        scope: InvoiceScope<'_>,
        filter: InvoiceListFilter,
        brand: Option<BrandFilter<'_>>,
        page: ListInvoicesPage,
    ) -> impl Future<Output = Result<Vec<Invoice>>> + Send;

    // ── brand ─────────────────────────────────────────────────────────────

    /// Replace an instance's extra brands (JSON; `REMOVE`d when empty),
    /// conditioned on the stored list still being `previous` — the same
    /// read-modify-write as [`super::SupportStore::set_broadcast_senders`], behind
    /// `addBrand`/`updateBrand`. `Ok(false)` when the instance is gone or
    /// the list changed since it was read.
    fn set_brands(
        &self,
        instance_id: &str,
        previous: &[Brand],
        brands: &[Brand],
    ) -> impl Future<Output = Result<bool>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_currency_code_accepts_three_uppercase_letters() {
        assert!(validate_currency_code("AUD").is_ok());
        assert!(validate_currency_code("USD").is_ok());
    }

    #[test]
    fn validate_currency_code_rejects_wrong_length() {
        assert!(validate_currency_code("AU").is_err());
        assert!(validate_currency_code("AUDD").is_err());
        assert!(validate_currency_code("").is_err());
    }

    #[test]
    fn validate_currency_code_rejects_lowercase_or_non_letters() {
        assert!(validate_currency_code("aud").is_err());
        assert!(validate_currency_code("A1D").is_err());
        assert!(validate_currency_code("A$D").is_err());
    }

    fn expense(detail: ExpenseDetail) -> Expense {
        Expense {
            id: "e".into(),
            instance_id: "i".into(),
            fields: ExpenseFields {
                project_id: None,
                date: "2026-07-01".into(),
                category: ExpenseCategory::PhoneInternet,
                description: None,
                detail,
                brand_id: None,
            },
            billable_item_id: None,
            receipts: vec![],
            created_by_user_id: "u".into(),
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn expense_categories_round_trip_and_group_by_tax_label() {
        for c in ExpenseCategory::ALL {
            assert_eq!(ExpenseCategory::parse(c.as_str()), Some(c));
        }
        // The pre-split category still loads.
        assert_eq!(
            ExpenseCategory::parse("rent_utilities"),
            Some(ExpenseCategory::Utilities)
        );
        assert_eq!(ExpenseCategory::parse("nope"), None);
        // `ALL` is in picker order: grouped by label, in the schedule's
        // order, and every label is reachable.
        let labels: Vec<TaxLabel> = ExpenseCategory::ALL.iter().map(|c| c.tax_label()).collect();
        assert!(labels.windows(2).all(|w| w[0] <= w[1]), "{labels:?}");
        for l in TaxLabel::ALL {
            assert!(labels.contains(&l), "{l:?} has no category");
        }
    }

    #[test]
    fn cost_is_what_was_paid_less_gst_claimed_back() {
        let materials = expense(ExpenseDetail::Purchase {
            supplier: "Hardware Co".into(),
            total_cents: 11_000,
            gst_cents: Some(1_000),
            business_use_percent: None,
            gst_not_claimable: false,
            asset: false,
        });
        assert_eq!(materials.cost_cents(true), 10_000);
        assert_eq!(materials.cost_cents(false), 11_000);
        let lunch = expense(ExpenseDetail::Purchase {
            supplier: "Cafe".into(),
            total_cents: 2_200,
            gst_cents: Some(200),
            business_use_percent: None,
            gst_not_claimable: true,
            asset: false,
        });
        // Registered, but this GST never comes back.
        assert_eq!(lunch.cost_cents(true), 2_200);
    }

    #[test]
    fn deductible_is_the_business_share_less_gst_claimed_back() {
        let half_phone = expense(ExpenseDetail::Purchase {
            supplier: "Telco".into(),
            total_cents: 11_000,
            gst_cents: Some(1_000),
            business_use_percent: Some(50),
            gst_not_claimable: false,
            asset: false,
        });
        // Registered: half the GST comes back on the BAS, so it isn't also
        // deducted.
        assert_eq!(half_phone.claimable_gst_cents(true), 500);
        assert_eq!(half_phone.deductible_cents(true), 5_000);
        // Not registered: nothing comes back; the GST is part of the cost.
        assert_eq!(half_phone.claimable_gst_cents(false), 0);
        assert_eq!(half_phone.deductible_cents(false), 5_500);

        let lunch = expense(ExpenseDetail::Purchase {
            supplier: "Cafe".into(),
            total_cents: 2_200,
            gst_cents: Some(200),
            business_use_percent: None,
            gst_not_claimable: true,
            asset: false,
        });
        assert_eq!(lunch.deductible_cents(true), 2_200);

        let trip = expense(ExpenseDetail::VehicleKm {
            distance_tenths_km: 1_000,
            rate_cents_per_km: 88,
        });
        assert_eq!(trip.deductible_cents(true), 8_800);
        assert_eq!(trip.deductible_cents(false), 8_800);
    }
}
