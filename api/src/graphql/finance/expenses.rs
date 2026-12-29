//! Expenses, their receipts and re-billing them. See
//! `finance::service::expenses`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::connection::{Connection, EmptyFields};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::finance::service::expenses;
use crate::finance::vehicle;
use crate::graphql::account::users::User;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::{DatabaseLoader, UserId};
use crate::graphql::pagination::connection;
use crate::graphql::upload::AttachmentUpload;
use crate::page::PageRequest;

use super::items::BillableItem;
use super::loaders::{BillableItemId, ProjectId};
use super::projects::Project;
use super::settings::{Brand, instance_gst_registered, load_brand};

/// `expense.category` — the fixed list (CLAUDE.md's "Expenses" house rule),
/// in picker order: grouped by the business-schedule line each reports
/// under (`Expense.taxLabel`). `VEHICLE_KM` is a cents-per-km trip; every
/// other value is a purchase.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum ExpenseCategoryType {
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

impl From<ExpenseCategoryType> for db::ExpenseCategory {
    fn from(c: ExpenseCategoryType) -> Self {
        use ExpenseCategoryType as T;
        match c {
            T::Materials => Self::Materials,
            T::Subcontractors => Self::Subcontractors,
            T::Lease => Self::Lease,
            T::Rent => Self::Rent,
            T::Interest => Self::Interest,
            T::VehicleFuel => Self::VehicleFuel,
            T::VehicleKm => Self::VehicleKm,
            T::RepairsMaintenance => Self::RepairsMaintenance,
            T::ToolsEquipment => Self::ToolsEquipment,
            T::Travel => Self::Travel,
            T::MealsEntertainment => Self::MealsEntertainment,
            T::SoftwareSubscriptions => Self::SoftwareSubscriptions,
            T::PhoneInternet => Self::PhoneInternet,
            T::Utilities => Self::Utilities,
            T::OfficeSupplies => Self::OfficeSupplies,
            T::ProfessionalFees => Self::ProfessionalFees,
            T::Insurance => Self::Insurance,
            T::AdvertisingMarketing => Self::AdvertisingMarketing,
            T::BankFees => Self::BankFees,
            T::Training => Self::Training,
            T::LicencesMemberships => Self::LicencesMemberships,
            T::PostageFreight => Self::PostageFreight,
            T::Other => Self::Other,
        }
    }
}

impl From<db::ExpenseCategory> for ExpenseCategoryType {
    fn from(c: db::ExpenseCategory) -> Self {
        use db::ExpenseCategory as C;
        match c {
            C::Materials => Self::Materials,
            C::Subcontractors => Self::Subcontractors,
            C::Lease => Self::Lease,
            C::Rent => Self::Rent,
            C::Interest => Self::Interest,
            C::VehicleFuel => Self::VehicleFuel,
            C::VehicleKm => Self::VehicleKm,
            C::RepairsMaintenance => Self::RepairsMaintenance,
            C::ToolsEquipment => Self::ToolsEquipment,
            C::Travel => Self::Travel,
            C::MealsEntertainment => Self::MealsEntertainment,
            C::SoftwareSubscriptions => Self::SoftwareSubscriptions,
            C::PhoneInternet => Self::PhoneInternet,
            C::Utilities => Self::Utilities,
            C::OfficeSupplies => Self::OfficeSupplies,
            C::ProfessionalFees => Self::ProfessionalFees,
            C::Insurance => Self::Insurance,
            C::AdvertisingMarketing => Self::AdvertisingMarketing,
            C::BankFees => Self::BankFees,
            C::Training => Self::Training,
            C::LicencesMemberships => Self::LicencesMemberships,
            C::PostageFreight => Self::PostageFreight,
            C::Other => Self::Other,
        }
    }
}

/// The line of the ATO's Business and professional items schedule an
/// expense is reported under — see `db::TaxLabel`. Derived from the
/// category, never stored.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum TaxLabelType {
    CostOfSales,
    Contractors,
    LeaseExpenses,
    RentExpenses,
    InterestExpenses,
    MotorVehicle,
    RepairsMaintenance,
    AllOther,
}

impl From<db::TaxLabel> for TaxLabelType {
    fn from(l: db::TaxLabel) -> Self {
        use db::TaxLabel as L;
        match l {
            L::CostOfSales => Self::CostOfSales,
            L::Contractors => Self::Contractors,
            L::LeaseExpenses => Self::LeaseExpenses,
            L::RentExpenses => Self::RentExpenses,
            L::InterestExpenses => Self::InterestExpenses,
            L::MotorVehicle => Self::MotorVehicle,
            L::RepairsMaintenance => Self::RepairsMaintenance,
            L::AllOther => Self::AllOther,
        }
    }
}

/// `createExpense`/`updateExpense`'s argument (update is a full replace).
/// Which fields apply depends on `category` — see
/// `finance::expense::validate_expense_input`:
///
/// - A purchase (every category but `VEHICLE_KM`): `supplier` and
///   `amountCents` (integer cents, **GST-inclusive** — what was paid) are
///   required; `gstCents` (the GST included in that amount) is optional —
///   omit it for a GST-free purchase; `businessUsePercent` (`1..=100`,
///   default 100) is the share that was for the business, scaling what the
///   GST report counts; `gstNotClaimable` marks GST that was paid but can't
///   be claimed back (entertainment, or bought before GST registration);
///   `asset` marks a depreciating asset; `distanceKm` is refused.
/// - A vehicle trip (`VEHICLE_KM`): `distanceKm` (a decimal string, ≤ 1 dp,
///   `0 < d ≤ 5000`) and `description` (the trip's business purpose) are
///   required; `supplier`/`amountCents`/`gstCents` are refused — the
///   amount is distance × the ATO cents-per-km rate for the date's
///   financial year.
/// - `projectId` is optional; omit it for an expense that isn't for a
///   particular job.
#[derive(InputObject, Clone, Debug)]
pub struct ExpenseInput {
    pub project_id: Option<ID>,
    /// The brand this expense counts toward; omitted or `"default"` means
    /// the default brand.
    pub brand_id: Option<ID>,
    pub date: String,
    pub category: ExpenseCategoryType,
    pub description: Option<String>,
    pub supplier: Option<String>,
    pub amount_cents: Option<i64>,
    pub gst_cents: Option<i64>,
    pub business_use_percent: Option<i32>,
    #[graphql(default)]
    pub gst_not_claimable: bool,
    /// A depreciating asset (purchases only) — see `Expense.asset`.
    #[graphql(default)]
    pub asset: bool,
    pub distance_km: Option<String>,
}

impl From<ExpenseInput> for expenses::ExpenseInput {
    fn from(i: ExpenseInput) -> Self {
        Self {
            project_id: i.project_id.map(|id| id.0),
            brand_id: i.brand_id.map(|id| id.0),
            date: i.date,
            category: i.category.into(),
            description: i.description,
            supplier: i.supplier,
            amount_cents: i.amount_cents,
            gst_cents: i.gst_cents,
            business_use_percent: i.business_use_percent,
            gst_not_claimable: i.gst_not_claimable,
            asset: i.asset,
            distance_km: i.distance_km,
        }
    }
}

/// An `expense` row, exposed to its finance instance's members. See
/// `db::Expense`.
#[derive(Debug, PartialEq)]
pub struct Expense<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Expense,
}

impl<A: App + HasDb + Send + Sync> Expense<A> {
    pub fn new(rec: db::Expense) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Expense<A> {
    fn clone(&self) -> Self {
        Self::new(self.rec.clone())
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Expense<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    /// The project this expense is for, or `null`. Dataloaded.
    async fn project(&self, ctx: &Context<'_>) -> Result<Option<Project<A>>> {
        let Some(project_id) = &self.rec.fields.project_id else {
            return Ok(None);
        };
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        Ok(loader
            .load_one(ProjectId(ID(project_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
            .map(Project::new))
    }
    /// `YYYY-MM-DD`.
    async fn date(&self) -> &str {
        &self.rec.fields.date
    }
    /// The brand this expense counts toward.
    async fn brand(&self, ctx: &Context<'_>) -> Result<Brand> {
        load_brand::<A>(
            ctx,
            &self.rec.instance_id,
            self.rec.fields.brand_id.as_deref(),
        )
        .await
    }
    async fn category(&self) -> ExpenseCategoryType {
        self.rec.fields.category.into()
    }
    /// Optional for a purchase; a trip's business purpose for `VEHICLE_KM`.
    async fn description(&self) -> Option<&str> {
        self.rec.fields.description.as_deref()
    }
    /// `null` for a vehicle trip.
    async fn supplier(&self) -> Option<&str> {
        match &self.rec.fields.detail {
            db::ExpenseDetail::Purchase { supplier, .. } => Some(supplier),
            db::ExpenseDetail::VehicleKm { .. } => None,
        }
    }
    /// What it cost, in cents: the GST-inclusive amount paid for a purchase;
    /// round-half-up(distance × rate) for a trip, computed here, never
    /// stored.
    async fn amount_cents(&self) -> i64 {
        self.rec.total_cents()
    }
    /// The GST included in `amountCents`; `null` when GST-free, and always
    /// for a trip.
    async fn gst_cents(&self) -> Option<i64> {
        match &self.rec.fields.detail {
            db::ExpenseDetail::Purchase { gst_cents, .. } => *gst_cents,
            db::ExpenseDetail::VehicleKm { .. } => None,
        }
    }
    /// The share that was for the business, `1..=100` — always 100 for a
    /// trip.
    async fn business_use_percent(&self) -> i32 {
        self.rec.business_use_percent() as i32
    }
    /// The GST was paid but can't be claimed back.
    async fn gst_not_claimable(&self) -> bool {
        matches!(
            self.rec.fields.detail,
            db::ExpenseDetail::Purchase {
                gst_not_claimable: true,
                ..
            }
        )
    }
    /// A depreciating asset: something durable bought for the business
    /// rather than a running cost. Left out of the expense totals and
    /// listed separately for the accountant to write off or depreciate;
    /// a capital purchase (G10) in the GST report. Always `false` for a
    /// trip.
    async fn asset(&self) -> bool {
        self.rec.is_asset()
    }
    /// The business-schedule line it's reported under, from its category.
    async fn tax_label(&self) -> TaxLabelType {
        self.rec.fields.category.tax_label().into()
    }
    /// The GST the GST report claims for it: the business share of
    /// `gstCents`, or `0` when it isn't claimable — including whenever the
    /// instance isn't registered for GST.
    async fn claimable_gst_cents(&self, ctx: &Context<'_>) -> Result<i64> {
        let registered = instance_gst_registered::<A>(ctx, &self.rec.instance_id).await?;
        Ok(self.rec.claimable_gst_cents(registered))
    }
    /// The income-tax deduction: the business share of `amountCents`, less
    /// `claimableGstCents`. For a trip, `amountCents`. For an `asset`, the
    /// business share of its cost — for the accountant to write off or
    /// depreciate, not necessarily this year's deduction.
    async fn deductible_cents(&self, ctx: &Context<'_>) -> Result<i64> {
        let registered = instance_gst_registered::<A>(ctx, &self.rec.instance_id).await?;
        Ok(self.rec.deductible_cents(registered))
    }
    /// A trip's distance, as its shortest decimal string (`"12.5"`) —
    /// the form `ExpenseInput.distanceKm` accepts. `null` for a purchase.
    async fn distance_km(&self) -> Option<String> {
        match &self.rec.fields.detail {
            db::ExpenseDetail::VehicleKm {
                distance_tenths_km, ..
            } => Some(vehicle::format_distance_km(*distance_tenths_km)),
            db::ExpenseDetail::Purchase { .. } => None,
        }
    }
    /// The ATO rate this trip was claimed at, stored when it was written.
    /// `null` for a purchase.
    async fn rate_cents_per_km(&self) -> Option<i64> {
        match &self.rec.fields.detail {
            db::ExpenseDetail::VehicleKm {
                rate_cents_per_km, ..
            } => Some(*rate_cents_per_km),
            db::ExpenseDetail::Purchase { .. } => None,
        }
    }
    /// The billable item `rebillExpense` made from this expense, if any.
    /// An expense that has been re-billed can't be deleted.
    async fn rebilled_item(&self, ctx: &Context<'_>) -> Result<Option<BillableItem<A>>> {
        let Some(item_id) = &self.rec.billable_item_id else {
            return Ok(None);
        };
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let item = loader
            .load_one(BillableItemId(ID(item_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load billable item via DataLoader: {}", e))?;
        Ok(item.map(BillableItem::new))
    }
    /// The uploaded receipt files, oldest first — download one with
    /// `downloadExpenseReceipt`.
    async fn receipts(&self) -> Vec<ExpenseReceiptInfo> {
        self.rec
            .receipts
            .iter()
            .map(ExpenseReceiptInfo::from)
            .collect()
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment.
    async fn created_by(&self, ctx: &Context<'_>) -> Result<Option<User<A>>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rec = loader
            .load_one(UserId(ID(self.rec.created_by_user_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load createdBy via DataLoader: {}", e))?;
        Ok(rec.map(User::new))
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

/// `vehicleKmSummary`: the caller's own cents-per-km trips in one financial
/// year, against the ATO's 5,000 km cap. Informational — nothing enforces
/// the cap.
#[derive(SimpleObject, Clone, Debug)]
pub struct VehicleKmSummary {
    /// The calendar year the financial year starts in (`2026` = FY
    /// 2026–27, 1 July 2026 – 30 June 2027).
    pub financial_year: i32,
    /// `"2026–27"`.
    pub financial_year_label: String,
    /// Total distance, as a decimal string (`"1240.5"`).
    pub total_km: String,
    /// The ATO cap: 5,000 km per car per financial year.
    pub cap_km: i64,
    /// This financial year's ATO rate, or `null` if the built-in table has
    /// none for it yet.
    pub rate_cents_per_km: Option<i64>,
}

impl From<expenses::VehicleKmSummary> for VehicleKmSummary {
    fn from(s: expenses::VehicleKmSummary) -> Self {
        Self {
            financial_year: s.financial_year,
            financial_year_label: vehicle::format_financial_year(s.financial_year),
            total_km: vehicle::format_distance_km(s.distance_tenths_km),
            cap_km: vehicle::ANNUAL_CAP_KM,
            rate_cents_per_km: s.rate_cents_per_km,
        }
    }
}

/// An expense's uploaded receipt. Download it with
/// `downloadExpenseReceipt`.
#[derive(SimpleObject, Clone, Debug)]
pub struct ExpenseReceiptInfo {
    /// What `downloadExpenseReceipt`/`removeExpenseReceipt` name.
    pub id: ID,
    pub filename: String,
    pub content_type: String,
    pub size: i64,
    /// Unix seconds.
    pub uploaded_at: i64,
}

impl From<&db::ExpenseReceipt> for ExpenseReceiptInfo {
    fn from(r: &db::ExpenseReceipt) -> Self {
        Self {
            id: ID(r.id.clone()),
            filename: r.filename.clone(),
            content_type: r.content_type.clone(),
            size: r.size as i64,
            uploaded_at: r.uploaded_at as i64,
        }
    }
}

pub(super) struct ExpensesQuery<A>(pub(super) PhantomData<A>);

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> ExpensesQuery<A> {
    /// Expenses in a finance instance — all of them, or one project's
    /// when `projectId` is given — as a Relay connection, newest `date`
    /// first. Same posture as [`Self::billable_items`]: member of
    /// `instanceId`, support instance rejected with a plain validation
    /// error, `projectId` from another instance is `NOT_FOUND`, superusers
    /// get nothing. `category` narrows to one category.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    #[allow(clippy::too_many_arguments)]
    async fn expenses(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        project_id: Option<ID>,
        category: Option<ExpenseCategoryType>,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
        first: Option<i32>,
        after: Option<String>,
    ) -> Result<Connection<String, Expense<A>, EmptyFields, EmptyFields>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let page = expenses::list(
            &**app,
            actor(ctx),
            instance_id.as_str(),
            expenses::ListExpensesInput {
                project_id: project_id.map(|id| id.0),
                category: category.map(Into::into),
                brand_id: brand_id.map(|id| id.0),
                page: PageRequest { first, after },
            },
        )
        .await?;
        Ok(connection(page, Expense::new))
    }

    /// The caller's own cents-per-km trips in `instanceId` for one
    /// financial year (`financialYear` is the year it starts in; defaults to
    /// the current one, by UTC date) against the ATO's 5,000 km cap.
    /// Self-only by construction — it only ever sums the caller's trips,
    /// since the cap applies per person. Member; support instance rejected
    /// like `expenses`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn vehicle_km_summary(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        financial_year: Option<i32>,
    ) -> Result<VehicleKmSummary> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let summary =
            expenses::vehicle_km_summary(&**app, actor(ctx), instance_id.as_str(), financial_year)
                .await?;
        Ok(summary.into())
    }
}

pub(super) struct ExpensesMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static> ExpensesMutation<A> {
    /// Record an expense in a finance instance, optionally against one
    /// of its projects. Any member (owner or agent); superusers without a
    /// membership get nothing. Rejects a support instance. See
    /// `ExpenseInput` for which fields a purchase and a vehicle trip take.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn create_expense(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: ExpenseInput,
    ) -> Result<Expense<A>> {
        let row = expenses::create(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Expense::new(row))
    }

    /// Full-replace an expense — including its category (a purchase can
    /// become a trip and vice versa) and its project (omit `projectId` to
    /// detach it). Id-only, `NOT_FOUND` for missing or not yours. A trip's
    /// rate is looked up again from its (possibly new) date.
    async fn update_expense(
        &self,
        ctx: &Context<'_>,
        id: ID,
        input: ExpenseInput,
    ) -> Result<Expense<A>> {
        let row =
            expenses::update(&*self.app, actor(ctx).writer()?, id.as_str(), input.into()).await?;
        Ok(Expense::new(row))
    }

    /// Delete an expense, returning its id. Refused (`CONFLICT`) while it
    /// is re-billed — delete the billable item `rebillExpense` made first.
    async fn delete_expense(&self, ctx: &Context<'_>, id: ID) -> Result<ID> {
        let id = expenses::delete(&*self.app, actor(ctx).writer()?, id.as_str()).await?;
        Ok(ID(id))
    }

    /// Re-bill an expense to its project's client: create an UNBILLED
    /// billable item for its cost (what was paid less the GST claimed back
    /// — `db::Expense::cost_cents`; the full amount for a business not
    /// registered for GST) plus `markupPercent`
    /// (default 0, at most 1000, 2 dp), dated like the expense, linked to it
    /// so it can't be billed twice. `description` defaults to the
    /// expense's category and supplier. `gstFree` (default `false`) marks
    /// the new line GST-free. Refused for an expense with no project, on an
    /// archived project, or already re-billed (`CONFLICT`). Deleting the
    /// item frees the expense to be re-billed again.
    async fn rebill_expense(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        markup_percent: Option<String>,
        description: Option<String>,
        #[graphql(default)] gst_free: bool,
    ) -> Result<BillableItem<A>> {
        let row = expenses::rebill(
            &*self.app,
            actor(ctx).writer()?,
            expense_id.as_str(),
            expenses::RebillInput {
                markup_percent,
                description,
                gst_free,
            },
        )
        .await?;
        Ok(BillableItem::new(row))
    }

    /// Mint a presigned PUT for an expense's receipt, at
    /// `receipts/{instanceId}/{expenseId}/{random}/{filename}`. Upload the
    /// file there, then call `attachExpenseReceipt` with the returned key.
    async fn create_expense_receipt_upload(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        filename: String,
        content_type: String,
    ) -> Result<AttachmentUpload> {
        let upload = expenses::create_receipt_upload(
            &*self.app,
            actor(ctx).writer()?,
            expense_id.as_str(),
            &filename,
            &content_type,
        )
        .await?;
        Ok(AttachmentUpload {
            key: upload.key,
            upload_url: upload.upload_url,
        })
    }

    /// Attach an uploaded receipt (a key from `createExpenseReceiptUpload`
    /// for this same expense) to the expense, after any earlier ones (at most
    /// `db::MAX_EXPENSE_RECEIPTS`). Refused for a key belonging to another
    /// expense, a file that wasn't uploaded, one over 20 MB, or one already
    /// attached.
    async fn attach_expense_receipt(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        key: String,
        content_type: String,
    ) -> Result<Expense<A>> {
        let row = expenses::attach_receipt(
            &*self.app,
            actor(ctx).writer()?,
            expense_id.as_str(),
            key,
            &content_type,
        )
        .await?;
        Ok(Expense::new(row))
    }

    /// Detach one of an expense's receipts. The file stays in storage, like
    /// every receipt: it may back a tax claim.
    async fn remove_expense_receipt(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        receipt_id: ID,
    ) -> Result<Expense<A>> {
        let row = expenses::remove_receipt(
            &*self.app,
            actor(ctx).writer()?,
            expense_id.as_str(),
            receipt_id.as_str(),
        )
        .await?;
        Ok(Expense::new(row))
    }

    /// A presigned download URL for one of an expense's receipts.
    /// `NOT_FOUND` when it has no such receipt.
    async fn download_expense_receipt(
        &self,
        ctx: &Context<'_>,
        expense_id: ID,
        receipt_id: ID,
    ) -> Result<String> {
        expenses::download_receipt(
            &*self.app,
            actor(ctx),
            expense_id.as_str(),
            receipt_id.as_str(),
        )
        .await
    }
}
