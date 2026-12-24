//! `QueryRoot` and the `User` GraphQL object.
//!
//! Split into its own module the way seslogin splits `query.rs` from
//! `mutations.rs` — `graphql::mod` just wires the two together into a schema.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::connection::{Connection, EmptyFields};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, Enum, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasStorage};
use crate::auth::AuthInfo;
use crate::db;
use crate::db::Handler as _;
use crate::storage::Handler as _;
use crate::ticket_search::{self, TicketSearch};

use super::auth::{AuthGuard, AuthRequirement, is_member, is_owner};
use super::dataloader::DatabaseLoader;
use super::error::ApiError;
use super::finance::{
    CreditNote, CsvExportType, ExpenseReceiptInfo, GstReport, InvoicePaymentInfo,
    ProjectFinancialsInfo, ReceivablesReport, ReportBasisType,
};
use super::household::{
    self as hh, HouseholdAccount, HouseholdAccountCoverage, HouseholdBalanceCheck,
    HouseholdCategory, HouseholdConflict, HouseholdEnrichmentEvent, HouseholdEvent,
    HouseholdFxRate, HouseholdImportBatch, HouseholdImportChecklist, HouseholdMerchant,
    HouseholdPerson, HouseholdReviewQueue, HouseholdRule, HouseholdRuleMatchInput,
    HouseholdRuleMatches, HouseholdSpendingBasis, HouseholdSpendingFilter,
    HouseholdSpendingGroupBy, HouseholdSpendingLines, HouseholdSpendingSummary,
    HouseholdTransaction, HouseholdTransferSuggestions,
};
use super::household_portfolio::{
    self as hpf, HouseholdHoldingInfo, HouseholdInvestmentTaxYear, HouseholdPortfolio,
};
use super::household_receipts::{
    self as hr, HouseholdReceipt, HouseholdReceiptFile, HouseholdReceiptItemMatches,
};
use super::pagination::{build_connection, pagination_args};
use super::{ClientId, InstanceId, InvoiceId, ProjectId, TicketDeliveriesKey, UserId};
use crate::finance::{self, money, report, vehicle};

/// Metadata for a stored passkey credential — never the credential itself (no
/// private key material, no raw `passkey_json`).
#[derive(SimpleObject, Clone, Debug)]
pub struct PasskeyInfo {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

impl From<db::WebauthnCredential> for PasskeyInfo {
    fn from(c: db::WebauthnCredential) -> Self {
        Self {
            id: c.id,
            name: c.name,
            created_at: c.created_at as i64,
            last_used_at: c.last_used_at.map(|t| t as i64),
        }
    }
}

/// `instance.kind`, exposed over GraphQL. Immutable after creation — see
/// `db::InstanceKind`'s doc comment.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum InstanceKindType {
    Support,
    Finance,
    Household,
}

impl From<db::InstanceKind> for InstanceKindType {
    fn from(kind: db::InstanceKind) -> Self {
        match kind {
            db::InstanceKind::Support => Self::Support,
            db::InstanceKind::Finance => Self::Finance,
            db::InstanceKind::Household => Self::Household,
        }
    }
}

impl From<InstanceKindType> for db::InstanceKind {
    fn from(kind: InstanceKindType) -> Self {
        match kind {
            InstanceKindType::Support => Self::Support,
            InstanceKindType::Finance => Self::Finance,
            InstanceKindType::Household => Self::Household,
        }
    }
}

/// `membership.role`, exposed over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum MembershipRoleType {
    Owner,
    Agent,
}

impl From<db::MembershipRole> for MembershipRoleType {
    fn from(role: db::MembershipRole) -> Self {
        match role {
            db::MembershipRole::Owner => Self::Owner,
            db::MembershipRole::Agent => Self::Agent,
        }
    }
}

impl From<MembershipRoleType> for db::MembershipRole {
    fn from(role: MembershipRoleType) -> Self {
        match role {
            MembershipRoleType::Owner => Self::Owner,
            MembershipRoleType::Agent => Self::Agent,
        }
    }
}

/// A member's five staff-notification preferences, exposed over GraphQL as
/// `NotificationSettings` — see `db::NotificationSettings`'s doc comment for
/// what each field means and what it defaults to when never explicitly set.
#[derive(SimpleObject, Clone, Copy, Debug, PartialEq, Eq)]
#[graphql(name = "NotificationSettings")]
pub struct NotificationSettingsInfo {
    pub new_ticket: bool,
    pub assigned_to_me: bool,
    pub assigned_to_me_updated: bool,
    pub unassigned_updated: bool,
    pub assigned_to_others_updated: bool,
}

impl From<db::NotificationSettings> for NotificationSettingsInfo {
    fn from(s: db::NotificationSettings) -> Self {
        Self {
            new_ticket: s.new_ticket,
            assigned_to_me: s.assigned_to_me,
            assigned_to_me_updated: s.assigned_to_me_updated,
            unassigned_updated: s.unassigned_updated,
            assigned_to_others_updated: s.assigned_to_others_updated,
        }
    }
}

/// `updateNotificationSettings`'s argument — a patch over
/// [`db::NotificationSettingsPatch`]: every field optional, `null`/omitted
/// meaning "leave this one alone". See that type's doc comment.
#[derive(InputObject, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotificationSettingsInput {
    pub new_ticket: Option<bool>,
    pub assigned_to_me: Option<bool>,
    pub assigned_to_me_updated: Option<bool>,
    pub unassigned_updated: Option<bool>,
    pub assigned_to_others_updated: Option<bool>,
}

impl From<NotificationSettingsInput> for db::NotificationSettingsPatch {
    fn from(i: NotificationSettingsInput) -> Self {
        Self {
            new_ticket: i.new_ticket,
            assigned_to_me: i.assigned_to_me,
            assigned_to_me_updated: i.assigned_to_me_updated,
            unassigned_updated: i.unassigned_updated,
            assigned_to_others_updated: i.assigned_to_others_updated,
        }
    }
}

/// `inbound_address.kind`, exposed over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum AddressKindType {
    Exact,
    Wildcard,
}

impl From<db::AddressKind> for AddressKindType {
    fn from(kind: db::AddressKind) -> Self {
        match kind {
            db::AddressKind::Exact => Self::Exact,
            db::AddressKind::Wildcard => Self::Wildcard,
        }
    }
}

/// An `inbound_address` row, exposed over GraphQL. Only reachable through
/// `Instance.inboundAddresses`, which is owner-guarded — see that field's doc
/// comment.
#[derive(SimpleObject, Clone, Debug)]
pub struct InboundAddressInfo {
    pub address: String,
    pub kind: AddressKindType,
    pub created_at: i64,
}

impl From<db::InboundAddress> for InboundAddressInfo {
    fn from(a: db::InboundAddress) -> Self {
        Self {
            address: a.address,
            kind: a.kind.into(),
            created_at: a.created_at as i64,
        }
    }
}

/// One instance, exposed publicly and unauthenticated via `publicInstances` —
/// **only** the name and slug, so nothing else about a tenant (its inbound
/// addresses, its members, whether it even has any) leaks to an anonymous
/// caller browsing `/submit`.
#[derive(SimpleObject, Clone, Debug)]
pub struct PublicInstance {
    pub name: String,
    pub slug: String,
}

impl From<db::Instance> for PublicInstance {
    fn from(i: db::Instance) -> Self {
        Self {
            name: i.name,
            slug: i.slug,
        }
    }
}

/// A finance instance's seller settings and payment footer — the printed
/// "Invoice to"/seller block and payment text, per CLAUDE.md's "Finance"
/// house rule. `null` for a support instance (see
/// [`Instance::finance_settings`]). Owner-or-superuser to *write*
/// (`updateFinanceSettings`/`setNextInvoiceNumber`), but readable by any
/// member — the same posture as every other plain `Instance` field.
///
/// Generic over `A` (unlike a plain `SimpleObject`) so
/// [`Self::next_invoice_number`] can read the `counter` row lazily, through
/// `ctx` — a DB read this field alone needs, so it must not run on every
/// plain `Instance`/`financeSettings` fetch that doesn't ask for it.
#[derive(Debug, PartialEq)]
pub struct FinanceSettingsInfo<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Instance,
}

impl<A: App + HasDb + Send + Sync> FinanceSettingsInfo<A> {
    pub fn new(rec: db::Instance) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for FinanceSettingsInfo<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> FinanceSettingsInfo<A> {
    async fn business_name(&self) -> Option<&str> {
        self.rec.business_name.as_deref()
    }
    async fn business_abn(&self) -> Option<&str> {
        self.rec.business_abn.as_deref()
    }
    async fn business_address(&self) -> Option<&str> {
        self.rec.business_address.as_deref()
    }
    async fn business_phone(&self) -> Option<&str> {
        self.rec.business_phone.as_deref()
    }
    async fn business_email(&self) -> Option<&str> {
        self.rec.business_email.as_deref()
    }
    async fn payment_details(&self) -> Option<&str> {
        self.rec.payment_details.as_deref()
    }
    async fn gst_registered(&self) -> bool {
        self.rec.gst_registered
    }
    /// Defaults to `"AUD"` — see `db::Instance::currency_or_default`.
    async fn currency(&self) -> String {
        self.rec.currency_or_default().to_string()
    }
    /// Days after issue an invoice falls due, unless its project says
    /// otherwise. Defaults to 14.
    async fn payment_terms_days(&self) -> i32 {
        self.rec.payment_terms_days_or_default() as i32
    }
    /// `(counter value, or 0 if never finalized) + 1` — the number
    /// `finalizeInvoice` will assign next, and `setNextInvoiceNumber`'s
    /// argument shape. Read lazily here (a `counter` `GetItem`), not
    /// carried on `db::Instance`, so a plain `Instance`/`financeSettings`
    /// fetch that doesn't ask for this field costs nothing extra.
    async fn next_invoice_number(&self, ctx: &Context<'_>) -> Result<i32> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let counter = app.db().get_invoice_counter(&self.rec.id).await?;
        Ok(i32::try_from(counter.saturating_add(1)).unwrap_or(i32::MAX))
    }
    /// The credit-note counterpart of `nextInvoiceNumber`.
    async fn next_credit_note_number(&self, ctx: &Context<'_>) -> Result<i32> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let counter = app.db().get_credit_note_counter(&self.rec.id).await?;
        Ok(i32::try_from(counter.saturating_add(1)).unwrap_or(i32::MAX))
    }
    /// Printed before every invoice number; `""` for none.
    async fn invoice_number_prefix(&self) -> &str {
        self.rec.number_format.invoice_prefix_or_default()
    }
    /// Printed before every credit-note number; defaults to `"CN-"`.
    async fn credit_note_number_prefix(&self) -> &str {
        self.rec.number_format.credit_note_prefix_or_default()
    }
    /// Digits a number is zero-padded to; defaults to 3.
    async fn number_padding(&self) -> i32 {
        self.rec.number_format.padding_or_default() as i32
    }
}

/// `updateFinanceSettings`'s argument — full-replace, unlike
/// [`NotificationSettingsInput`]'s per-field patch: every call writes every
/// field. Every string field is required by the schema but treated as
/// "unset" when blank after trimming — see
/// `graphql::mutations::update_finance_settings`'s doc comment for the
/// REMOVE-on-blank rule this input drives.
#[derive(InputObject, Clone, Debug)]
pub struct FinanceSettingsInput {
    pub business_name: String,
    pub business_abn: String,
    pub business_address: String,
    pub business_phone: String,
    pub business_email: String,
    pub payment_details: String,
    pub gst_registered: bool,
    pub currency: String,
    /// `0..=365`; `null` resets to the default (14).
    pub payment_terms_days: Option<i32>,
}

/// `addBrand`/`updateBrand`'s argument — full replace. `name` is required;
/// every other field is optional, blank meaning "use the default brand's"
/// (the instance's finance settings) when an invoice is printed.
#[derive(InputObject, Clone, Debug)]
pub struct BrandInput {
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub payment_details: Option<String>,
}

/// `createClient`/`updateClient`'s argument (update is a full replace).
///
/// - `name`: required — the bill-to name every invoice prints.
/// - `email`: where `sendInvoice` mails by default.
/// - `paymentTermsDays`: `0..=365`, overriding the instance's terms for
///   this client's invoices; `null` uses the instance's.
#[derive(InputObject, Clone, Debug)]
pub struct ClientInput {
    pub name: String,
    pub abn: Option<String>,
    pub address: Option<String>,
    pub email: Option<String>,
    pub payment_terms_days: Option<i32>,
}

/// `createProject`'s argument.
///
/// - `clientId`: the client its invoices bill — one of the instance's,
///   not archived.
/// - `reference`: printed on its invoices, unless an invoice sets its own.
/// - `defaultUnitPriceCents`: the GST-exclusive rate a new billable item on
///   this project gets when it doesn't name one.
#[derive(InputObject, Clone, Debug)]
pub struct CreateProjectInput {
    pub client_id: ID,
    /// The brand its invoices go out under; omitted or `"default"` means
    /// the default brand.
    pub brand_id: Option<ID>,
    pub name: String,
    pub reference: Option<String>,
    pub default_unit_price_cents: Option<i64>,
}

/// `updateProject`'s argument — full-replace, including `archived`: an
/// omitted optional field is cleared.
#[derive(InputObject, Clone, Debug)]
pub struct UpdateProjectInput {
    /// Moving a project to another client changes what its drafts bill,
    /// never a finalized invoice.
    pub client_id: ID,
    /// Omitted or `"default"` means the default brand. Moving a project to
    /// another brand changes its drafts, never a finalized invoice.
    pub brand_id: Option<ID>,
    pub name: String,
    pub reference: Option<String>,
    pub default_unit_price_cents: Option<i64>,
    pub archived: bool,
}

/// An `instance` row, exposed over GraphQL to its members. Generic over `A`
/// for the same reason as [`User`] — see that type's doc comment.
#[derive(Debug, PartialEq)]
pub struct Instance<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Instance,
}

impl<A: App + HasDb + Send + Sync> Instance<A> {
    pub fn new(rec: db::Instance) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Instance<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Instance<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.name
    }
    async fn slug(&self) -> &str {
        &self.rec.slug
    }
    /// Immutable after creation — see `db::InstanceKind`'s doc comment.
    async fn kind(&self) -> InstanceKindType {
        self.rec.kind.into()
    }
    /// This instance's finance settings, or `null` for a support instance.
    /// See [`FinanceSettingsInfo`]'s doc comment.
    async fn finance_settings(&self) -> Option<FinanceSettingsInfo<A>> {
        if self.rec.kind != db::InstanceKind::Finance {
            return None;
        }
        Some(FinanceSettingsInfo::new(self.rec.clone()))
    }
    /// The names this finance instance issues under: the default brand
    /// (its own finance settings, id `"default"`) first, then every
    /// other brand in the order they were added, archived ones included.
    /// Empty for a support instance. See CLAUDE.md's "Brands" entry.
    async fn brands(&self) -> Vec<Brand> {
        if self.rec.kind != db::InstanceKind::Finance {
            return Vec::new();
        }
        all_brands(&self.rec)
    }
    async fn public_submission_enabled(&self) -> bool {
        self.rec.public_submission_enabled
    }
    // Named `from_display_name`, not `from_name`, purely to dodge an
    // async-graphql-derive quirk: the `#[Object]` macro generates an internal
    // `__FieldIdent` enum whose variants are the *literal* resolver method
    // identifiers (no case conversion) alongside its own associated function
    // `__FieldIdent::from_name(...)` — a resolver actually named `from_name`
    // collides with that generated function name and fails to compile. The
    // GraphQL field name is unaffected (`#[graphql(name = ...)]` below).
    #[graphql(name = "fromName")]
    async fn from_display_name(&self) -> &str {
        &self.rec.from_name
    }
    async fn signature(&self) -> &str {
        &self.rec.signature
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    /// Soft-delete marker — see `SCHEMA.md`'s instance soft-delete section.
    /// Reachable here (unlike most tenant data) because the admin
    /// (`adminInstances`/`adminInstance`) queries deliberately surface
    /// deleted instances too, so the web admin UI can show and restore
    /// them; a plain member-facing path never reaches a deleted instance in
    /// the first place (`instance(slug)` returns `null` for one, and
    /// `User.memberships` filters them out), so this field is harmless
    /// there too.
    async fn deleted(&self) -> bool {
        self.rec.deleted
    }

    /// Every inbound address mapped to this instance. Owner-or-superuser:
    /// per the build plan, member invites are deferred to the CLI, and
    /// inbound addressing is treated with the same "owner, not just any
    /// member" sensitivity — an agent can work tickets without being able
    /// to reconfigure where mail routes. A superuser can reach this too
    /// (admin/support), but — per the superuser boundary in `CLAUDE.md` —
    /// that is instance *settings*, not ticket access; nothing ticket-facing
    /// grants a superuser anything here.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(self.rec.id.clone()))"
    )]
    async fn inbound_addresses(&self, ctx: &Context<'_>) -> Result<Vec<InboundAddressInfo>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let addrs = app
            .db()
            .list_inbound_addresses_by_instance(&self.rec.id)
            .await?;
        Ok(addrs.into_iter().map(InboundAddressInfo::from).collect())
    }

    /// Every member of this instance and their role. Readable by any member
    /// (owner or agent) — agents hand tickets to each other, so the
    /// assignee picker needs the team list, and colleague names/emails are
    /// not sensitive within an instance — and by a superuser, whose admin UI
    /// manages membership through `addMember`/`removeMember`/`setMemberRole`
    /// (superuser-only, `graphql::mutations`); `bin/cli.rs`'s `member add`
    /// remains available for operators working outside the web UI. A
    /// colleague's `User` reached through here can't be used to see which
    /// *other* instances they belong to: `User.memberships` is
    /// self-or-superuser.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::MemberOrSuperuser(self.rec.id.clone()))")]
    async fn members(&self, ctx: &Context<'_>) -> Result<Vec<MemberInfo<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let memberships = app.db().list_memberships_by_instance(&self.rec.id).await?;
        if memberships.is_empty() {
            return Ok(vec![]);
        }
        let user_ids: Vec<&str> = memberships.iter().map(|m| m.user_id.as_str()).collect();
        let users = app.db().get_users(&user_ids).await?;
        Ok(memberships
            .into_iter()
            .zip(users)
            .filter_map(|(m, user)| {
                user.map(|u| MemberInfo {
                    user: User::new(u),
                    role: m.role.into(),
                })
            })
            .collect())
    }

    /// Every `api_token` row for this instance, oldest first — the token
    /// management page's data source. Owner-or-superuser, same posture (and
    /// same doc-comment reasoning) as [`Self::inbound_addresses`]/
    /// [`Self::members`]: an integration credential is instance *settings*,
    /// not something a plain agent needs to see or a superuser is barred
    /// from managing on an owner's behalf. The secret itself never appears
    /// here — see `createApiToken`'s doc comment for the only time it does.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(self.rec.id.clone()))"
    )]
    async fn api_tokens(&self, ctx: &Context<'_>) -> Result<Vec<ApiTokenInfo<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let mut tokens = app.db().list_api_tokens_by_instance(&self.rec.id).await?;
        tokens.sort_by_key(|t| t.created_at);
        Ok(tokens.into_iter().map(ApiTokenInfo::new).collect())
    }

    /// This instance's broadcasts, newest first (at most `first`, default
    /// 25, max 100). Owner-only — **not** superuser: a broadcast is
    /// customer communication, the ticket side of the superuser boundary in
    /// CLAUDE.md. `null`-free empty list for a finance instance, which
    /// can't send one.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(self.rec.id.clone()))")]
    async fn broadcasts(
        &self,
        ctx: &Context<'_>,
        #[graphql(default = 25)] first: i32,
    ) -> Result<Vec<Broadcast<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rows = app
            .db()
            .list_broadcasts(&self.rec.id, first.clamp(0, 100))
            .await?;
        Ok(rows.into_iter().map(Broadcast::new).collect())
    }

    /// One of this instance's broadcasts (a draft, typically, to edit it),
    /// or `null` if there's no such broadcast here. Owner-only, like
    /// [`Self::broadcasts`].
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(self.rec.id.clone()))")]
    async fn broadcast(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Broadcast<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_broadcast_consistent(id.as_str())
            .await?
            .filter(|b| b.instance_id == self.rec.id)
            .map(Broadcast::new))
    }

    /// The domains a broadcast from this instance may be sent from — the
    /// domains of its inbound addresses (`broadcast::instance_mail_domains`).
    /// Owner-only, like [`Self::broadcasts`]; empty for a finance
    /// instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(self.rec.id.clone()))")]
    async fn broadcast_from_domains(&self, ctx: &Context<'_>) -> Result<Vec<String>> {
        if self.rec.kind != db::InstanceKind::Support {
            return Ok(Vec::new());
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        let addresses = app
            .db()
            .list_inbound_addresses_by_instance(&self.rec.id)
            .await?;
        Ok(crate::broadcast::instance_mail_domains(&addresses))
    }

    /// Saved From name + address pairs to pick from when drafting a
    /// broadcast, in the order they were added (`addBroadcastSender`).
    /// Owner-only, like [`Self::broadcasts`]; empty for a finance
    /// instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::InstanceOwner(self.rec.id.clone()))")]
    async fn broadcast_senders(&self) -> Vec<BroadcastSender> {
        if self.rec.kind != db::InstanceKind::Support {
            return Vec::new();
        }
        self.rec
            .broadcast_senders
            .iter()
            .cloned()
            .map(BroadcastSender::from)
            .collect()
    }
}

/// A name a finance instance issues invoices under — see `db::Brand`.
/// The default brand (`isDefault`, id `"default"`) is the instance's own
/// finance settings, edited through `updateFinanceSettings`; any other
/// brand's unset `email`/`phone`/`address`/`paymentDetails` fall back to
/// those settings when an invoice is printed.
///
/// Its id is `brandId`, not `id`: the default brand's id is `"default"` in
/// every instance, so it must not be a client-cache key.
#[derive(SimpleObject, Clone, Debug, PartialEq, Eq)]
pub struct Brand {
    /// What `brandId` arguments take; `"default"` for the default brand.
    pub brand_id: ID,
    /// For the default brand, the business name (empty when not set yet).
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub payment_details: Option<String>,
    pub archived: bool,
    pub is_default: bool,
}

impl From<db::Brand> for Brand {
    fn from(b: db::Brand) -> Self {
        Self {
            brand_id: ID(b.id),
            name: b.name,
            email: b.email,
            phone: b.phone,
            address: b.address,
            payment_details: b.payment_details,
            archived: b.archived,
            is_default: false,
        }
    }
}

/// The default brand, built from the instance's finance settings.
pub(crate) fn default_brand(instance: &db::Instance) -> Brand {
    Brand {
        brand_id: ID(db::DEFAULT_BRAND_ID.to_string()),
        name: instance.business_name.clone().unwrap_or_default(),
        email: instance.business_email.clone(),
        phone: instance.business_phone.clone(),
        address: instance.business_address.clone(),
        payment_details: instance.payment_details.clone(),
        archived: false,
        is_default: true,
    }
}

/// The default brand, then every stored one.
pub(crate) fn all_brands(instance: &db::Instance) -> Vec<Brand> {
    std::iter::once(default_brand(instance))
        .chain(instance.brands.iter().cloned().map(Brand::from))
        .collect()
}

/// The brand `brand_id` names on `instance` — the default brand for `None`
/// (and for an id the instance doesn't have).
pub(crate) fn brand_for(instance: &db::Instance, brand_id: Option<&str>) -> Brand {
    finance::brand::find(instance, brand_id)
        .cloned()
        .map(Brand::from)
        .unwrap_or_else(|| default_brand(instance))
}

/// Resolve a row's brand through the dataloaded instance.
pub(crate) async fn load_brand<A: App + HasDb + Send + Sync + 'static>(
    ctx: &Context<'_>,
    instance_id: &str,
    brand_id: Option<&str>,
) -> Result<Brand> {
    let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
    let instance = loader
        .load_one(InstanceId(ID(instance_id.to_string())))
        .await
        .map_err(|e| anyhow!("Failed to load instance via DataLoader: {}", e))?
        .ok_or_else(|| anyhow!("Instance with ID {instance_id} missing"))?;
    Ok(brand_for(&instance, brand_id))
}

/// Whether the instance is registered for GST — what decides whether an
/// expense's GST is claimed back or is part of its cost. Dataloaded.
pub(crate) async fn instance_gst_registered<A: App + HasDb + Send + Sync + 'static>(
    ctx: &Context<'_>,
    instance_id: &str,
) -> Result<bool> {
    let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
    let instance = loader
        .load_one(InstanceId(ID(instance_id.to_string())))
        .await
        .map_err(|e| anyhow!("Failed to load instance via DataLoader: {}", e))?
        .ok_or_else(|| anyhow!("Instance with ID {instance_id} missing"))?;
    Ok(instance.gst_registered)
}

/// Validate an optional `brandId` filter argument against `instance`.
pub(crate) fn brand_filter_arg<'a>(
    instance: &db::Instance,
    brand_id: Option<&'a ID>,
) -> Result<Option<db::BrandFilter<'a>>> {
    brand_id
        .map(|id| finance::brand::validate_filter(instance, id.as_str()))
        .transpose()
        .map_err(|e| anyhow!(e))
}

/// A saved broadcast sender — see `db::BroadcastSender`.
#[derive(SimpleObject, Clone, Debug, PartialEq, Eq)]
pub struct BroadcastSender {
    pub id: ID,
    pub name: String,
    pub address: String,
}

impl From<db::BroadcastSender> for BroadcastSender {
    fn from(s: db::BroadcastSender) -> Self {
        Self {
            id: ID(s.id),
            name: s.name,
            address: s.address,
        }
    }
}

/// One member of an instance: the user, and their role in this instance
/// specifically (a user's role can differ across the instances they belong
/// to).
#[derive(Debug, PartialEq)]
pub struct MemberInfo<A: App + HasDb + Send + Sync> {
    user: User<A>,
    role: MembershipRoleType,
}

impl<A: App + HasDb + Send + Sync> Clone for MemberInfo<A> {
    fn clone(&self) -> Self {
        Self {
            user: self.user.clone(),
            role: self.role,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> MemberInfo<A> {
    async fn user(&self) -> &User<A> {
        &self.user
    }
    async fn role(&self) -> MembershipRoleType {
        self.role
    }
}

/// An `api_token` row, exposed over GraphQL. Reachable only through
/// `Instance.apiTokens` (owner-or-superuser — see that field's doc comment)
/// and as the payload of `createApiToken`/`updateApiToken`. **Never carries
/// the secret or its hash** — `createApiToken`'s `CreatedApiToken.token` is
/// the one and only place the full secret is ever returned.
#[derive(Debug, PartialEq)]
pub struct ApiTokenInfo<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::ApiToken,
}

impl<A: App + HasDb + Send + Sync> ApiTokenInfo<A> {
    pub fn new(rec: db::ApiToken) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for ApiTokenInfo<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> ApiTokenInfo<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.name
    }
    async fn enabled(&self) -> bool {
        self.rec.enabled
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn last_used_at(&self) -> Option<i64> {
        self.rec.last_used_at.map(|t| t as i64)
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
}

/// `sendBroadcast`'s argument. `fromName` defaults to the instance's own
/// from-name. See `broadcast::validate` for every rule.
#[derive(InputObject, Clone, Debug)]
pub struct SendBroadcastInput {
    pub from_address: String,
    pub from_name: Option<String>,
    pub subject: String,
    pub body: String,
    pub recipients: Vec<String>,
}

/// `saveBroadcastDraft`'s argument: the whole draft, every time (a full
/// replace, like `updateFinanceSettings`). `id` absent creates a new
/// draft. `html` absent makes it a plain-text broadcast; with `html`,
/// `body` is the optional plain-text version (blank derives one). See
/// `broadcast::validate` and `broadcast_html::process`.
#[derive(InputObject, Clone, Debug)]
pub struct SaveBroadcastDraftInput {
    pub id: Option<ID>,
    pub from_address: String,
    pub from_name: Option<String>,
    pub subject: String,
    #[graphql(default)]
    pub body: String,
    pub html: Option<String>,
    /// Uploaded images for the HTML's relative references
    /// (`createBroadcastAssetUpload`), applied by rewriting them to `url`.
    #[graphql(default)]
    pub asset_urls: Vec<BroadcastAssetUrlInput>,
    #[graphql(default)]
    pub recipients: Vec<String>,
}

/// One relative image path in a draft's HTML (`images/logo.png`) and the
/// public URL its file was uploaded to.
#[derive(InputObject, Clone, Debug)]
pub struct BroadcastAssetUrlInput {
    pub path: String,
    pub url: String,
}

/// `BroadcastRecipient.sendStatus` — see `db::BroadcastSendStatus`.
#[derive(Enum, Copy, Clone, Debug, PartialEq, Eq)]
pub enum BroadcastSendStatusType {
    Pending,
    Sending,
    Sent,
    Failed,
    Suppressed,
}

impl From<db::BroadcastSendStatus> for BroadcastSendStatusType {
    fn from(s: db::BroadcastSendStatus) -> Self {
        match s {
            db::BroadcastSendStatus::Pending => Self::Pending,
            db::BroadcastSendStatus::Sending => Self::Sending,
            db::BroadcastSendStatus::Sent => Self::Sent,
            db::BroadcastSendStatus::Failed => Self::Failed,
            db::BroadcastSendStatus::Suppressed => Self::Suppressed,
        }
    }
}

/// `BroadcastRecipient.deliveryStatus` — see `db::DeliveryStatus`.
#[derive(Enum, Copy, Clone, Debug, PartialEq, Eq)]
pub enum DeliveryStatusType {
    Delayed,
    Delivered,
    Bounced,
    Rejected,
    Complained,
}

impl From<db::DeliveryStatus> for DeliveryStatusType {
    fn from(s: db::DeliveryStatus) -> Self {
        match s {
            db::DeliveryStatus::Delayed => Self::Delayed,
            db::DeliveryStatus::Delivered => Self::Delivered,
            db::DeliveryStatus::Bounced => Self::Bounced,
            db::DeliveryStatus::Rejected => Self::Rejected,
            db::DeliveryStatus::Complained => Self::Complained,
        }
    }
}

/// One recipient of a broadcast: what happened when it was sent
/// (`sendStatus`/`error`), and what SES reported afterwards
/// (`deliveryStatus`/`deliveryDetail`, `null` until an event arrives — see
/// `broadcast_events`).
#[derive(SimpleObject, Clone, Debug, PartialEq)]
#[graphql(name = "BroadcastRecipient")]
pub struct BroadcastRecipientInfo {
    pub email: String,
    pub send_status: BroadcastSendStatusType,
    pub error: Option<String>,
    pub delivery_status: Option<DeliveryStatusType>,
    pub delivery_detail: Option<String>,
    pub delivery_updated_at: Option<i64>,
    /// When SES first saw this copy opened (its tracking pixel loaded) —
    /// approximate: some mail apps load images up front, others block them.
    pub opened_at: Option<i64>,
    /// When SES first saw a link in this copy followed.
    pub clicked_at: Option<i64>,
}

impl From<db::BroadcastRecipient> for BroadcastRecipientInfo {
    fn from(r: db::BroadcastRecipient) -> Self {
        Self {
            email: r.email,
            send_status: r.send_status.into(),
            error: r.error,
            delivery_status: r.delivery_status.map(Into::into),
            delivery_detail: r.delivery_detail,
            delivery_updated_at: r.delivery_updated_at.map(|t| t as i64),
            opened_at: r.first_opened_at.map(|t| t as i64),
            clicked_at: r.first_clicked_at.map(|t| t as i64),
        }
    }
}

/// One recipient's delivery status for a ticket message — see
/// `TicketMessage.deliveries`.
#[derive(SimpleObject, Clone, Debug, PartialEq)]
#[graphql(name = "MessageDelivery")]
pub struct MessageDeliveryInfo {
    pub email: String,
    pub status: DeliveryStatusType,
    pub detail: Option<String>,
    pub updated_at: i64,
}

impl From<db::MessageDelivery> for MessageDeliveryInfo {
    fn from(d: db::MessageDelivery) -> Self {
        Self {
            email: d.email,
            status: d.status.into(),
            detail: d.detail,
            updated_at: d.updated_at as i64,
        }
    }
}

/// A `broadcast` row — see CLAUDE.md's "Broadcasts" entry. Reached only
/// through owner-guarded fields (`Instance.broadcasts`, `sendBroadcast`).
#[derive(Debug, PartialEq)]
pub struct Broadcast<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Broadcast,
}

impl<A: App + HasDb + Send + Sync> Broadcast<A> {
    pub fn new(rec: db::Broadcast) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }

    fn count(&self, f: impl Fn(&db::BroadcastRecipient) -> bool) -> i32 {
        self.rec.recipients.iter().filter(|r| f(r)).count() as i32
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Broadcast<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Broadcast<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn from_address(&self) -> &str {
        &self.rec.from_address
    }
    /// Named `sender_name`, not `from_name` — see `Instance.fromName`'s
    /// comment for the async-graphql quirk.
    #[graphql(name = "fromName")]
    async fn sender_name(&self) -> &str {
        &self.rec.from_name
    }
    async fn reply_to(&self) -> &str {
        &self.rec.reply_to
    }
    async fn subject(&self) -> &str {
        &self.rec.subject
    }
    /// The plain-text body — for an HTML broadcast, its own plain-text
    /// version, empty when it uses one derived from the HTML.
    async fn body(&self) -> &str {
        &self.rec.body_text
    }
    /// An HTML broadcast's body as it is (or will be) sent: sanitized, with
    /// every uploaded image at its hosted URL (`broadcast_html::process`).
    /// `null` for a plain-text broadcast. Render it only somewhere it can't
    /// run as the viewer — the web app uses a sandboxed `<iframe>`.
    async fn html(&self) -> Option<&str> {
        self.rec.body_html.as_deref()
    }
    /// Relative images in `html` with no uploaded file yet. A draft with any
    /// can't be test-sent or sent.
    async fn missing_assets(&self) -> Vec<String> {
        self.rec
            .body_html
            .as_deref()
            .map(crate::broadcast_html::missing_assets)
            .unwrap_or_default()
    }
    /// Saved but not sent (`saveBroadcastDraft`) — nothing is queued until
    /// `sendBroadcastDraft`.
    async fn is_draft(&self) -> bool {
        self.rec.draft
    }
    /// When a test copy of this version of the draft was last sent
    /// (`sendBroadcastTest`); `null` if never, or if it was edited since.
    async fn last_test_sent_at(&self) -> Option<i64> {
        self.rec.last_test_sent_at.map(|t| t as i64)
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn recipients(&self) -> Vec<BroadcastRecipientInfo> {
        self.rec
            .recipients
            .iter()
            .cloned()
            .map(BroadcastRecipientInfo::from)
            .collect()
    }
    async fn recipient_count(&self) -> i32 {
        self.rec.recipients.len() as i32
    }
    /// Still sending: more batches are queued. The worker sends
    /// `broadcast::BATCH_SIZE` recipients every
    /// `broadcast::BATCH_INTERVAL_SECS` — see `crate::broadcast_send`.
    async fn in_progress(&self) -> bool {
        self.rec.in_progress()
    }
    /// Waiting for a later batch.
    async fn pending_count(&self) -> i32 {
        self.count(|r| r.send_status == db::BroadcastSendStatus::Pending)
    }
    /// When the next batch is due (epoch seconds); `null` once done.
    async fn next_batch_at(&self) -> Option<i64> {
        self.rec.next_batch_at.map(|t| t as i64)
    }
    /// When the last pending recipient is expected to be sent (epoch
    /// seconds), at the current pace; `null` once done.
    async fn estimated_finish_at(&self) -> Option<i64> {
        let pending = self
            .rec
            .recipients
            .iter()
            .filter(|r| r.send_status == db::BroadcastSendStatus::Pending)
            .count();
        self.rec
            .next_batch_at
            .map(|at| (at + crate::broadcast_send::estimated_duration_secs(pending)) as i64)
    }
    async fn sent_count(&self) -> i32 {
        self.count(|r| r.send_status == db::BroadcastSendStatus::Sent)
    }
    async fn failed_count(&self) -> i32 {
        self.count(|r| r.send_status == db::BroadcastSendStatus::Failed)
    }
    /// Skipped because the address is on the suppression list.
    async fn suppressed_count(&self) -> i32 {
        self.count(|r| r.send_status == db::BroadcastSendStatus::Suppressed)
    }
    async fn delivered_count(&self) -> i32 {
        self.count(|r| r.delivery_status == Some(db::DeliveryStatus::Delivered))
    }
    /// Bounced or rejected — either way, it never arrived.
    async fn bounced_count(&self) -> i32 {
        self.count(|r| {
            matches!(
                r.delivery_status,
                Some(db::DeliveryStatus::Bounced | db::DeliveryStatus::Rejected)
            )
        })
    }
    async fn complained_count(&self) -> i32 {
        self.count(|r| r.delivery_status == Some(db::DeliveryStatus::Complained))
    }
    /// Recipients whose copy SES saw opened — approximate, see
    /// `BroadcastRecipient.openedAt`.
    async fn opened_count(&self) -> i32 {
        self.count(|r| r.first_opened_at.is_some())
    }
    async fn clicked_count(&self) -> i32 {
        self.count(|r| r.first_clicked_at.is_some())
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
}

/// `createApiToken`'s result: the freshly minted [`ApiTokenInfo`] alongside
/// `token`, the full secret — see that mutation's doc comment for why this
/// is the one and only place it appears. Generic over `A` for the same
/// reason as [`Instance`]/[`ApiTokenInfo`] themselves (composes with
/// `build_schema`'s per-binary `A`); not a `#[derive(SimpleObject)]` like
/// [`super::mutations::AttachmentUpload`] because `ApiTokenInfo<A>` is itself
/// a `#[Object]` type carrying `A`'s bounds, not a plain value type.
#[derive(Debug, PartialEq)]
pub struct CreatedApiToken<A: App + HasDb + Send + Sync> {
    token: String,
    api_token: ApiTokenInfo<A>,
}

impl<A: App + HasDb + Send + Sync> CreatedApiToken<A> {
    pub fn new(token: String, api_token: ApiTokenInfo<A>) -> Self {
        Self { token, api_token }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> CreatedApiToken<A> {
    async fn token(&self) -> &str {
        &self.token
    }
    async fn api_token(&self) -> &ApiTokenInfo<A> {
        &self.api_token
    }
}

/// One of the caller's own memberships: which instance, and their role in it.
/// Backs `User.memberships` (i.e. `me.memberships`), which `adminUser` also
/// reuses for a superuser looking up someone else's memberships — see that
/// field's doc comment. `user_id` is carried alongside `instance`/`role`
/// purely so [`Self::notification_settings`] can enforce its self-only
/// guard without a second DB round trip; `settings` is loaded once here
/// (from the same `db::Membership` row `role` already came from) rather
/// than re-fetched by that resolver.
#[derive(Debug, PartialEq)]
pub struct MembershipInfo<A: App + HasDb + Send + Sync> {
    user_id: String,
    instance: Instance<A>,
    role: MembershipRoleType,
    settings: db::NotificationSettings,
}

impl<A: App + HasDb + Send + Sync> MembershipInfo<A> {
    /// Construct directly from already-loaded parts — used by
    /// `graphql::mutations::update_notification_settings`, which builds its
    /// response from the membership row it just patched rather than a fresh
    /// `User.memberships` read.
    pub fn new(
        user_id: String,
        instance: Instance<A>,
        role: MembershipRoleType,
        settings: db::NotificationSettings,
    ) -> Self {
        Self {
            user_id,
            instance,
            role,
            settings,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for MembershipInfo<A> {
    fn clone(&self) -> Self {
        Self {
            user_id: self.user_id.clone(),
            instance: self.instance.clone(),
            role: self.role,
            settings: self.settings,
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> MembershipInfo<A> {
    async fn instance(&self) -> &Instance<A> {
        &self.instance
    }
    async fn role(&self) -> MembershipRoleType {
        self.role
    }

    /// This member's own staff-notification preferences for this instance.
    /// **Self only** — the same defence-in-depth reasoning as
    /// `User::passkeys`: `adminUser` lets a superuser reach another user's
    /// `memberships`, and notification preferences are exactly the kind of
    /// per-person setting that shouldn't leak to a lookup, even though
    /// (unlike passkeys) there's no credential material involved.
    /// `FORBIDDEN`, not the defaults, for anyone but the member themselves —
    /// an innocuous-looking default response would be the wrong failure
    /// mode here too, for the same reason `User::passkeys` doesn't return an
    /// empty list.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn notification_settings(&self, ctx: &Context<'_>) -> Result<NotificationSettingsInfo> {
        let Some(AuthInfo::User { id, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        if id != &self.user_id {
            return Err(
                ApiError::forbidden("Cannot view another member's notification settings").into(),
            );
        }
        Ok(self.settings.into())
    }
}

/// A `user` row, exposed over GraphQL. Generic over `A` (rather than holding a
/// concrete app type) so it composes with `build_schema`'s per-binary `A`, the
/// same reason `MutationRoot<A>` is generic — see `graphql::mod`'s doc comment.
#[derive(Debug, PartialEq)]
pub struct User<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::User,
}

impl<A: App + HasDb + Send + Sync> User<A> {
    pub fn new(rec: db::User) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for User<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> User<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn email(&self) -> &str {
        &self.rec.email
    }
    async fn name(&self) -> &str {
        &self.rec.name
    }
    async fn enabled(&self) -> bool {
        self.rec.enabled
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn access_time(&self) -> Option<i64> {
        self.rec.access_time.map(|t| t as i64)
    }
    /// Mirrors `db::User::superuser`. Readable on any `User` object (not
    /// self-guarded like [`Self::passkeys`]) — knowing *whether* someone is
    /// a superuser is not itself sensitive the way passkey credential
    /// metadata is, and the admin user list needs to show it for every row.
    /// It cannot be *set* over GraphQL either way — see
    /// `db::User::superuser`'s doc comment.
    #[graphql(name = "isSuperuser")]
    async fn is_superuser(&self) -> bool {
        self.rec.superuser
    }

    /// The caller's own registered passkeys. **Self only**: now that
    /// `adminUser` lets a superuser look up any user's record, this can no
    /// longer rely on the only path to a `User` object being `me` — a
    /// superuser fetching someone else's passkey *metadata* (registration
    /// time, credential id) would still be a real information leak, even
    /// though it carries no private key material. `FORBIDDEN`, not an empty
    /// list, for anyone but the user themselves (including a superuser) —
    /// an empty list would be indistinguishable from "this user has no
    /// passkeys" and invite exactly the kind of admin-lookup probing this
    /// guard exists to prevent.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn passkeys(&self, ctx: &Context<'_>) -> Result<Vec<PasskeyInfo>> {
        let Some(AuthInfo::User { id, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        if id != &self.rec.id {
            return Err(ApiError::forbidden("Cannot view another user's passkeys").into());
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        let creds = app
            .db()
            .list_webauthn_credentials_by_user(&self.rec.id)
            .await?;
        Ok(creds.into_iter().map(PasskeyInfo::from).collect())
    }

    /// The caller's own "connected AI apps" (OAuth grants), newest first.
    /// **Self only**, exactly like [`Self::passkeys`] and for the same reason:
    /// `adminUser` lets a superuser look up any user's record, and which AI
    /// clients someone has authorized is theirs to see — `FORBIDDEN`, not an
    /// empty list, for anyone but the user themselves (superusers included).
    /// Filters out anything already past its TTL, since DynamoDB's deletion
    /// lags real expiry.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn oauth_grants(&self, ctx: &Context<'_>) -> Result<Vec<OAuthGrant>> {
        let Some(AuthInfo::User { id, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        if id != &self.rec.id {
            return Err(ApiError::forbidden("Cannot view another user's connected apps").into());
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        let now = crate::clock::now_sec();
        let mut grants = app
            .db()
            .list_oauth_grants_by_user(&self.rec.id)
            .await?
            .into_iter()
            .filter(|g| g.expires_at > now && g.refresh_expires_at > now)
            .collect::<Vec<_>>();
        grants.sort_by_key(|g| std::cmp::Reverse(g.created_at));
        Ok(grants.into_iter().map(OAuthGrant::new).collect())
    }

    /// Every (non-deleted) instance this user belongs to, and their role in
    /// each — the instance switcher's data source, and also what the admin
    /// user page uses to show a looked-up user's memberships (see this
    /// field's use from `adminUser`: reusing it here, rather than adding a
    /// superuser-only duplicate, keeps "which instances is this user a
    /// member of" defined in exactly one resolver). Deleted instances are
    /// filtered out — see `SCHEMA.md`'s instance soft-delete section for why
    /// this, not a DB-level filter, is where that happens. Same
    /// defence-in-depth guard as [`Self::passkeys`] used to be — unlike
    /// passkeys, a superuser may read it too: reading who belongs to which
    /// instance (not the credentials themselves) is the thing a superuser
    /// legitimately needs `adminUser` for. Anyone else gets `FORBIDDEN` —
    /// `Instance.members` and `Ticket.assignee` hand any member a colleague's
    /// `User`, and which *other* instances (other tenants) that colleague
    /// belongs to is none of their business.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn memberships(&self, ctx: &Context<'_>) -> Result<Vec<MembershipInfo<A>>> {
        let Some(AuthInfo::User {
            id,
            is_superuser,
            memberships: own,
            grant_id,
            ..
        }) = ctx.data_opt::<AuthInfo>()
        else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        if id != &self.rec.id && !*is_superuser {
            return Err(ApiError::forbidden("Cannot view another user's memberships").into());
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        let mut memberships = app.db().list_memberships_by_user(&self.rec.id).await?;
        // An MCP connection limited to some instances (`oauth::limit_auth_info`)
        // must not learn the names of the others from its own user's record:
        // this reads the table afresh, so narrow it to what the caller holds.
        if grant_id.is_some() && id == &self.rec.id {
            memberships.retain(|m| own.iter().any(|o| o.instance_id == m.instance_id));
        }
        if memberships.is_empty() {
            return Ok(vec![]);
        }
        let instance_ids: Vec<&str> = memberships.iter().map(|m| m.instance_id.as_str()).collect();
        let instances = app.db().get_instances(&instance_ids).await?;
        Ok(memberships
            .into_iter()
            .zip(instances)
            .filter_map(|(m, inst)| {
                inst.filter(|i| !i.deleted).map(|i| MembershipInfo {
                    user_id: m.user_id.clone(),
                    instance: Instance::new(i),
                    role: m.role.into(),
                    settings: m.notification_settings,
                })
            })
            .collect())
    }
}

// ── Tickets ──────────────────────────────────────────────────────────────────

/// `ticket.status`, exposed over GraphQL. Also `setTicketStatus`'s argument
/// type — deleting/restoring a ticket is just `setTicketStatus(DELETED)` /
/// `setTicketStatus(OPEN)`, not a separate mutation, since the three states
/// are exactly `TicketStatus`'s three variants.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum TicketStatusType {
    Open,
    Closed,
    Deleted,
}

impl From<db::TicketStatus> for TicketStatusType {
    fn from(s: db::TicketStatus) -> Self {
        match s {
            db::TicketStatus::Open => Self::Open,
            db::TicketStatus::Closed => Self::Closed,
            db::TicketStatus::Deleted => Self::Deleted,
        }
    }
}

impl From<TicketStatusType> for db::TicketStatus {
    fn from(s: TicketStatusType) -> Self {
        match s {
            TicketStatusType::Open => Self::Open,
            TicketStatusType::Closed => Self::Closed,
            TicketStatusType::Deleted => Self::Deleted,
        }
    }
}

/// `tickets(status:)`'s filter — a superset of [`TicketStatusType`] with
/// `ALL` (every non-deleted ticket, the `instance_visible` GSI). `DELETED` is
/// the explicit, owner-only way to reach deleted tickets — enforced in the
/// `tickets` resolver, not by the schema.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum TicketStatusFilterType {
    Open,
    Closed,
    All,
    Deleted,
}

impl TicketStatusFilterType {
    /// The listing of every ticket with this status, whoever has it.
    fn list_filter(self) -> db::TicketListFilter {
        match self {
            Self::Open => db::TicketListFilter::Status(db::TicketStatus::Open),
            Self::Closed => db::TicketListFilter::Status(db::TicketStatus::Closed),
            Self::All => db::TicketListFilter::Visible,
            Self::Deleted => db::TicketListFilter::Status(db::TicketStatus::Deleted),
        }
    }
}

/// `searchTickets`' answer, and how far it can be trusted.
pub struct TicketSearchResult<A: App + HasDb + Send + Sync> {
    tickets: Vec<Ticket<A>>,
    match_count: usize,
    searched_count: usize,
    complete: bool,
}

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> TicketSearchResult<A> {
    /// The matches, newest activity first: at most 100 of them.
    async fn tickets(&self) -> &[Ticket<A>] {
        &self.tickets
    }

    /// How many tickets matched, including any past the 100 returned.
    async fn match_count(&self) -> usize {
        self.match_count
    }

    /// How many tickets were searched.
    async fn searched_count(&self) -> usize {
        self.searched_count
    }

    /// Whether that was every ticket there is. `false` means older tickets
    /// were not looked at and may match.
    async fn complete(&self) -> bool {
        self.complete
    }
}

/// Why an address is on the suppression list — `db::SuppressionReason`
/// over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum SuppressionReasonType {
    /// A permanent bounce: the mailbox doesn't exist or refuses mail.
    HardBounce,
    /// The recipient marked our mail as spam.
    Complaint,
}

impl From<db::SuppressionReason> for SuppressionReasonType {
    fn from(r: db::SuppressionReason) -> Self {
        match r {
            db::SuppressionReason::HardBounce => Self::HardBounce,
            db::SuppressionReason::Complaint => Self::Complaint,
        }
    }
}

/// An address Toolbox no longer mails — see `crate::suppression`. Only
/// ever exposed for an address already on a ticket the caller can see,
/// and without saying which instance's mail triggered it.
#[derive(SimpleObject, Clone, Debug)]
pub struct UndeliverableEmail {
    pub email: String,
    pub reason: SuppressionReasonType,
    pub suppressed_at: i64,
}

impl From<db::EmailSuppression> for UndeliverableEmail {
    fn from(s: db::EmailSuppression) -> Self {
        Self {
            email: s.email,
            reason: s.reason.into(),
            suppressed_at: s.suppressed_at as i64,
        }
    }
}

/// `ticket_message.kind`, exposed over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum TicketMessageKindType {
    Inbound,
    Reply,
    Note,
    System,
}

impl From<db::TicketMessageKind> for TicketMessageKindType {
    fn from(k: db::TicketMessageKind) -> Self {
        match k {
            db::TicketMessageKind::Inbound => Self::Inbound,
            db::TicketMessageKind::Reply => Self::Reply,
            db::TicketMessageKind::Note => Self::Note,
            db::TicketMessageKind::System => Self::System,
        }
    }
}

/// One `ticket_message.attachments` entry, exposed over GraphQL. Generic
/// over `A` for the same reason as [`User`]/[`Ticket`] — `downloadUrl`
/// needs `ctx.data_unchecked::<Arc<A>>().storage()` to mint a presigned GET.
///
/// `downloadUrl` is a short-lived presigned S3 GET — resolved fresh on every
/// read, per [`crate::storage::PRESIGN_EXPIRY`], rather than stored, so a
/// link handed to a client is never valid longer than that window.
#[derive(Debug, PartialEq)]
pub struct Attachment<A: App + HasStorage + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Attachment,
}

impl<A: App + HasStorage + Send + Sync> Attachment<A> {
    pub fn new(rec: db::Attachment) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasStorage + Send + Sync> Clone for Attachment<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasStorage + Send + Sync + 'static> Attachment<A> {
    async fn filename(&self) -> &str {
        &self.rec.filename
    }
    async fn content_type(&self) -> &str {
        &self.rec.content_type
    }
    async fn size(&self) -> i64 {
        self.rec.size as i64
    }
    async fn download_url(&self, ctx: &Context<'_>) -> Result<String> {
        let app = ctx.data_unchecked::<Arc<A>>();
        app.storage().presign_get(&self.rec.s3_key).await
    }
}

/// A `ticket_message` row, exposed over GraphQL. Reachable only through
/// [`Ticket::messages`] (never listed independently), which is where the
/// internal-note visibility rule is enforced.
#[derive(Debug, PartialEq)]
pub struct TicketMessage<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::TicketMessage,
}

impl<A: App + HasDb + Send + Sync> TicketMessage<A> {
    pub fn new(rec: db::TicketMessage) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync + 'static> TicketMessage<A> {
    /// This message's `message_delivery` rows (per-recipient delivery and
    /// the message's engagement), from the whole ticket's rows loaded once
    /// per request. Empty for a message we didn't send (`inbound`, `note`)
    /// and for one sent before tracking existed.
    async fn delivery_rows(&self, ctx: &Context<'_>) -> Result<Vec<db::MessageDeliveryRow>> {
        let Some(ses_id) = self
            .rec
            .rfc_message_id
            .as_deref()
            .and_then(db::ses_message_id_from_rfc)
        else {
            return Ok(vec![]);
        };
        if !matches!(
            self.rec.kind,
            db::TicketMessageKind::Reply | db::TicketMessageKind::System
        ) {
            return Ok(vec![]);
        }
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rows = loader
            .load_one(TicketDeliveriesKey(ID(self.rec.ticket_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load deliveries via DataLoader: {}", e))?
            .unwrap_or_default();
        Ok(rows
            .into_iter()
            .filter(|row| match row {
                db::MessageDeliveryRow::Recipient(d) => d.ses_message_id == ses_id,
                db::MessageDeliveryRow::Engagement(e) => e.ses_message_id == ses_id,
            })
            .collect())
    }

    async fn engagement(&self, ctx: &Context<'_>) -> Result<Option<db::MessageEngagement>> {
        Ok(self
            .delivery_rows(ctx)
            .await?
            .into_iter()
            .find_map(|row| match row {
                db::MessageDeliveryRow::Engagement(e) => Some(e),
                db::MessageDeliveryRow::Recipient(_) => None,
            }))
    }
}

impl<A: App + HasDb + Send + Sync> Clone for TicketMessage<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> TicketMessage<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn ticket_id(&self) -> ID {
        ID(self.rec.ticket_id.clone())
    }
    async fn kind(&self) -> TicketMessageKindType {
        self.rec.kind.into()
    }
    async fn author_user_id(&self) -> Option<ID> {
        self.rec.author_user_id.clone().map(ID)
    }
    /// The message's author, for `reply`/`note` messages — `null` for
    /// `inbound`/`system`. Dataloaded (see `graphql::dataloader`): a thread
    /// with several staff replies resolves every author in one `BatchGetItem`,
    /// not one per message.
    async fn author(&self, ctx: &Context<'_>) -> Result<Option<User<A>>> {
        let Some(uid) = &self.rec.author_user_id else {
            return Ok(None);
        };
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rec = loader
            .load_one(UserId(ID(uid.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load author via DataLoader: {}", e))?;
        Ok(rec.map(User::new))
    }
    async fn from_email(&self) -> Option<&str> {
        self.rec.from_email.as_deref()
    }
    async fn to_emails(&self) -> &[String] {
        &self.rec.to_emails
    }
    async fn cc_emails(&self) -> &[String] {
        &self.rec.cc_emails
    }
    async fn body_text(&self) -> Option<&str> {
        self.rec.body_text.as_deref()
    }
    async fn body_html(&self) -> Option<&str> {
        self.rec.body_html.as_deref()
    }
    async fn rfc_message_id(&self) -> Option<&str> {
        self.rec.rfc_message_id.as_deref()
    }
    /// What the mail provider reported for each recipient of this message —
    /// delivered, delayed, bounced (with the remote server's reason),
    /// rejected or marked as spam — from SES events (`ticket_delivery`).
    /// Empty for a message we didn't send (`inbound`, `note`), for one sent
    /// before tracking existed, and until the first event arrives. Loaded
    /// once per ticket, not per message.
    async fn deliveries(&self, ctx: &Context<'_>) -> Result<Vec<MessageDeliveryInfo>> {
        Ok(self
            .delivery_rows(ctx)
            .await?
            .into_iter()
            .filter_map(|row| match row {
                db::MessageDeliveryRow::Recipient(d) => Some(MessageDeliveryInfo::from(d)),
                db::MessageDeliveryRow::Engagement(_) => None,
            })
            .collect())
    }
    /// When SES first saw this message opened (its tracking pixel loaded),
    /// from SES events (`ticket_delivery`). For the message as a whole, never
    /// a particular recipient: every To/Cc address gets the same copy, so SES
    /// can't say which of them opened it. Approximate either way — some mail
    /// apps load images up front (an "open" nobody read), others block them.
    /// `null` for a message we didn't send, or one not opened yet.
    async fn opened_at(&self, ctx: &Context<'_>) -> Result<Option<i64>> {
        Ok(self
            .engagement(ctx)
            .await?
            .and_then(|e| e.first_opened_at)
            .map(|t| t as i64))
    }
    /// When SES first saw a link in this message followed — for the message
    /// as a whole, like `openedAt`.
    async fn clicked_at(&self, ctx: &Context<'_>) -> Result<Option<i64>> {
        Ok(self
            .engagement(ctx)
            .await?
            .and_then(|e| e.first_clicked_at)
            .map(|t| t as i64))
    }
    async fn in_reply_to(&self) -> Option<&str> {
        self.rec.in_reply_to.as_deref()
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn attachments(&self) -> Vec<Attachment<A>> {
        self.rec
            .attachments
            .iter()
            .cloned()
            .map(Attachment::new)
            .collect()
    }
}

/// A `ticket` row, exposed over GraphQL to its instance's members — and, for
/// exactly the fields resolvable off `self.rec` plus [`Ticket::messages`]'s
/// filtered view, to the requester who opened it (see [`QueryRoot::ticket`]'s
/// doc comment for why a `Requester` principal can reach a `Ticket` at all,
/// given the build plan's "a Requester token can only call submitTicket,
/// never read anything" — this is the one documented exception, needed to
/// give a requester any way to see their own ticket's thread, and it never
/// weakens the internal-note rule).
#[derive(Debug, PartialEq)]
pub struct Ticket<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Ticket,
}

impl<A: App + HasDb + Send + Sync> Ticket<A> {
    pub fn new(rec: db::Ticket) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Ticket<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> Ticket<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn instance_id(&self) -> ID {
        ID(self.rec.instance_id.clone())
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment for why this
    /// matters on a list page (a page of tickets across several instances,
    /// once cross-instance views exist, would otherwise N+1).
    async fn instance(&self, ctx: &Context<'_>) -> Result<Instance<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(InstanceId(ID(self.rec.instance_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load instance via DataLoader: {}", e))?
            .map(Instance::new)
            .ok_or_else(|| anyhow!("Instance with ID {} missing", self.rec.instance_id))
    }
    async fn number(&self) -> i64 {
        self.rec.number as i64
    }
    async fn subject(&self) -> &str {
        &self.rec.subject
    }
    async fn status(&self) -> TicketStatusType {
        self.rec.status.into()
    }
    async fn requester_emails(&self) -> &[String] {
        &self.rec.requester_emails
    }
    async fn cc_emails(&self) -> &[String] {
        &self.rec.cc_emails
    }
    /// Which of `requesterEmails`/`ccEmails` Toolbox will not mail, because
    /// SES reported a hard bounce or a spam complaint for them — replies and
    /// notices skip these. Members only (`FORBIDDEN` otherwise): it's for
    /// the agent deciding who to contact, not for a requester's view.
    async fn undeliverable_emails(&self, ctx: &Context<'_>) -> Result<Vec<UndeliverableEmail>> {
        match ctx.data_opt::<AuthInfo>() {
            Some(AuthInfo::User { memberships, .. })
                if is_member(memberships, &self.rec.instance_id) => {}
            _ => {
                return Err(ApiError::forbidden("Not a member of this ticket's instance").into());
            }
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        let emails: Vec<String> = self
            .rec
            .requester_emails
            .iter()
            .chain(&self.rec.cc_emails)
            .cloned()
            .collect();
        Ok(
            crate::suppression::find_suppressed(&**app, &emails, "Ticket.undeliverableEmails")
                .await
                .into_iter()
                .map(UndeliverableEmail::from)
                .collect(),
        )
    }
    async fn assignee_user_id(&self) -> Option<ID> {
        self.rec.assignee_user_id.clone().map(ID)
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment.
    async fn assignee(&self, ctx: &Context<'_>) -> Result<Option<User<A>>> {
        let Some(uid) = &self.rec.assignee_user_id else {
            return Ok(None);
        };
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let rec = loader
            .load_one(UserId(ID(uid.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load assignee via DataLoader: {}", e))?;
        Ok(rec.map(User::new))
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
    async fn last_activity_at(&self) -> i64 {
        self.rec.last_activity_at as i64
    }

    /// Whether any message in this ticket's thread carries an attachment.
    ///
    /// Denormalised onto the ticket precisely so a list row can show a
    /// paperclip without fetching `messages { attachments }` for every row on
    /// the page — that is one extra query per ticket, on the screen agents
    /// spend their day on.
    async fn has_attachments(&self) -> bool {
        self.rec.has_attachments
    }

    /// Every message on this ticket, oldest first — the thread view's data
    /// source. **Internal notes (`kind: NOTE`) are filtered out for anyone
    /// but a member of this ticket's instance** — enforced here, not only in
    /// the web UI, per the build plan's hard requirement that a note must
    /// never be visible to a requester. A caller who is neither a member of
    /// this instance nor the requester who opened this specific ticket gets
    /// `FORBIDDEN`, not a filtered (possibly empty) list — this field must
    /// not become a way to probe whether a ticket id exists.
    async fn messages(&self, ctx: &Context<'_>) -> Result<Vec<TicketMessage<A>>> {
        let show_notes = match ctx.data_opt::<AuthInfo>() {
            Some(AuthInfo::User { memberships, .. }) => {
                if !is_member(memberships, &self.rec.instance_id) {
                    return Err(
                        ApiError::forbidden("Not a member of this ticket's instance").into(),
                    );
                }
                true
            }
            Some(AuthInfo::Requester { email, instance_id }) => {
                if instance_id != &self.rec.instance_id
                    || !self.rec.requester_emails.iter().any(|e| e == email)
                {
                    return Err(ApiError::forbidden("Not authorized to view this ticket").into());
                }
                false
            }
            // An integration token authorises `submitVerifiedTicket` alone —
            // it has no business reading a thread back, notes or otherwise.
            Some(AuthInfo::ApiToken { .. }) => {
                return Err(ApiError::forbidden("Must be authenticated").into());
            }
            None => return Err(ApiError::forbidden("Must be authenticated").into()),
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        let msgs = app.db().list_ticket_messages(&self.rec.id).await?;
        Ok(msgs
            .into_iter()
            .filter(|m| show_notes || m.kind != db::TicketMessageKind::Note)
            .map(TicketMessage::new)
            .collect())
    }
}

/// A `project` row, exposed over GraphQL to its finance instance's
/// members. Finance-only — see `db::Project`'s doc comment.
#[derive(Debug, PartialEq)]
pub struct Project<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Project,
}

impl<A: App + HasDb + Send + Sync> Project<A> {
    pub fn new(rec: db::Project) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Project<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Project<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    /// Dataloaded — see [`TicketMessage::author`]'s doc comment.
    async fn instance(&self, ctx: &Context<'_>) -> Result<Instance<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(InstanceId(ID(self.rec.instance_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load instance via DataLoader: {}", e))?
            .map(Instance::new)
            .ok_or_else(|| anyhow!("Instance with ID {} missing", self.rec.instance_id))
    }
    async fn name(&self) -> &str {
        &self.rec.name
    }
    /// The client its invoices bill. Dataloaded.
    async fn client(&self, ctx: &Context<'_>) -> Result<Client<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(ClientId(ID(self.rec.client_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load client via DataLoader: {}", e))?
            .map(Client::new)
            .ok_or_else(|| anyhow!("Client with ID {} missing", self.rec.client_id))
    }
    /// Printed on its invoices, unless an invoice sets its own.
    async fn reference(&self) -> Option<&str> {
        self.rec.reference.as_deref()
    }
    /// GST-exclusive cents a new billable item gets when it names no price.
    async fn default_unit_price_cents(&self) -> Option<i64> {
        self.rec.default_unit_price_cents
    }
    /// The brand this project's invoices go out under.
    async fn brand(&self, ctx: &Context<'_>) -> Result<Brand> {
        load_brand::<A>(ctx, &self.rec.instance_id, self.rec.brand_id.as_deref()).await
    }
    /// What this project has invoiced, been paid, and cost — computed from
    /// every finalized invoice, expense and unbilled item on it. Reads all
    /// of them, so ask for it on one project at a time, not on a list.
    async fn financials(&self, ctx: &Context<'_>) -> Result<ProjectFinancialsInfo> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let invoices = app
            .db()
            .list_all_finalized_invoices(db::InvoiceScope::Project(&self.rec.id))
            .await?;
        let expenses = app.db().list_all_expenses_by_project(&self.rec.id).await?;
        let unbilled = app
            .db()
            .list_billable_items(
                db::BillableItemScope::Project(&self.rec.id),
                db::BillableItemFilter::Unbilled,
                db::ListBillableItemsPage {
                    after: None,
                    limit: i32::MAX,
                },
            )
            .await?;
        let registered = instance_gst_registered::<A>(ctx, &self.rec.instance_id).await?;
        Ok(report::project_financials(&invoices, &expenses, &unbilled, registered).into())
    }
    async fn archived(&self) -> bool {
        self.rec.archived
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

/// A `client` row, exposed over GraphQL to its finance instance's members.
/// See `db::Client`.
#[derive(Debug, PartialEq)]
pub struct Client<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Client,
}

impl<A: App + HasDb + Send + Sync> Client<A> {
    pub fn new(rec: db::Client) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Client<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Client<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn name(&self) -> &str {
        &self.rec.fields.name
    }
    async fn abn(&self) -> Option<&str> {
        self.rec.fields.abn.as_deref()
    }
    async fn address(&self) -> Option<&str> {
        self.rec.fields.address.as_deref()
    }
    /// Where `sendInvoice` mails by default.
    async fn email(&self) -> Option<&str> {
        self.rec.fields.email.as_deref()
    }
    /// This client's own payment terms override; `null` means the
    /// instance's apply — see `effectivePaymentTermsDays`.
    async fn payment_terms_days(&self) -> Option<i32> {
        self.rec.fields.payment_terms_days.map(|d| d as i32)
    }
    /// The terms this client's invoices actually get: its own override,
    /// else the instance's.
    async fn effective_payment_terms_days(&self, ctx: &Context<'_>) -> Result<i32> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let instance = loader
            .load_one(InstanceId(ID(self.rec.instance_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load instance via DataLoader: {}", e))?
            .ok_or_else(|| anyhow!("Instance with ID {} missing", self.rec.instance_id))?;
        Ok(self.rec.payment_terms_days(&instance) as i32)
    }
    /// The client's projects, archived ones included, by name.
    async fn projects(&self, ctx: &Context<'_>) -> Result<Vec<Project<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let mut projects: Vec<db::Project> = app
            .db()
            .list_projects_by_instance(&self.rec.instance_id)
            .await?
            .into_iter()
            .filter(|p| p.client_id == self.rec.id)
            .collect();
        projects.sort_by_key(|p| p.name.to_lowercase());
        Ok(projects.into_iter().map(Project::new).collect())
    }
    async fn archived(&self) -> bool {
        self.rec.archived
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

/// Where a billable item stands relative to finance. Every item is
/// `UNBILLED` until invoices exist (the next PR of the finance stack); from
/// then on, an item on a draft invoice is `DRAFT` and one on a finalized
/// invoice is `INVOICED`. Defined in full now so the web client's handling
/// doesn't have to change shape when the other two start appearing.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum BillableItemStatusType {
    Unbilled,
    Draft,
    Invoiced,
}

/// `billableItems`' filter. `BILLED` means "on any invoice, draft or
/// finalized" — `attribute_exists(invoice_id)`.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum BillableItemFilterType {
    All,
    Unbilled,
    Billed,
}

impl From<BillableItemFilterType> for db::BillableItemFilter {
    fn from(f: BillableItemFilterType) -> Self {
        match f {
            BillableItemFilterType::All => Self::All,
            BillableItemFilterType::Unbilled => Self::Unbilled,
            BillableItemFilterType::Billed => Self::Billed,
        }
    }
}

/// `createBillableItem`/`updateBillableItem`'s argument — the same full set
/// of editable fields for both (update is a full replace).
///
/// - `date`: `YYYY-MM-DD`, a real calendar day.
/// - `description`: trimmed, non-empty, ≤ 2000 chars, multi-line allowed.
/// - `quantity`: a decimal **string** with at most 2 dp, `0 < q ≤ 1,000,000`
///   (`"2"`, `"1.5"`, `"0.25"`) — a string so no client float ever gets
///   near it; the server is the one parser (`finance::money::parse_quantity`).
/// - `unitPriceCents`: integer cents, GST-exclusive, `0 ≤ p ≤ 1,000,000,000`.
///   Optional: omitted, a new item takes its project's
///   `defaultUnitPriceCents` (an error if the project has none), and an
///   update keeps the item's current price.
/// - `gstFree`: no GST on this line even when the instance is
///   GST-registered (e.g. a re-billed GST-free cost). Defaults to `false`.
/// - `unit`: what the quantity counts (`hrs`, `ea`), ≤ 20 chars, printed
///   after it. Blank means none.
/// - `kind`: `CHARGE` (the default) or `DISCOUNT` — a fixed amount taken
///   off the invoice: `quantity` must be `"1"`, `unitPriceCents` (required,
///   above zero) is the amount off, and `unit` is refused. It reduces the
///   GST-bearing subtotal unless `gstFree`.
#[derive(InputObject, Clone, Debug)]
pub struct BillableItemInput {
    pub date: String,
    pub description: String,
    pub quantity: String,
    pub unit_price_cents: Option<i64>,
    #[graphql(default)]
    pub gst_free: bool,
    pub unit: Option<String>,
    #[graphql(default)]
    pub kind: BillableItemKindType,
}

/// `BillableItem.kind`: an ordinary charge, or a fixed-amount discount.
#[derive(Enum, Copy, Clone, Debug, Default, Eq, PartialEq)]
#[graphql(name = "BillableItemKind")]
pub enum BillableItemKindType {
    #[default]
    Charge,
    Discount,
}

/// A `billable_item` row, exposed over GraphQL to its finance instance's
/// members. See `db::BillableItem`.
#[derive(Debug, PartialEq)]
pub struct BillableItem<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::BillableItem,
    /// Set when this item was resolved *through* an invoice that's already
    /// been loaded (currently only [`Invoice::items`] and mutations that
    /// already hold the invoice they just wrote) — `status`/`invoice` use it
    /// directly, once it's confirmed to actually be this item's invoice,
    /// instead of visiting `Loader<InvoiceId>`. That loader batches an
    /// eventually consistent `get_invoices`, so right after a same-request
    /// write it can serve a replica that hasn't caught up yet; the parent
    /// invoice here is whatever this resolution just wrote or strongly-read,
    /// so it's never stale.
    parent_invoice: Option<db::Invoice>,
}

impl<A: App + HasDb + Send + Sync> BillableItem<A> {
    pub fn new(rec: db::BillableItem) -> Self {
        Self {
            _marker: PhantomData,
            rec,
            parent_invoice: None,
        }
    }

    /// Same as [`Self::new`], but with `parent` — an invoice already known
    /// (not necessarily loaded via the dataloader) — on hand for
    /// `status`/`invoice` to use directly. Only actually used when
    /// `rec.invoice_id` matches `parent.id`; otherwise those fields fall
    /// back to the loader exactly as [`Self::new`] would.
    pub fn with_parent_invoice(rec: db::BillableItem, parent: db::Invoice) -> Self {
        Self {
            _marker: PhantomData,
            rec,
            parent_invoice: Some(parent),
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for BillableItem<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
            parent_invoice: self.parent_invoice.clone(),
        }
    }
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> BillableItem<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    /// Dataloaded — a page of items resolves this once per node.
    async fn project(&self, ctx: &Context<'_>) -> Result<Project<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(ProjectId(ID(self.rec.project_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
            .map(Project::new)
            .ok_or_else(|| anyhow!("Project with ID {} missing", self.rec.project_id))
    }
    /// `YYYY-MM-DD`.
    async fn date(&self) -> &str {
        &self.rec.date
    }
    /// Multi-line; lines starting `* ` or `- ` render as bullets on the
    /// invoice.
    async fn description(&self) -> &str {
        &self.rec.description
    }
    /// The quantity as its shortest decimal string (`"2"`, `"1.5"`,
    /// `"0.25"`) — the same form `BillableItemInput.quantity` accepts, so an
    /// edit form can round-trip it unchanged.
    async fn quantity(&self) -> String {
        money::format_quantity(self.rec.quantity_hundredths)
    }
    /// GST-exclusive, in cents. For a discount, the (positive) amount it
    /// takes off — the same value `BillableItemInput.unitPriceCents` took.
    async fn unit_price_cents(&self) -> i64 {
        self.rec.unit_price_cents
    }
    /// What the quantity counts (`hrs`); `null` when unset.
    async fn unit(&self) -> Option<&str> {
        self.rec.unit.as_deref()
    }
    async fn kind(&self) -> BillableItemKindType {
        if self.rec.discount {
            BillableItemKindType::Discount
        } else {
            BillableItemKindType::Charge
        }
    }
    /// round-half-up(quantity × unit price), in cents, negative for a
    /// discount — computed here, never stored, so it can't drift from the
    /// two values it's derived from. Can exceed 2^31 at the validation
    /// bounds (up to 10^15); it is serialized as a JSON number, which a JS
    /// client holds exactly (it's under 2^53).
    async fn amount_cents(&self) -> i64 {
        self.rec.amount_cents()
    }
    /// No GST is charged on this line.
    async fn gst_free(&self) -> bool {
        self.rec.gst_free
    }
    /// The expense this item re-bills, when `rebillExpense` made it.
    async fn source_expense(&self, ctx: &Context<'_>) -> Result<Option<Expense<A>>> {
        let Some(expense_id) = &self.rec.source_expense_id else {
            return Ok(None);
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_expenses(&[expense_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .map(Expense::new))
    }
    /// `UNBILLED` when not on an invoice; otherwise `DRAFT`/`INVOICED`
    /// according to that invoice's own status, dataloaded — a page of items
    /// resolves this once per node, same as [`Self::project`]. Falls back to
    /// `INVOICED` if the invoice row is somehow missing (data-integrity
    /// problem, not a normal outcome) — the conservative reading, since an
    /// `invoice_id` being set at all means this item is *not* plainly
    /// unbilled.
    async fn status(&self, ctx: &Context<'_>) -> Result<BillableItemStatusType> {
        let Some(invoice_id) = &self.rec.invoice_id else {
            return Ok(BillableItemStatusType::Unbilled);
        };
        if let Some(parent) = &self.parent_invoice
            && &parent.id == invoice_id
        {
            return Ok(match parent.status {
                db::InvoiceStatus::Draft => BillableItemStatusType::Draft,
                db::InvoiceStatus::Finalized => BillableItemStatusType::Invoiced,
            });
        }
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let invoice = loader
            .load_one(InvoiceId(ID(invoice_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load invoice via DataLoader: {}", e))?;
        Ok(match invoice.map(|i| i.status) {
            Some(db::InvoiceStatus::Draft) => BillableItemStatusType::Draft,
            Some(db::InvoiceStatus::Finalized) | None => BillableItemStatusType::Invoiced,
        })
    }
    /// The invoice this item is on, or `null` if unbilled. Dataloaded, same
    /// batching as [`Self::status`] — except when a known parent invoice
    /// already names it, per `parent_invoice`'s doc comment.
    async fn invoice(&self, ctx: &Context<'_>) -> Result<Option<Invoice<A>>> {
        let Some(invoice_id) = &self.rec.invoice_id else {
            return Ok(None);
        };
        if let Some(parent) = &self.parent_invoice
            && &parent.id == invoice_id
        {
            return Ok(Some(Invoice::new(parent.clone())));
        }
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        let invoice = loader
            .load_one(InvoiceId(ID(invoice_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load invoice via DataLoader: {}", e))?;
        Ok(invoice.map(Invoice::new))
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn updated_at(&self) -> i64 {
        self.rec.updated_at as i64
    }
}

/// `invoice.status`, over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum InvoiceStatusType {
    Draft,
    Finalized,
}

impl From<db::InvoiceStatus> for InvoiceStatusType {
    fn from(s: db::InvoiceStatus) -> Self {
        match s {
            db::InvoiceStatus::Draft => Self::Draft,
            db::InvoiceStatus::Finalized => Self::Finalized,
        }
    }
}

/// `invoices`' filter. `UNPAID`/`PAID` both imply finalized — a draft has no
/// paid status.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum InvoiceFilterType {
    All,
    Draft,
    Unpaid,
    Paid,
    /// Unpaid and past its due date (by today's UTC date).
    Overdue,
}

impl InvoiceFilterType {
    fn to_db(self, today: &str) -> db::InvoiceListFilter {
        match self {
            InvoiceFilterType::All => db::InvoiceListFilter::All,
            InvoiceFilterType::Draft => db::InvoiceListFilter::Draft,
            InvoiceFilterType::Unpaid => db::InvoiceListFilter::Unpaid,
            InvoiceFilterType::Paid => db::InvoiceListFilter::Paid,
            InvoiceFilterType::Overdue => db::InvoiceListFilter::Overdue {
                today: today.to_string(),
            },
        }
    }
}

/// The printed "Invoice to" block — from the project's client, per
/// `finance::snapshot::InvoiceSnapshotBillTo`.
#[derive(SimpleObject, Clone, Debug)]
pub struct InvoiceBillToInfo {
    pub name: String,
    pub abn: Option<String>,
    pub address: Option<String>,
}

impl From<finance::snapshot::InvoiceSnapshotBillTo> for InvoiceBillToInfo {
    fn from(b: finance::snapshot::InvoiceSnapshotBillTo) -> Self {
        Self {
            name: b.name,
            abn: b.abn,
            address: b.address,
        }
    }
}

/// The printed seller block — from the instance's business settings, per
/// `finance::snapshot::InvoiceSnapshotSeller`.
#[derive(SimpleObject, Clone, Debug)]
pub struct InvoiceSellerInfo {
    pub name: Option<String>,
    /// The legal name, when the invoice went out under a brand with a
    /// different name — printed "{legalName} trading as {name}".
    pub legal_name: Option<String>,
    pub abn: Option<String>,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
}

impl From<finance::snapshot::InvoiceSnapshotSeller> for InvoiceSellerInfo {
    fn from(s: finance::snapshot::InvoiceSnapshotSeller) -> Self {
        Self {
            name: s.name,
            legal_name: s.legal_name,
            abn: s.abn,
            address: s.address,
            phone: s.phone,
            email: s.email,
        }
    }
}

/// One printed line — per `finance::snapshot::InvoiceSnapshotLine`.
#[derive(SimpleObject, Clone, Debug)]
pub struct InvoiceLineInfo {
    pub date: String,
    pub description: String,
    pub quantity: String,
    /// Negative on a discount line.
    pub unit_price_cents: i64,
    /// Negative on a discount line.
    pub amount_cents: i64,
    /// What the quantity counts (`hrs`), printed after it.
    pub unit: Option<String>,
    /// A fixed-amount discount: printed with its amount only.
    pub discount: bool,
    /// No GST on this line.
    pub gst_free: bool,
}

impl From<finance::snapshot::InvoiceSnapshotLine> for InvoiceLineInfo {
    fn from(l: finance::snapshot::InvoiceSnapshotLine) -> Self {
        Self {
            date: l.date,
            description: l.description,
            quantity: l.quantity,
            unit_price_cents: l.unit_price_cents,
            amount_cents: l.amount_cents,
            unit: l.unit,
            discount: l.discount,
            gst_free: l.gst_free,
        }
    }
}

/// An `invoice` row, exposed over GraphQL to its finance instance's
/// members. Every printable field (`title`, `billTo`, `seller`, `lines`,
/// the totals, `currency`, `gstRegistered`, `paymentDetails`) reads from the
/// frozen `snapshot` when [`db::Invoice::status`] is `Finalized`, or builds
/// one live (`finance::snapshot::build_snapshot`, `number: None`) when
/// it's a `Draft` — see [`Self::effective`].
#[derive(Debug, PartialEq)]
pub struct Invoice<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
    rec: db::Invoice,
}

impl<A: App + HasDb + Send + Sync> Invoice<A> {
    pub fn new(rec: db::Invoice) -> Self {
        Self {
            _marker: PhantomData,
            rec,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Clone for Invoice<A> {
    fn clone(&self) -> Self {
        Self {
            _marker: PhantomData,
            rec: self.rec.clone(),
        }
    }
}

impl<A: App + HasDb + Send + Sync + 'static> Invoice<A> {
    /// This invoice's printable content: the frozen snapshot for a
    /// finalized invoice (a JSON parse, no I/O), or a live
    /// `finance::snapshot::build_snapshot` for a draft (fetches the
    /// project, instance, and current items). Called independently by each
    /// content-bearing field below — for a draft, that means each such
    /// field re-fetches/rebuilds rather than sharing one result, which is
    /// simple and correct but not the cheapest possible query plan; fine at
    /// this feature's v1 scale (see CLAUDE.md's "Finance" house rule).
    async fn effective(&self, ctx: &Context<'_>) -> Result<finance::snapshot::InvoiceSnapshot> {
        match self.rec.status {
            db::InvoiceStatus::Finalized => {
                let json = self.rec.snapshot.as_deref().ok_or_else(|| {
                    anyhow!("Finalized invoice {} is missing its snapshot", self.rec.id)
                })?;
                serde_json::from_str(json)
                    .map_err(|e| anyhow!("Invoice {} has a corrupt snapshot: {e}", self.rec.id))
            }
            db::InvoiceStatus::Draft => {
                let app = ctx.data_unchecked::<Arc<A>>();
                draft_invoice_snapshot(&**app, &self.rec).await
            }
        }
    }
}

/// A draft invoice's live snapshot (no number, issue or due date), built
/// from its project, instance, client and current items — what the web
/// preview shows and `downloadInvoicePdf` renders for a draft.
pub(crate) async fn draft_invoice_snapshot<A: App + HasDb + Send + Sync>(
    app: &A,
    invoice: &db::Invoice,
) -> Result<finance::snapshot::InvoiceSnapshot> {
    let (instance, project, client) = load_invoice_parties(app, invoice).await?;
    let items: Vec<db::BillableItem> = if invoice.item_ids.is_empty() {
        vec![]
    } else {
        app.db()
            .get_billable_items(&invoice.item_ids)
            .await?
            .into_iter()
            .flatten()
            .collect()
    };
    Ok(finance::snapshot::build_snapshot(
        &finance::snapshot::SnapshotSource {
            instance: &instance,
            client: &client,
            project: &project,
            reference: invoice.reference.as_deref(),
            notes: invoice.notes.as_deref(),
            items: &items,
        },
        None,
        None,
        None,
    ))
}

/// The instance, project and client an invoice is built from — what a
/// draft's live snapshot and `finalizeInvoice` read.
pub(crate) async fn load_invoice_parties<A: App + HasDb + Send + Sync>(
    app: &A,
    invoice: &db::Invoice,
) -> Result<(db::Instance, db::Project, db::Client)> {
    let project = app
        .db()
        .get_projects(&[invoice.project_id.as_str()])
        .await?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| anyhow!("Project with ID {} missing", invoice.project_id))?;
    let instance = app
        .db()
        .get_instances(&[invoice.instance_id.as_str()])
        .await?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| anyhow!("Instance with ID {} missing", invoice.instance_id))?;
    let client = app
        .db()
        .get_clients(&[project.client_id.as_str()])
        .await?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| anyhow!("Client with ID {} missing", project.client_id))?;
    Ok((instance, project, client))
}

#[Object]
impl<A: App + HasDb + Send + Sync + 'static> Invoice<A> {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn status(&self) -> InvoiceStatusType {
        self.rec.status.into()
    }
    async fn number(&self) -> Option<i32> {
        self.rec.number.map(|n| n as i32)
    }
    /// The number as printed, in the instance's number format when it was
    /// finalized (`"INV-0042"`); `null` for a draft.
    async fn display_number(&self) -> Option<&str> {
        self.rec.display_number.as_deref()
    }
    /// `YYYY-MM-DD`; `null` for a draft.
    async fn issue_date(&self) -> Option<&str> {
        self.rec.issue_date.as_deref()
    }
    /// `YYYY-MM-DD`: when the invoice was settled — paid in full, or
    /// paid and credited down to nothing. `null` while anything is owed.
    /// Never printed on the invoice.
    async fn paid_date(&self) -> Option<&str> {
        self.rec.settled_date.as_deref()
    }
    /// `YYYY-MM-DD`; `null` for a draft. Frozen at finalization.
    async fn due_date(&self) -> Option<&str> {
        self.rec.due_date.as_deref()
    }
    /// The brand it goes out under: its project's current brand while a
    /// draft, fixed at finalization.
    async fn brand(&self, ctx: &Context<'_>) -> Result<Brand> {
        let brand_id = match self.rec.status {
            db::InvoiceStatus::Finalized => self.rec.brand_id.clone(),
            db::InvoiceStatus::Draft => {
                let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
                loader
                    .load_one(ProjectId(ID(self.rec.project_id.clone())))
                    .await
                    .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
                    .and_then(|p| p.brand_id)
            }
        };
        load_brand::<A>(ctx, &self.rec.instance_id, brand_id.as_deref()).await
    }
    /// Unpaid and past its due date, by today's UTC date.
    async fn overdue(&self) -> bool {
        self.rec.is_overdue(&finance::today_utc())
    }
    /// Whole days past due (by today's UTC date) while unpaid; `null` when
    /// it isn't overdue.
    async fn days_overdue(&self) -> Option<i32> {
        let today = finance::today_utc();
        if !self.rec.is_overdue(&today) {
            return None;
        }
        let due = self.rec.due_date.as_deref()?;
        Some(report::days_between(due, &today) as i32)
    }
    /// Payments recorded against it, oldest first.
    async fn payments(&self) -> Vec<InvoicePaymentInfo> {
        let mut payments: Vec<InvoicePaymentInfo> = self
            .rec
            .payments
            .iter()
            .map(InvoicePaymentInfo::from)
            .collect();
        payments.sort_by(|a, b| a.date.cmp(&b.date));
        payments
    }
    async fn paid_cents(&self) -> i64 {
        self.rec.paid_cents()
    }
    /// Sum of its credit notes, GST-inclusive.
    async fn credited_cents(&self) -> i64 {
        self.rec.credited_cents
    }
    /// Total − credited − paid. Negative when overpaid. `0` for a draft.
    async fn balance_cents(&self) -> i64 {
        self.rec.balance_cents()
    }
    /// Credit notes issued against it, newest (highest number) first.
    async fn credit_notes(&self, ctx: &Context<'_>) -> Result<Vec<CreditNote<A>>> {
        if self.rec.status != db::InvoiceStatus::Finalized {
            return Ok(vec![]);
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        let mut notes = app
            .db()
            .list_all_credit_notes(db::CreditNoteScope::Invoice(&self.rec.id))
            .await?;
        notes.sort_by_key(|n| std::cmp::Reverse(n.number));
        Ok(notes.into_iter().map(CreditNote::new).collect())
    }
    /// When `sendInvoice` last mailed it (Unix seconds); `null` if never.
    async fn sent_at(&self) -> Option<i64> {
        self.rec.sent_at.map(|t| t as i64)
    }
    /// Who it was last mailed to.
    async fn sent_to(&self) -> &[String] {
        &self.rec.sent_to
    }
    /// Dataloaded — see `TicketMessage::author`'s doc comment.
    async fn project(&self, ctx: &Context<'_>) -> Result<Project<A>> {
        let loader = ctx.data_unchecked::<DataLoader<DatabaseLoader<A>>>();
        loader
            .load_one(ProjectId(ID(self.rec.project_id.clone())))
            .await
            .map_err(|e| anyhow!("Failed to load project via DataLoader: {}", e))?
            .map(Project::new)
            .ok_or_else(|| anyhow!("Project with ID {} missing", self.rec.project_id))
    }
    /// This invoice's current items — live rows fetched by `item_ids`, for
    /// both a draft and a finalized invoice (never from the snapshot, which
    /// carries frozen `InvoiceLine`s, not `BillableItem`s). A strongly
    /// consistent `BatchGetItem` (`get_billable_items_consistent`), not the
    /// (eventually consistent) `get_billable_items` — a mutation that just
    /// attached these items (`createInvoice`/`addInvoiceItems`) returns this
    /// field in the same response, and each item is handed this invoice as
    /// its known parent, so `status`/`invoice` resolve from it directly
    /// rather than the (also eventually consistent) dataloader path.
    async fn items(&self, ctx: &Context<'_>) -> Result<Vec<BillableItem<A>>> {
        if self.rec.item_ids.is_empty() {
            return Ok(vec![]);
        }
        let app = ctx.data_unchecked::<Arc<A>>();
        let items = app
            .db()
            .get_billable_items_consistent(&self.rec.item_ids)
            .await?;
        Ok(items
            .into_iter()
            .flatten()
            .map(|item| BillableItem::with_parent_invoice(item, self.rec.clone()))
            .collect())
    }
    /// "Tax Invoice" or "Invoice" — see [`Self::effective`].
    async fn title(&self, ctx: &Context<'_>) -> Result<String> {
        Ok(self.effective(ctx).await?.title)
    }
    async fn bill_to(&self, ctx: &Context<'_>) -> Result<InvoiceBillToInfo> {
        Ok(self.effective(ctx).await?.bill_to.into())
    }
    /// The reference printed: the invoice's own, else its project's.
    async fn reference(&self, ctx: &Context<'_>) -> Result<Option<String>> {
        Ok(self.effective(ctx).await?.reference)
    }
    /// The invoice's own reference (a PO number) as set on the draft —
    /// `null` when it prints its project's. Editable only on a draft
    /// (`updateInvoiceDetails`).
    async fn own_reference(&self) -> Option<&str> {
        self.rec.reference.as_deref()
    }
    /// Free text printed above the payment details. Editable only on a
    /// draft.
    async fn notes(&self) -> Option<&str> {
        self.rec.notes.as_deref()
    }
    /// Why this draft can't be finalized as it stands — its discounts
    /// outweigh its charges — or `null`. Always `null` once finalized.
    async fn totals_problem(&self, ctx: &Context<'_>) -> Result<Option<String>> {
        if self.rec.status == db::InvoiceStatus::Finalized {
            return Ok(None);
        }
        Ok(finance::snapshot::check_discounts(&self.effective(ctx).await?).err())
    }
    async fn seller(&self, ctx: &Context<'_>) -> Result<InvoiceSellerInfo> {
        Ok(self.effective(ctx).await?.seller.into())
    }
    async fn lines(&self, ctx: &Context<'_>) -> Result<Vec<InvoiceLineInfo>> {
        Ok(self
            .effective(ctx)
            .await?
            .lines
            .into_iter()
            .map(InvoiceLineInfo::from)
            .collect())
    }
    async fn subtotal_cents(&self, ctx: &Context<'_>) -> Result<i64> {
        Ok(self.effective(ctx).await?.subtotal_cents)
    }
    async fn gst_cents(&self, ctx: &Context<'_>) -> Result<i64> {
        Ok(self.effective(ctx).await?.gst_cents)
    }
    async fn total_cents(&self, ctx: &Context<'_>) -> Result<i64> {
        Ok(self.effective(ctx).await?.total_cents)
    }
    async fn currency(&self, ctx: &Context<'_>) -> Result<String> {
        Ok(self.effective(ctx).await?.currency)
    }
    async fn gst_registered(&self, ctx: &Context<'_>) -> Result<bool> {
        Ok(self.effective(ctx).await?.gst_registered)
    }
    async fn payment_details(&self, ctx: &Context<'_>) -> Result<Option<String>> {
        Ok(self.effective(ctx).await?.payment_details)
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn finalized_at(&self) -> Option<i64> {
        self.rec.finalized_at.map(|t| t as i64)
    }
}

/// Fetch `instance_id` and require it to be a finance instance —
/// `NOT_FOUND` when missing, a plain validation error for a support
/// instance (the caller is a real member of a real instance, just the
/// wrong kind), like `projects`.
pub(crate) async fn require_finance_instance<A: App + HasDb + Send + Sync>(
    app: &A,
    instance_id: &ID,
) -> Result<db::Instance> {
    let instance = app
        .db()
        .get_instances(&[instance_id.as_str()])
        .await?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
    db::require_instance_kind(&instance, db::InstanceKind::Finance).map_err(|e| anyhow!(e))?;
    Ok(instance)
}

/// The longest period a report or export covers, in days — enough for two
/// financial years side by side, small enough to keep one request bounded.
const MAX_REPORT_RANGE_DAYS: i64 = 731;

/// Validate a report's `from..=to` (`YYYY-MM-DD`, `from ≤ to`, at most
/// [`MAX_REPORT_RANGE_DAYS`] apart).
fn validate_report_range(from: &str, to: &str) -> Result<(String, String)> {
    let from = finance::validate_item_date(from).map_err(|e| anyhow!(e))?;
    let to = finance::validate_item_date(to).map_err(|e| anyhow!(e))?;
    let days = report::days_between(&from, &to);
    if days < 0 {
        return Err(anyhow!("from must be on or before to"));
    }
    if days > MAX_REPORT_RANGE_DAYS {
        return Err(anyhow!("A report can cover at most two years"));
    }
    Ok((from, to))
}

/// Default/max page size for `billableItems` — the same numbers as
/// `tickets`.
const DEFAULT_BILLABLE_ITEM_PAGE_SIZE: usize = 25;
const MAX_BILLABLE_ITEM_PAGE_SIZE: usize = 100;

/// `{date}:{id}` — see `db::BillableItemCursor`'s doc comment.
fn encode_billable_item_cursor(i: &db::BillableItem) -> String {
    format!("{}:{}", i.date, i.id)
}

fn decode_billable_item_cursor(cursor: &str) -> Result<db::BillableItemCursor> {
    let (date, id) = cursor
        .split_once(':')
        .ok_or_else(|| anyhow!("Invalid cursor"))?;
    let date = finance::validate_item_date(date).map_err(|_| anyhow!("Invalid cursor"))?;
    if id.is_empty() {
        return Err(anyhow!("Invalid cursor"));
    }
    Ok(db::BillableItemCursor {
        date,
        id: id.to_string(),
    })
}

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
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(app
            .db()
            .get_billable_items(&[item_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .map(BillableItem::new))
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

/// Default/max page size for `expenses` — the same numbers as
/// `billableItems`.
const DEFAULT_EXPENSE_PAGE_SIZE: usize = 25;
const MAX_EXPENSE_PAGE_SIZE: usize = 100;

/// `{date}:{id}` — see `db::ExpenseCursor`'s doc comment.
fn encode_expense_cursor(e: &db::Expense) -> String {
    format!("{}:{}", e.fields.date, e.id)
}

fn decode_expense_cursor(cursor: &str) -> Result<db::ExpenseCursor> {
    let c = decode_billable_item_cursor(cursor)?;
    Ok(db::ExpenseCursor {
        date: c.date,
        id: c.id,
    })
}

/// Default/max page size for `invoices` — the same numbers as
/// `billableItems`/`tickets`.
const DEFAULT_INVOICE_PAGE_SIZE: usize = 25;
const MAX_INVOICE_PAGE_SIZE: usize = 100;

/// `{list_key}:{id}` — see `db::InvoiceCursor`'s doc comment. A
/// `list_key` never contains `:`, so the first `:` splits the two.
fn encode_invoice_cursor(i: &db::Invoice) -> String {
    format!("{}:{}", i.list_key, i.id)
}

fn decode_invoice_cursor(cursor: &str) -> Result<db::InvoiceCursor> {
    let (list_key, id) = cursor
        .split_once(':')
        .ok_or_else(|| anyhow!("Invalid cursor"))?;
    if list_key.is_empty() || id.is_empty() {
        return Err(anyhow!("Invalid cursor"));
    }
    Ok(db::InvoiceCursor {
        list_key: list_key.to_string(),
        id: id.to_string(),
    })
}

/// Default/max page size for `tickets`, matching seslogin's periods
/// convention (small default so a queue page render stays cheap; a generous
/// but bounded max so a client can't force an unbounded scan).
const DEFAULT_TICKET_PAGE_SIZE: usize = 25;
const MAX_TICKET_PAGE_SIZE: usize = 100;

/// `{last_activity_at}:{id}` — see `db::TicketCursor`'s doc comment. Mirrors
/// seslogin's `encode_period_cursor`.
fn encode_ticket_cursor(t: &db::Ticket) -> String {
    format!("{}:{}", t.last_activity_at, t.id)
}

fn decode_ticket_cursor(cursor: &str) -> Result<db::TicketCursor> {
    let mut parts = cursor.splitn(2, ':');
    let last_activity_at = parts
        .next()
        .ok_or_else(|| anyhow!("Invalid cursor"))?
        .parse::<u64>()
        .map_err(|_| anyhow!("Invalid cursor"))?;
    let id = parts.next().ok_or_else(|| anyhow!("Invalid cursor"))?;
    if id.is_empty() {
        return Err(anyhow!("Invalid cursor"));
    }
    Ok(db::TicketCursor {
        last_activity_at,
        id: id.to_string(),
    })
}

/// A user's "connected AI app" — an authorized OAuth client. Never exposes the
/// token hashes or the (self-claimed, DCR-issued) `client_id`; the redirect
/// host is what actually identifies the client to a viewer, same reasoning as
/// `OAuthAuthorizationRequest` on the consent screen.
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthGrant {
    rec: db::OAuthGrant,
}

impl OAuthGrant {
    pub(crate) fn new(rec: db::OAuthGrant) -> Self {
        Self { rec }
    }
}

#[Object]
impl OAuthGrant {
    async fn id(&self) -> ID {
        ID(self.rec.id.clone())
    }
    async fn client_name(&self) -> &str {
        &self.rec.client_name
    }
    /// Host the client's tokens redirect back to. Shown alongside the
    /// (unauthenticated, self-claimed) client name, same as on the consent
    /// screen.
    async fn redirect_host(&self) -> String {
        url::Url::parse(&self.rec.redirect_uri)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| self.rec.redirect_uri.clone())
    }
    async fn scope(&self) -> &str {
        &self.rec.scope
    }
    async fn created_at(&self) -> i64 {
        self.rec.created_at as i64
    }
    async fn last_used_at(&self) -> Option<i64> {
        self.rec.last_used_at.map(|t| t as i64)
    }
    /// When this grant's refresh token stops working if it's never used
    /// again. Sliding: it moves out on every refresh, up to the grant's
    /// absolute cap (not exposed — a grant in active use never approaches it).
    async fn refresh_expires_at(&self) -> i64 {
        self.rec.refresh_expires_at as i64
    }
    /// The only instances this connection can reach, as chosen when it was
    /// approved; `null` is every instance the user belongs to.
    async fn instance_ids(&self) -> Option<Vec<ID>> {
        self.rec
            .instance_ids
            .as_ref()
            .map(|ids| ids.iter().map(|id| ID(id.clone())).collect())
    }
    /// The connection can look but not change anything.
    async fn read_only(&self) -> bool {
        self.rec.read_only
    }
}

/// What the OAuth consent screen needs to show before a user approves or denies
/// an authorization request: the client's self-claimed name, and — the one
/// value that actually matters, since dynamic client registration is
/// unauthenticated — the host it will redirect back to.
#[derive(SimpleObject, Clone, Debug)]
pub struct OAuthAuthorizationRequest {
    pub client_name: String,
    pub redirect_host: String,
}

pub struct QueryRoot<A: App + HasDb + Send + Sync> {
    _marker: PhantomData<A>,
}

impl<A: App + HasDb + Send + Sync> QueryRoot<A> {
    pub fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}

impl<A: App + HasDb + Send + Sync> Default for QueryRoot<A> {
    fn default() -> Self {
        Self::new()
    }
}

#[Object]
impl<A: App + HasDb + HasStorage + Send + Sync + 'static> QueryRoot<A> {
    /// Look up an OAuth client + redirect URI before showing the consent
    /// screen. Deliberately returns nothing about the client beyond its
    /// (self-claimed, since registration is unauthenticated) name and the
    /// redirect host — the consent page shows the host prominently precisely
    /// because the name alone can't be trusted. A signed-in `User` only: a
    /// `Requester` capability token is not someone who can grant access.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn oauth_authorization_request(
        &self,
        ctx: &Context<'_>,
        client_id: String,
        redirect_uri: String,
    ) -> Result<OAuthAuthorizationRequest> {
        if !matches!(ctx.data_opt::<AuthInfo>(), Some(AuthInfo::User { .. })) {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        }
        let registration = crate::oauth::client_id_key_from_env()
            .and_then(|key| crate::oauth::decode_client_id(&key, &client_id))
            .ok_or_else(|| anyhow!("Unknown or invalid client"))?;
        if !registration
            .redirect_uris
            .iter()
            .any(|u| u == &redirect_uri)
        {
            return Err(anyhow!("redirect_uri is not registered for this client"));
        }
        let redirect_host = url::Url::parse(&redirect_uri)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .ok_or_else(|| anyhow!("redirect_uri has no host"))?;
        Ok(OAuthAuthorizationRequest {
            client_name: registration.client_name,
            redirect_host,
        })
    }

    /// API build version — the git commit this server was built from.
    async fn version(&self) -> String {
        crate::environment::GIT_REV.to_string()
    }

    /// The authenticated caller's own user record. Guarded on `Authenticated`
    /// (the only requirement Toolbox's guard enum offers that fits a "must
    /// have *some* credential" query), but only a `User` principal actually has
    /// a record to return — a `Requester` capability token hits the explicit
    /// error below rather than some confusing "not found".
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn me(&self, ctx: &Context<'_>) -> Result<User<A>> {
        let Some(AuthInfo::User { id, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(anyhow!("Only an authenticated user has a `me` record"));
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        let rec = app
            .db()
            .get_users(&[id])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| anyhow!("User with ID {id} missing"))?;
        Ok(User::new(rec))
    }

    /// Resolve a slug (from a URL: `/app/:slug`) to the full instance record.
    /// Requires *some* authenticated user (checked here, not via a static
    /// `#[graphql(guard)]`, since the guard's `Member(instance_id)` requirement
    /// needs an instance id this resolver only learns after resolving the
    /// slug) and, once resolved, that the caller is actually a member of that
    /// instance. A slug that doesn't resolve, or that resolves to an instance
    /// the caller isn't a member of, is reported identically — `None` — so a
    /// non-member can't use this to probe which slugs exist.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn instance(&self, ctx: &Context<'_>, slug: String) -> Result<Option<Instance<A>>> {
        let Some(AuthInfo::User { memberships, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        let Some(instance_id) = app.db().get_instance_id_by_slug(&slug).await? else {
            return Ok(None);
        };
        if !memberships.iter().any(|m| m.instance_id == instance_id) {
            return Ok(None);
        }
        let Some(rec) = app
            .db()
            .get_instances(&[&instance_id])
            .await?
            .into_iter()
            .next()
            .flatten()
            .filter(|i| !i.deleted)
        else {
            // A deleted instance is reported identically to "no such
            // instance"/"not a member" — `Ok(None)`, never an error — for
            // the same no-probing reason as the membership check above. A
            // former member's slug-resolve for an instance an operator just
            // soft-deleted should look exactly like it stopped existing.
            return Ok(None);
        };
        Ok(Some(Instance::new(rec)))
    }

    /// Every instance with public ticket submission enabled — the bare
    /// `/submit` list. Unauthenticated by design (this is how an anonymous
    /// visitor finds which organisations accept public tickets), and
    /// deliberately exposes only `name`/`slug`: see [`PublicInstance`]'s doc
    /// comment for why nothing else about a tenant may leak here.
    async fn public_instances(&self, ctx: &Context<'_>) -> Result<Vec<PublicInstance>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instances = app.db().list_instances().await?;
        Ok(instances
            .into_iter()
            .filter(|i| {
                i.public_submission_enabled && !i.deleted && i.kind == db::InstanceKind::Support
            })
            .map(PublicInstance::from)
            .collect())
    }

    /// One of the four ticket listing views, as a Relay connection ordered
    /// newest-activity-first. `status` defaults to `OPEN`; `DELETED` is
    /// owner-only (the explicit way to reach a soft-deleted ticket) —
    /// checked here, not by a static guard, since it depends on the `status`
    /// argument's value. `assignedTo`, when given, takes priority over
    /// `status`'s usual GSI choice and queries `instance_assignee` instead,
    /// narrowed by `status` via a `FilterExpression` when it isn't `ALL` (see
    /// `db::TicketListFilter`'s doc comment).
    ///
    /// **No `search` argument**: filtering a page after reading it would look
    /// like search while silently missing matches outside that page. Use
    /// `searchTickets`, which reads them all and says if it couldn't.
    #[allow(clippy::too_many_arguments)]
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn tickets(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default_with = "TicketStatusFilterType::Open")] status: TicketStatusFilterType,
        assigned_to: Option<ID>,
        after: Option<String>,
        before: Option<String>,
        first: Option<i32>,
        last: Option<i32>,
    ) -> Result<Connection<String, Ticket<A>, EmptyFields, EmptyFields>> {
        let Some(AuthInfo::User { memberships, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        if status == TicketStatusFilterType::Deleted && !is_owner(memberships, instance_id.as_str())
        {
            return Err(ApiError::forbidden("Only an owner can list deleted tickets").into());
        }

        let after_cursor = after.as_deref().map(decode_ticket_cursor).transpose()?;
        let before_cursor = before.as_deref().map(decode_ticket_cursor).transpose()?;
        let has_after = after_cursor.is_some();
        let has_before = before_cursor.is_some();
        let (page_size, is_last_mode) =
            pagination_args(first, last, DEFAULT_TICKET_PAGE_SIZE, MAX_TICKET_PAGE_SIZE)?;
        let fetch_limit = i32::try_from(page_size.saturating_add(1))
            .map_err(|_| anyhow!("Requested page is too large"))?;

        let filter = match &assigned_to {
            Some(uid) => db::TicketListFilter::AssignedTo {
                user_id: uid.to_string(),
                status: match status {
                    TicketStatusFilterType::Open => Some(db::TicketStatus::Open),
                    TicketStatusFilterType::Closed => Some(db::TicketStatus::Closed),
                    TicketStatusFilterType::All => None,
                    TicketStatusFilterType::Deleted => Some(db::TicketStatus::Deleted),
                },
            },
            None => status.list_filter(),
        };

        let app = ctx.data_unchecked::<Arc<A>>();
        let items = app
            .db()
            .list_tickets(
                instance_id.as_str(),
                filter,
                db::ListTicketsPage {
                    after: after_cursor,
                    before: before_cursor,
                    limit: fetch_limit,
                    descending: !is_last_mode,
                },
            )
            .await?;

        Ok(build_connection(
            items,
            page_size,
            is_last_mode,
            has_after,
            has_before,
            |t| (encode_ticket_cursor(t), Ticket::new(t.clone())),
        ))
    }

    /// Find tickets by number (`42`, `#42`, `[#acme-42]`), subject, or
    /// requester/CC address. Every word must match, in any order, ignoring
    /// case. **Message text is not searched.** `status` defaults to `ALL`
    /// (every ticket that isn't deleted); `DELETED` is owner-only, like
    /// `tickets`. An instance with more tickets than one search reads has its
    /// most recently active ones searched, and `complete` is then `false`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn search_tickets(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        query: String,
        #[graphql(default_with = "TicketStatusFilterType::All")] status: TicketStatusFilterType,
    ) -> Result<TicketSearchResult<A>> {
        let Some(AuthInfo::User { memberships, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        if status == TicketStatusFilterType::Deleted && !is_owner(memberships, instance_id.as_str())
        {
            return Err(ApiError::forbidden("Only an owner can search deleted tickets").into());
        }
        let search = TicketSearch::parse(&query).map_err(|e| anyhow!(e))?;

        let app = ctx.data_unchecked::<Arc<A>>();
        let mut tickets = app
            .db()
            .list_tickets(
                instance_id.as_str(),
                status.list_filter(),
                db::ListTicketsPage {
                    after: None,
                    before: None,
                    // One more than is searched, to know whether there are more.
                    limit: ticket_search::MAX_SEARCHED as i32 + 1,
                    descending: true,
                },
            )
            .await?;
        let complete = tickets.len() <= ticket_search::MAX_SEARCHED;
        tickets.truncate(ticket_search::MAX_SEARCHED);
        let searched_count = tickets.len();
        tickets.retain(|t| search.matches(t));
        Ok(TicketSearchResult {
            match_count: tickets.len(),
            tickets: tickets
                .into_iter()
                .take(ticket_search::MAX_RESULTS)
                .map(Ticket::new)
                .collect(),
            searched_count,
            complete,
        })
    }

    /// Fetch a single ticket by id. Reachable by a member of its instance, or
    /// by the `Requester` who opened it (matching `instance_id` *and*
    /// `requester_emails`) — see [`Ticket`]'s doc comment for why a
    /// `Requester` can reach this at all. Anyone else — including a member of
    /// a *different* instance, or a requester who isn't on this ticket —
    /// gets `null`, identically to a nonexistent id, so this can't be used to
    /// probe which ticket ids exist in another instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn ticket(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Ticket<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let Some(rec) = app
            .db()
            .get_tickets(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
        else {
            return Ok(None);
        };
        let visible = match ctx.data_opt::<AuthInfo>() {
            Some(AuthInfo::User { memberships, .. }) => is_member(memberships, &rec.instance_id),
            Some(AuthInfo::Requester { email, instance_id }) => {
                instance_id == &rec.instance_id && rec.requester_emails.iter().any(|e| e == email)
            }
            // Never visible to an integration token — see `messages`'s
            // matching arm above.
            Some(AuthInfo::ApiToken { .. }) => false,
            None => false,
        };
        if !visible {
            return Ok(None);
        }
        Ok(Some(Ticket::new(rec)))
    }

    /// Every project for a finance instance, sorted by name
    /// case-insensitively — the projects list page's data source.
    /// Unpaginated, like `Instance.inboundAddresses` (see
    /// `db::Handler::list_projects_by_instance`'s doc comment for why).
    /// Rejects a support instance with a plain validation error — the caller
    /// is a real member of a real instance, just the wrong kind, unlike
    /// `addInboundAddress`'s "treat as not found" posture for the opposite
    /// direction.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn projects(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_archived: bool,
    ) -> Result<Vec<Project<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        db::require_instance_kind(&instance, db::InstanceKind::Finance).map_err(|e| anyhow!(e))?;
        let mut projects = app
            .db()
            .list_projects_by_instance(instance_id.as_str())
            .await?;
        if !include_archived {
            projects.retain(|p| !p.archived);
        }
        projects.sort_by_key(|p| p.name.to_lowercase());
        Ok(projects.into_iter().map(Project::new).collect())
    }

    /// Fetch a single project by id. Reachable only by a member of its
    /// (finance) instance — a project that doesn't exist, belongs to an
    /// instance the caller isn't a member of, or belongs to a support
    /// instance, is reported identically — `null` — mirroring
    /// [`Self::ticket`]'s no-probing posture.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn project(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Project<A>>> {
        let Some(AuthInfo::User { memberships, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        let Some(rec) = app
            .db()
            .get_projects(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
        else {
            return Ok(None);
        };
        if !is_member(memberships, &rec.instance_id) {
            return Ok(None);
        }
        let is_finance = app
            .db()
            .get_instances(&[rec.instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .is_some_and(|i| i.kind == db::InstanceKind::Finance);
        if !is_finance {
            return Ok(None);
        }
        Ok(Some(Project::new(rec)))
    }

    /// The people of a household instance (account holders and who
    /// spending is for), by name. Archived ones are hidden unless
    /// `includeArchived`. Member; refuses another kind of instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_people(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_archived: bool,
    ) -> Result<Vec<HouseholdPerson<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(
            hh::list_people(&**app, instance_id.as_str(), include_archived)
                .await?
                .into_iter()
                .map(HouseholdPerson::new)
                .collect(),
        )
    }

    /// One household person by id — `null` when missing or in an instance
    /// the caller isn't a member of, alike.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_person(
        &self,
        ctx: &Context<'_>,
        id: ID,
    ) -> Result<Option<HouseholdPerson<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(hh::load_person(ctx, &**app, id.as_str())
            .await?
            .map(HouseholdPerson::new))
    }

    /// The accounts of a household instance: open ones by name, then (with
    /// `includeClosed`) closed ones. With `cardEnding` (the last four
    /// digits a receipt prints), only the account that lists it — closed
    /// ones included only with `includeClosed`. Member; refuses another
    /// kind of instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_accounts(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_closed: bool,
        card_ending: Option<String>,
    ) -> Result<Vec<HouseholdAccount<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(hh::list_accounts(
            &**app,
            instance_id.as_str(),
            include_closed,
            card_ending.as_deref(),
        )
        .await?
        .into_iter()
        .map(HouseholdAccount::new)
        .collect())
    }

    /// One household account by id — `null` when missing or in an instance
    /// the caller isn't a member of, alike.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_account(
        &self,
        ctx: &Context<'_>,
        id: ID,
    ) -> Result<Option<HouseholdAccount<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(hh::load_account(ctx, &**app, id.as_str())
            .await?
            .map(HouseholdAccount::new))
    }

    /// The exchange rate in force on `date` for a household instance: the
    /// nearest rate dated on or before it (weekends and holidays have none),
    /// or `null` when nothing is loaded that early. `pair` is `AUDUSD`
    /// (USD per 1 AUD). Member; refuses another kind of instance.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_fx_rate(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        date: String,
        #[graphql(default = "AUDUSD")] pair: String,
    ) -> Result<Option<HouseholdFxRate>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::fx_rate_on_or_before(&**app, instance_id.as_str(), &date, &pair).await
    }

    /// A household instance's exchange rates dated `from..=to` (`YYYY-MM-DD`,
    /// at most two years), oldest first. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_fx_rates(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        #[graphql(default = "AUDUSD")] pair: String,
    ) -> Result<Vec<HouseholdFxRate>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::fx_rates_in_range(&**app, instance_id.as_str(), &from, &to, &pair).await
    }

    /// A household instance's statement imports, newest first — optionally
    /// one account's. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_import_batches(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
    ) -> Result<Vec<HouseholdImportBatch>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::list_import_batches(
            &**app,
            instance_id.as_str(),
            account_id.as_ref().map(|a| a.as_str()),
        )
        .await
    }

    /// A household instance's import conflicts, newest first — open ones
    /// only unless `includeResolved`. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_conflicts(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_resolved: bool,
    ) -> Result<Vec<HouseholdConflict<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        Ok(
            hh::list_conflicts(&**app, instance_id.as_str(), include_resolved)
                .await?
                .into_iter()
                .map(HouseholdConflict::new)
                .collect(),
        )
    }

    /// Which days each account's imports cover, the gaps between, and its
    /// open conflicts. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_coverage(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdAccountCoverage>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::coverage(&**app, instance_id.as_str()).await
    }

    /// The monthly import checklist: for each account, whether a statement
    /// export is due, which days to export and in what format, and whether a
    /// statement balance should be recorded. `dueAfterDays` (default 7) is how
    /// far behind today an account may be before it is due. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_import_checklist(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        due_after_days: Option<i32>,
    ) -> Result<HouseholdImportChecklist> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::import_checklist(&**app, instance_id.as_str(), due_after_days).await
    }

    /// The household category list — fixed in code, the same for every
    /// household. A transaction's `category` is one of these ids.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_categories(&self) -> Vec<HouseholdCategory> {
        hh::categories()
    }

    /// A household instance's merchants, by name. Member; refuses another
    /// kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_merchants(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdMerchant>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::list_merchants(&**app, instance_id.as_str()).await
    }

    /// A household instance's events — the one-offs a transaction's `event`
    /// can name — by name. Archived ones only with `includeArchived`.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_events(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_archived: bool,
    ) -> Result<Vec<HouseholdEvent>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::list_events(&**app, instance_id.as_str(), include_archived).await
    }

    /// A household's investments as they stand: each holding's units, cost
    /// base, parcels, history and return, worked out from what was recorded,
    /// with totals per set of owners. `personId` keeps only holdings that
    /// person owns or part-owns. Figures are AUD. Member; refuses another
    /// kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_portfolio(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        person_id: Option<ID>,
    ) -> Result<HouseholdPortfolio> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hpf::portfolio(
            &**app,
            instance_id.as_str(),
            person_id.as_ref().map(|p| p.as_str()),
        )
        .await
    }

    /// One holding. `null` when it's missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_holding(
        &self,
        ctx: &Context<'_>,
        id: ID,
    ) -> Result<Option<HouseholdHoldingInfo>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hpf::holding(ctx, &**app, id.as_str()).await
    }

    /// Capital gains and dividends for one Australian financial year
    /// (`financialYear` is the year it starts in), per person; a joint
    /// holding's are shared equally. A guide for an accountant, not advice.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_investment_tax_year(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        financial_year: i32,
        person_id: Option<ID>,
    ) -> Result<HouseholdInvestmentTaxYear> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hpf::tax_year(
            &**app,
            instance_id.as_str(),
            financial_year,
            person_id.as_ref().map(|p| p.as_str()),
        )
        .await
    }

    /// A household instance's rules, in the order they run. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_rules(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdRule>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::list_rules(&**app, instance_id.as_str()).await
    }

    /// What a rule's `match` would catch among the transactions already
    /// imported: the total, and the newest `limit` (≤ 50). Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_rule_matches(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(name = "match")] matcher: HouseholdRuleMatchInput,
        #[graphql(default = 20)] limit: i32,
    ) -> Result<HouseholdRuleMatches> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::rule_matches(&**app, instance_id.as_str(), &matcher, limit).await
    }

    /// Pairs that look like one transfer between two of the household's
    /// accounts, among the transactions dated `from` to `to` (at most two
    /// years): equal and opposite amounts in the same currency, in
    /// different accounts, at most `maxDaysApart` (≤ 14) days apart, neither
    /// side linked, split or already given another kind. Each transaction
    /// appears in at most one pair — those sharing a reference first, then
    /// the closest in time. Links nothing: accept one with
    /// `linkHouseholdTransfer`. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transfer_suggestions(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        #[graphql(default = 3)] max_days_apart: i32,
        #[graphql(default = 50)] limit: i32,
    ) -> Result<HouseholdTransferSuggestions> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::transfer_suggestions(
            &**app,
            instance_id.as_str(),
            &from,
            &to,
            max_days_apart,
            limit,
        )
        .await
    }

    /// What the household spent from `from` to `to` (at most two years),
    /// in AUD cents, grouped one way. Only kind `SPEND`, net of `REFUND`,
    /// is spending: transfers never are, and every other kind is totalled
    /// in `kinds` beside it. A split counts as its parts; a linked refund
    /// without values of its own takes its purchase's; other currencies
    /// convert at the rate on or before the posted date; `business`
    /// spending is totalled apart; spending with an `event` is left out of
    /// the baseline figures. A `SPEND` or `REFUND` with a spread is counted
    /// over the days it covers, pro rata by day — only the days inside the
    /// period, wherever the payment itself is dated; `basis: PAID` counts
    /// every payment on the day it was made instead. Nothing is dropped
    /// silently: `unclassified`, `uncategorisedSpendCents`, `unconverted`
    /// and `needsReviewCount` say what the totals don't yet rest on, and
    /// `spreadFromEarlierCents`, `spreadFromLaterCents` and
    /// `spreadOutCents` what spreading moved across the period's edges.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    #[allow(clippy::too_many_arguments)]
    async fn household_spending_summary(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        #[graphql(default_with = "HouseholdSpendingGroupBy::Category")]
        group_by: HouseholdSpendingGroupBy,
        #[graphql(default)] filter: HouseholdSpendingFilter,
        #[graphql(default)] basis: HouseholdSpendingBasis,
    ) -> Result<HouseholdSpendingSummary> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::spending_summary(
            &**app,
            instance_id.as_str(),
            &from,
            &to,
            group_by,
            &filter,
            basis,
        )
        .await
    }

    /// The lines `householdSpendingSummary` adds up, one by one, for
    /// `from..=to` (at most two years), oldest first: each transaction, or
    /// each part of a split one, with the kind, category, merchant,
    /// beneficiary and event it ends up with (a refund takes its
    /// purchase's where it has none) and its amount in AUD. A payment with
    /// a spread is one line for each calendar month of its days inside the
    /// period (`date`, `spread`), whenever it was paid — unless `basis` is
    /// `PAID`. `spending` marks the ones household spending counts. Lines with no exchange
    /// rate are left out and reported in `unconverted`. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_spending_lines(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        account_id: Option<ID>,
        #[graphql(default)] basis: HouseholdSpendingBasis,
    ) -> Result<HouseholdSpendingLines> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::spending_lines(
            &**app,
            instance_id.as_str(),
            &from,
            &to,
            account_id.as_ref().map(|a| a.as_str()),
            basis,
        )
        .await
    }

    /// The review queue: transactions with no kind yet, or with a field
    /// proposed below `belowConfidence` that nobody has confirmed — oldest
    /// first, at most `limit` (≤ 200), with the total and the number of open
    /// import conflicts. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_needs_review(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
        #[graphql(default = 80)] below_confidence: i32,
        #[graphql(default = 50)] limit: i32,
    ) -> Result<HouseholdReviewQueue> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::needs_review(
            &**app,
            instance_id.as_str(),
            account_id.as_ref().map(|a| a.as_str()),
            below_confidence,
            limit,
        )
        .await
    }

    /// Every transaction with a value nobody has confirmed yet, oldest
    /// first — what the web's review page works through. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_unconfirmed_transactions(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdTransaction>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::unconfirmed_transactions(&**app, instance_id.as_str()).await
    }

    /// The transactions a person flagged for follow-up
    /// (`flagHouseholdFollowUp`), oldest first: they are waiting to be asked
    /// about each. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_follow_ups(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<HouseholdTransaction>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::follow_ups(&**app, instance_id.as_str()).await
    }

    /// The instance's transactions with these ids (at most 100), in the
    /// order asked — how a client reads the other side of a link
    /// (`transferTxnId`, `refundOfTxnId`). An id that is missing or belongs
    /// to another instance is left out. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transactions_by_id(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        ids: Vec<ID>,
    ) -> Result<Vec<HouseholdTransaction>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::transactions_by_id(&**app, instance_id.as_str(), &ids).await
    }

    /// The receipts attached to these transactions (at most 100), each with
    /// its item list — files, what they say, and the lines on them. A
    /// transaction of another instance simply has none. Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_receipts(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        txn_ids: Vec<ID>,
    ) -> Result<Vec<HouseholdReceipt>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hr::receipts(&**app, instance_id.as_str(), &txn_ids).await
    }

    /// Every transaction of the instance that has a receipt, with how many
    /// — for marking them in a list without asking about each. Removed
    /// receipts aren't counted. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_receipt_counts(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<hr::HouseholdReceiptCount>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hr::receipt_counts(&**app, instance_id.as_str()).await
    }

    /// One receipt with its item list. `NOT_FOUND` for a receipt that's
    /// missing, removed or another instance's. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_receipt(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        receipt_id: ID,
    ) -> Result<HouseholdReceipt> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hr::receipt(&**app, instance_id.as_str(), receipt_id.as_str()).await
    }

    /// A short-lived download link for a receipt's file and, with `inline`,
    /// the file itself as base64 when it is at most 3 MB. `NOT_FOUND` for a
    /// receipt that's missing, removed or another instance's. Member;
    /// refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_receipt_file(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        receipt_id: ID,
        #[graphql(default = false)] inline: bool,
    ) -> Result<HouseholdReceiptFile> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hr::receipt_file(&**app, instance_id.as_str(), receipt_id.as_str(), inline).await
    }

    /// Provisional transactions still waiting for their bank transaction
    /// (entered from a receipt by `createHouseholdProvisionalTransaction`,
    /// not yet matched or voided), oldest first — each with whether it is
    /// `stale` and the imported transactions that could be its bank side.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_provisional_transactions(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
    ) -> Result<Vec<super::household_provisional::HouseholdProvisionalItem>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        super::household_provisional::list(&**app, instance_id.as_str()).await
    }

    /// Search the lines of every attached receipt by name: a line matches
    /// when its name contains every word of `query` (ignoring case), dated
    /// `from..=to` — at most two years, by default the two years to today —
    /// newest first, at most `limit` (50; 200 at most). Member; refuses
    /// another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_receipt_items(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        query: String,
        from: Option<String>,
        to: Option<String>,
        limit: Option<i32>,
    ) -> Result<HouseholdReceiptItemMatches> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hr::search_items(
            &**app,
            instance_id.as_str(),
            &query,
            from.as_deref(),
            to.as_deref(),
            limit,
        )
        .await
    }

    /// Every change to one transaction's enrichment, newest first. Any
    /// member; `NOT_FOUND` for a transaction that's missing or not yours.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn household_enrichment_history(
        &self,
        ctx: &Context<'_>,
        txn_id: ID,
    ) -> Result<Vec<HouseholdEnrichmentEvent>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::enrichment_history(ctx, &**app, txn_id.as_str()).await
    }

    /// Balances read off statements, each with what the imported
    /// transactions say about it (`status`, worked out on every read) —
    /// every account's, grouped by account and oldest first, or one's.
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_balance_checks(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
    ) -> Result<Vec<HouseholdBalanceCheck>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::list_balance_checks(
            &**app,
            instance_id.as_str(),
            account_id.as_ref().map(|a| a.as_str()),
        )
        .await
    }

    /// A household instance's transactions dated `from..=to` (`YYYY-MM-DD`,
    /// at most two years), oldest first — every account's, or one's —
    /// optionally narrowed by `filter` (a search, amount, merchant, receipt…).
    /// Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transactions(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
        from: String,
        to: String,
        filter: Option<hh::HouseholdTransactionFilter>,
    ) -> Result<Vec<HouseholdTransaction>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::list_transactions(
            &**app,
            instance_id.as_str(),
            account_id.as_ref().map(|a| a.as_str()),
            &from,
            &to,
            filter.as_ref(),
        )
        .await
    }

    /// The receipt lines that make a household instance's transactions
    /// dated `from..=to` match `householdTransactions(filter: { search })`
    /// — why each is in the list. None for a transaction whose own text
    /// (description, merchant, tags…) already has every word, and none at
    /// all without a `search`. Member; refuses another kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transaction_search_lines(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
        from: String,
        to: String,
        search: Option<String>,
    ) -> Result<Vec<hh::HouseholdSearchLine>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::search_lines(
            &**app,
            instance_id.as_str(),
            account_id.as_ref().map(|a| a.as_str()),
            &from,
            &to,
            search.as_deref(),
        )
        .await
    }

    /// How many of a household instance's transactions dated `from..=to`
    /// (at most two years; every account's, or one's) need each kind of
    /// attention — every issue listed, zeros included. List them with
    /// `householdTransactions(filter: { issue })`. Member; refuses another
    /// kind.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn household_transaction_issue_counts(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        account_id: Option<ID>,
        from: String,
        to: String,
    ) -> Result<Vec<hh::HouseholdTxnIssueCount>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        hh::issue_counts(
            &**app,
            instance_id.as_str(),
            account_id.as_ref().map(|a| a.as_str()),
            &from,
            &to,
        )
        .await
    }

    /// Every client of a finance instance, sorted by name
    /// case-insensitively. Unpaginated, like `projects`, with the same
    /// guard and kind check.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn clients(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(default = false)] include_archived: bool,
    ) -> Result<Vec<Client<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        db::require_instance_kind(&instance, db::InstanceKind::Finance).map_err(|e| anyhow!(e))?;
        let mut clients = app
            .db()
            .list_clients_by_instance(instance_id.as_str())
            .await?;
        if !include_archived {
            clients.retain(|c| !c.archived);
        }
        clients.sort_by_key(|c| c.fields.name.to_lowercase());
        Ok(clients.into_iter().map(Client::new).collect())
    }

    /// Fetch a single client by id — `null` for one that doesn't exist or
    /// that the caller can't see, exactly like `project`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn client(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Client<A>>> {
        let Some(AuthInfo::User { memberships, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        let Some(rec) = app
            .db()
            .get_clients(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
        else {
            return Ok(None);
        };
        // Only a finance instance has clients, so membership is the whole
        // check.
        if !is_member(memberships, &rec.instance_id) {
            return Ok(None);
        }
        Ok(Some(Client::new(rec)))
    }

    /// Billable items in a finance instance — every project's, or one
    /// project's when `projectId` is given — as a Relay connection, newest
    /// `date` first (see `db::Handler::list_billable_items`). Forward-only
    /// (`first`/`after`). Member of `instanceId`; a support instance is
    /// rejected with a plain validation error (like `projects`), and a
    /// `projectId` that doesn't exist or belongs to another instance is
    /// `NOT_FOUND` either way. Superusers get nothing — they don't pass
    /// `Member`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn billable_items(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        project_id: Option<ID>,
        #[graphql(default_with = "BillableItemFilterType::All")] filter: BillableItemFilterType,
        first: Option<i32>,
        after: Option<String>,
    ) -> Result<Connection<String, BillableItem<A>, EmptyFields, EmptyFields>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        db::require_instance_kind(&instance, db::InstanceKind::Finance).map_err(|e| anyhow!(e))?;
        if let Some(project_id) = &project_id {
            app.db()
                .get_projects(&[project_id.as_str()])
                .await?
                .into_iter()
                .next()
                .flatten()
                .filter(|p| p.instance_id == instance.id)
                .ok_or_else(|| ApiError::not_found("Project", project_id.as_str()))?;
        }

        let after_cursor = after
            .as_deref()
            .map(decode_billable_item_cursor)
            .transpose()?;
        let has_after = after_cursor.is_some();
        let (page_size, _) = pagination_args(
            first,
            None,
            DEFAULT_BILLABLE_ITEM_PAGE_SIZE,
            MAX_BILLABLE_ITEM_PAGE_SIZE,
        )?;
        let fetch_limit = i32::try_from(page_size.saturating_add(1))
            .map_err(|_| anyhow!("Requested page is too large"))?;
        let scope = match &project_id {
            Some(p) => db::BillableItemScope::Project(p.as_str()),
            None => db::BillableItemScope::Instance(instance_id.as_str()),
        };
        let items = app
            .db()
            .list_billable_items(
                scope,
                filter.into(),
                db::ListBillableItemsPage {
                    after: after_cursor,
                    limit: fetch_limit,
                },
            )
            .await?;

        Ok(build_connection(
            items,
            page_size,
            false,
            has_after,
            false,
            |i| (encode_billable_item_cursor(i), BillableItem::new(i.clone())),
        ))
    }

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
        let instance = app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        db::require_instance_kind(&instance, db::InstanceKind::Finance).map_err(|e| anyhow!(e))?;
        if let Some(project_id) = &project_id {
            app.db()
                .get_projects(&[project_id.as_str()])
                .await?
                .into_iter()
                .next()
                .flatten()
                .filter(|p| p.instance_id == instance.id)
                .ok_or_else(|| ApiError::not_found("Project", project_id.as_str()))?;
        }

        let after_cursor = after.as_deref().map(decode_expense_cursor).transpose()?;
        let has_after = after_cursor.is_some();
        let (page_size, _) = pagination_args(
            first,
            None,
            DEFAULT_EXPENSE_PAGE_SIZE,
            MAX_EXPENSE_PAGE_SIZE,
        )?;
        let fetch_limit = i32::try_from(page_size.saturating_add(1))
            .map_err(|_| anyhow!("Requested page is too large"))?;
        let scope = match &project_id {
            Some(p) => db::ExpenseScope::Project(p.as_str()),
            None => db::ExpenseScope::Instance(instance_id.as_str()),
        };
        let expenses = app
            .db()
            .list_expenses(
                scope,
                category.map(Into::into),
                brand_filter_arg(&instance, brand_id.as_ref())?,
                db::ListExpensesPage {
                    after: after_cursor,
                    limit: fetch_limit,
                },
            )
            .await?;

        Ok(build_connection(
            expenses,
            page_size,
            false,
            has_after,
            false,
            |e| (encode_expense_cursor(e), Expense::new(e.clone())),
        ))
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
        let Some(AuthInfo::User { id: user_id, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        db::require_instance_kind(&instance, db::InstanceKind::Finance).map_err(|e| anyhow!(e))?;
        let financial_year = match financial_year {
            Some(y) if (2000..=9998).contains(&y) => y,
            Some(_) => return Err(anyhow!("financialYear is out of range")),
            None => {
                let today = chrono::DateTime::from_timestamp(crate::clock::now_sec() as i64, 0)
                    .ok_or_else(|| anyhow!("System clock is out of range"))?
                    .date_naive();
                vehicle::financial_year_of(today)
            }
        };
        let (from, to) = vehicle::financial_year_bounds(financial_year);
        let tenths = app
            .db()
            .sum_vehicle_km_tenths(&instance.id, user_id, &from, &to)
            .await?;
        Ok(VehicleKmSummary {
            financial_year,
            financial_year_label: vehicle::format_financial_year(financial_year),
            total_km: vehicle::format_distance_km(tenths),
            cap_km: vehicle::ANNUAL_CAP_KM,
            rate_cents_per_km: vehicle::rate_for_financial_year(financial_year).ok(),
        })
    }

    /// Invoices in a finance instance — every project's, or one
    /// project's when `projectId` is given — as a Relay connection, newest
    /// `createdAt` first (see `db::Handler::list_invoices`). Same posture as
    /// [`Self::billable_items`]: member of `instanceId`, support instance
    /// rejected with a plain validation error, `projectId` from another
    /// instance is `NOT_FOUND`, superusers get nothing.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    #[allow(clippy::too_many_arguments)]
    async fn invoices(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        project_id: Option<ID>,
        #[graphql(default_with = "InvoiceFilterType::All")] filter: InvoiceFilterType,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
        first: Option<i32>,
        after: Option<String>,
    ) -> Result<Connection<String, Invoice<A>, EmptyFields, EmptyFields>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = app
            .db()
            .get_instances(&[instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| ApiError::not_found("Instance", instance_id.as_str()))?;
        db::require_instance_kind(&instance, db::InstanceKind::Finance).map_err(|e| anyhow!(e))?;
        if let Some(project_id) = &project_id {
            app.db()
                .get_projects(&[project_id.as_str()])
                .await?
                .into_iter()
                .next()
                .flatten()
                .filter(|p| p.instance_id == instance.id)
                .ok_or_else(|| ApiError::not_found("Project", project_id.as_str()))?;
        }

        let after_cursor = after.as_deref().map(decode_invoice_cursor).transpose()?;
        let has_after = after_cursor.is_some();
        let (page_size, _) = pagination_args(
            first,
            None,
            DEFAULT_INVOICE_PAGE_SIZE,
            MAX_INVOICE_PAGE_SIZE,
        )?;
        let fetch_limit = i32::try_from(page_size.saturating_add(1))
            .map_err(|_| anyhow!("Requested page is too large"))?;
        let scope = match &project_id {
            Some(p) => db::InvoiceScope::Project(p.as_str()),
            None => db::InvoiceScope::Instance(instance_id.as_str()),
        };
        let invoices = app
            .db()
            .list_invoices(
                scope,
                filter.to_db(&finance::today_utc()),
                brand_filter_arg(&instance, brand_id.as_ref())?,
                db::ListInvoicesPage {
                    after: after_cursor,
                    limit: fetch_limit,
                },
            )
            .await?;

        Ok(build_connection(
            invoices,
            page_size,
            false,
            has_after,
            false,
            |i| (encode_invoice_cursor(i), Invoice::new(i.clone())),
        ))
    }

    /// Fetch a single invoice by id. Reachable only by a member of its
    /// (finance) instance — missing, wrong instance, and belonging to a
    /// support instance are all reported identically — `null` — mirroring
    /// [`Self::project`]'s no-probing posture. A strongly consistent
    /// `GetItem` (`get_invoice_consistent`), not the dataloader path: the web
    /// app navigates straight here right after `createInvoice`/
    /// `finalizeInvoice`, so an eventually consistent read could still show
    /// "not found" for an invoice this same request just created.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn invoice(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Invoice<A>>> {
        let Some(AuthInfo::User { memberships, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        let Some(rec) = app.db().get_invoice_consistent(id.as_str()).await? else {
            return Ok(None);
        };
        if !is_member(memberships, &rec.instance_id) {
            return Ok(None);
        }
        let is_finance = app
            .db()
            .get_instances(&[rec.instance_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .is_some_and(|i| i.kind == db::InstanceKind::Finance);
        if !is_finance {
            return Ok(None);
        }
        Ok(Some(Invoice::new(rec)))
    }

    /// Credit notes in a finance instance — all of them, or one
    /// invoice's when `invoiceId` is given — as a Relay connection, newest
    /// first. Same posture as [`Self::invoices`].
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn credit_notes(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        invoice_id: Option<ID>,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
        first: Option<i32>,
        after: Option<String>,
    ) -> Result<Connection<String, CreditNote<A>, EmptyFields, EmptyFields>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = require_finance_instance(&**app, &instance_id).await?;
        if let Some(invoice_id) = &invoice_id {
            app.db()
                .get_invoices(&[invoice_id.as_str()])
                .await?
                .into_iter()
                .next()
                .flatten()
                .filter(|i| i.instance_id == instance.id)
                .ok_or_else(|| ApiError::not_found("Invoice", invoice_id.as_str()))?;
        }
        let after_cursor = after
            .as_deref()
            .map(decode_invoice_cursor)
            .transpose()?
            .map(|c| db::CreditNoteCursor {
                list_key: c.list_key,
                id: c.id,
            });
        let has_after = after_cursor.is_some();
        let (page_size, _) = pagination_args(
            first,
            None,
            DEFAULT_INVOICE_PAGE_SIZE,
            MAX_INVOICE_PAGE_SIZE,
        )?;
        let fetch_limit = i32::try_from(page_size.saturating_add(1))
            .map_err(|_| anyhow!("Requested page is too large"))?;
        let scope = match &invoice_id {
            Some(i) => db::CreditNoteScope::Invoice(i.as_str()),
            None => db::CreditNoteScope::Instance(instance.id.as_str()),
        };
        let notes = app
            .db()
            .list_credit_notes(
                scope,
                brand_filter_arg(&instance, brand_id.as_ref())?,
                db::ListCreditNotesPage {
                    after: after_cursor,
                    limit: fetch_limit,
                },
            )
            .await?;
        Ok(build_connection(
            notes,
            page_size,
            false,
            has_after,
            false,
            |n| {
                (
                    format!("{}:{}", n.created_at, n.id),
                    CreditNote::new(n.clone()),
                )
            },
        ))
    }

    /// One credit note by id — `null` for missing, not-yours and a support
    /// instance alike, like [`Self::invoice`].
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Authenticated)")]
    async fn credit_note(&self, ctx: &Context<'_>, id: ID) -> Result<Option<CreditNote<A>>> {
        let Some(AuthInfo::User { memberships, .. }) = ctx.data_opt::<AuthInfo>() else {
            return Err(ApiError::forbidden("Must be authenticated as a user").into());
        };
        let app = ctx.data_unchecked::<Arc<A>>();
        let Some(rec) = app.db().get_credit_note_consistent(id.as_str()).await? else {
            return Ok(None);
        };
        if !is_member(memberships, &rec.instance_id) {
            return Ok(None);
        }
        Ok(Some(CreditNote::new(rec)))
    }

    /// The BAS figures for `from..=to` (`YYYY-MM-DD`, at most 2 years
    /// apart): sales and GST on sales (G1/1A) from finalized invoices,
    /// credit notes and payments on the chosen `basis`, and purchases and
    /// GST on purchases (1B) from expenses by their date. See
    /// `finance::report::gst_summary` for exactly how each basis counts.
    /// Member; a support instance is rejected.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn gst_report(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        from: String,
        to: String,
        basis: ReportBasisType,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
    ) -> Result<GstReport> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = require_finance_instance(&**app, &instance_id).await?;
        let (from, to) = validate_report_range(&from, &to)?;
        let brand = brand_filter_arg(&instance, brand_id.as_ref())?;
        let mut invoices = app
            .db()
            .list_all_finalized_invoices(db::InvoiceScope::Instance(&instance.id))
            .await?;
        let mut credit_notes = app
            .db()
            .list_all_credit_notes(db::CreditNoteScope::Instance(&instance.id))
            .await?;
        let mut expenses = app
            .db()
            .list_expenses_in_range(&instance.id, &from, &to)
            .await?;
        if let Some(brand) = brand {
            invoices.retain(|i| brand.matches(i.brand_id.as_deref()));
            credit_notes.retain(|n| brand.matches(n.brand_id.as_deref()));
            expenses.retain(|e| brand.matches(e.fields.brand_id.as_deref()));
        }
        let summary = report::gst_summary(
            basis.into(),
            &from,
            &to,
            &invoices,
            &credit_notes,
            &expenses,
            instance.gst_registered,
        );
        Ok(GstReport {
            net_gst_cents: summary.net_gst_cents(),
            from,
            to,
            basis,
            gst_registered: instance.gst_registered,
            currency: instance.currency_or_default().to_string(),
            sales_cents: summary.sales_cents,
            gst_on_sales_cents: summary.gst_on_sales_cents,
            purchases_cents: summary.purchases_cents,
            capital_purchases_cents: summary.capital_purchases_cents,
            gst_on_purchases_cents: summary.gst_on_purchases_cents,
            invoice_count: summary.invoice_count as i32,
            credit_note_count: summary.credit_note_count as i32,
            payment_count: summary.payment_count as i32,
            expense_count: summary.expense_count as i32,
        })
    }

    /// Aged receivables: every finalized invoice with a balance owing,
    /// bucketed by days past due as of today (UTC). Member; a support
    /// instance is rejected.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn receivables(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
    ) -> Result<ReceivablesReport<A>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = require_finance_instance(&**app, &instance_id).await?;
        let brand = brand_filter_arg(&instance, brand_id.as_ref())?;
        let mut invoices = app
            .db()
            .list_all_finalized_invoices(db::InvoiceScope::Instance(&instance.id))
            .await?;
        if let Some(brand) = brand {
            invoices.retain(|i| brand.matches(i.brand_id.as_deref()));
        }
        let today = finance::today_utc();
        let (aging, outstanding) = report::aging(&invoices, &today);
        let client_of: std::collections::HashMap<String, String> = app
            .db()
            .list_projects_by_instance(&instance.id)
            .await?
            .into_iter()
            .map(|p| (p.id, p.client_id))
            .collect();
        let clients: std::collections::HashMap<String, db::Client> = app
            .db()
            .list_clients_by_instance(&instance.id)
            .await?
            .into_iter()
            .map(|c| (c.id.clone(), c))
            .collect();
        let by_client = report::balances_by_client(&outstanding, &client_of, &today)
            .into_iter()
            .filter_map(|b| {
                let client = clients.get(&b.client_id)?.clone();
                Some((b, client))
            })
            .collect();
        Ok(ReceivablesReport {
            invoices: outstanding.into_iter().cloned().collect(),
            as_of: today,
            currency: instance.currency_or_default().to_string(),
            aging,
            by_client,
            _marker: PhantomData,
        })
    }

    /// A CSV export for `from..=to` (`YYYY-MM-DD`, at most 2 years apart):
    /// finalized invoices by issue date, credit notes by issue date,
    /// payments by payment date, or expenses by date. Returned as the CSV
    /// text itself; the web app saves it as a file. Member; a support
    /// instance is rejected. See `finance::csv`.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Member(instance_id.to_string()))")]
    async fn finance_export(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        kind: CsvExportType,
        from: String,
        to: String,
        #[graphql(desc = "Only this brand's (`\"default\"` for the default brand).")]
        brand_id: Option<ID>,
    ) -> Result<String> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let instance = require_finance_instance(&**app, &instance_id).await?;
        let (from, to) = validate_report_range(&from, &to)?;
        let brand = brand_filter_arg(&instance, brand_id.as_ref())?;
        let in_brand = |row_brand: Option<&str>| brand.is_none_or(|b| b.matches(row_brand));
        let directory = finance::csv::Directory {
            projects: app
                .db()
                .list_projects_by_instance(&instance.id)
                .await?
                .into_iter()
                .map(|p| (p.id.clone(), p))
                .collect(),
            clients: app
                .db()
                .list_clients_by_instance(&instance.id)
                .await?
                .into_iter()
                .map(|c| (c.id.clone(), c))
                .collect(),
        };
        Ok(match finance::csv::Export::from(kind) {
            finance::csv::Export::Expenses => {
                let mut expenses = app
                    .db()
                    .list_expenses_in_range(&instance.id, &from, &to)
                    .await?;
                expenses.retain(|e| in_brand(e.fields.brand_id.as_deref()));
                finance::csv::expenses(&expenses, &directory, &from, &to, instance.gst_registered)
            }
            export => {
                let invoices = app
                    .db()
                    .list_all_finalized_invoices(db::InvoiceScope::Instance(&instance.id))
                    .await?;
                let branded: Vec<db::Invoice> = invoices
                    .iter()
                    .filter(|i| in_brand(i.brand_id.as_deref()))
                    .cloned()
                    .collect();
                match export {
                    finance::csv::Export::Invoices => {
                        finance::csv::invoices(&branded, &directory, &from, &to)
                    }
                    finance::csv::Export::Payments => {
                        finance::csv::payments(&branded, &directory, &from, &to)
                    }
                    _ => {
                        let mut notes = app
                            .db()
                            .list_all_credit_notes(db::CreditNoteScope::Instance(&instance.id))
                            .await?;
                        notes.retain(|n| in_brand(n.brand_id.as_deref()));
                        let numbers = invoices
                            .iter()
                            .filter_map(|i| Some((i.id.clone(), i.display_number.clone()?)))
                            .collect();
                        finance::csv::credit_notes(&notes, &numbers, &directory, &from, &to)
                    }
                }
            }
        })
    }

    // ── Admin (superuser-only) ──────────────────────────────────────────────

    /// Every instance, **including soft-deleted ones**, sorted by name — the
    /// admin instance list. Superuser-only; unlike every other way an
    /// `Instance` is reached, this deliberately does not filter `deleted`
    /// out, since restoring a deleted instance is exactly what this list is
    /// for. A superuser reaching an instance this way still gets no ticket
    /// access to it — see `CLAUDE.md`'s superuser boundary house rule; this
    /// query and `adminInstance` expose settings-shaped data only
    /// (`Instance`'s own fields, `inboundAddresses`, `members`), never a
    /// `tickets`/`ticket` path, because `Instance` has none.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn admin_instances(&self, ctx: &Context<'_>) -> Result<Vec<Instance<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let mut instances = app.db().list_instances().await?;
        instances.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(instances.into_iter().map(Instance::new).collect())
    }

    /// One instance by id, including a soft-deleted one; `null` if no
    /// instance has that id at all. Superuser-only — see
    /// [`Self::admin_instances`]'s doc comment.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn admin_instance(&self, ctx: &Context<'_>, id: ID) -> Result<Option<Instance<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rec = app
            .db()
            .get_instances(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten();
        Ok(rec.map(Instance::new))
    }

    /// Every user, sorted by email — the admin user list. Superuser-only.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn admin_users(&self, ctx: &Context<'_>) -> Result<Vec<User<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let mut users = app.db().list_users().await?;
        users.sort_by(|a, b| a.email.cmp(&b.email));
        Ok(users.into_iter().map(User::new).collect())
    }

    /// One user by id; `null` if no user has that id. Superuser-only. The
    /// returned `User`'s `memberships` field is how the admin user page
    /// shows which instances this user belongs to and in what role — see
    /// [`User::memberships`]'s doc comment for why that field, not a
    /// separate superuser-only one, is reused here. `passkeys` stays
    /// self-only even when reached this way — see that field's doc comment.
    #[graphql(guard = "AuthGuard::new(AuthRequirement::Superuser)")]
    async fn admin_user(&self, ctx: &Context<'_>, id: ID) -> Result<Option<User<A>>> {
        let app = ctx.data_unchecked::<Arc<A>>();
        let rec = app
            .db()
            .get_users(&[id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten();
        Ok(rec.map(User::new))
    }
}

#[cfg(test)]
mod ticket_cursor_tests {
    use super::*;

    #[test]
    fn ticket_cursor_round_trips() {
        let t = db::Ticket {
            id: "tick0000001".into(),
            instance_id: "inst1".into(),
            number: 7,
            subject: "Help".into(),
            status: db::TicketStatus::Open,
            requester_emails: vec!["a@example.com".into()],
            cc_emails: vec![],
            assignee_user_id: None,
            reply_token: "0123456789abcdef".into(),
            created_at: 1_000,
            updated_at: 1_000,
            last_activity_at: 1_234_567,
            has_attachments: false,
        };
        let cursor = encode_ticket_cursor(&t);
        assert_eq!(cursor, "1234567:tick0000001");
        let decoded = decode_ticket_cursor(&cursor).unwrap();
        assert_eq!(decoded.last_activity_at, 1_234_567);
        assert_eq!(decoded.id, "tick0000001");
    }

    #[test]
    fn decode_ticket_cursor_rejects_missing_separator() {
        assert!(decode_ticket_cursor("nosep").is_err());
    }

    #[test]
    fn decode_ticket_cursor_rejects_non_numeric_timestamp() {
        assert!(decode_ticket_cursor("notanumber:tick1").is_err());
    }

    #[test]
    fn decode_ticket_cursor_rejects_empty_id() {
        assert!(decode_ticket_cursor("1234567:").is_err());
    }

    #[test]
    fn decode_ticket_cursor_rejects_empty_string() {
        assert!(decode_ticket_cursor("").is_err());
    }

    #[test]
    fn decode_ticket_cursor_accepts_an_id_containing_a_colon() {
        // splitn(2, ':') means only the first colon splits — an id (unlikely
        // in practice, since ids are nanoids, but not schema-forbidden)
        // containing a colon must not truncate.
        let decoded = decode_ticket_cursor("42:abc:def").unwrap();
        assert_eq!(decoded.last_activity_at, 42);
        assert_eq!(decoded.id, "abc:def");
    }
}
