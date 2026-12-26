//! A finance instance's settings, numbering and brands. See
//! `finance::service::settings`.

use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_graphql::dataloader::DataLoader;
use async_graphql::{Context, ID, InputObject, Object, SimpleObject};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};
use crate::db;
use crate::finance::service::settings;
use crate::graphql::auth::{AuthGuard, AuthRequirement, actor};
use crate::graphql::dataloader::{DatabaseLoader, InstanceId};
use crate::graphql::instance::Instance;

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
        settings::next_invoice_number(&**app, &self.rec).await
    }
    /// The credit-note counterpart of `nextInvoiceNumber`.
    async fn next_credit_note_number(&self, ctx: &Context<'_>) -> Result<i32> {
        let app = ctx.data_unchecked::<Arc<A>>();
        settings::next_credit_note_number(&**app, &self.rec).await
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
/// `updateFinanceSettings`'s doc comment for the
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

impl From<FinanceSettingsInput> for settings::FinanceSettingsInput {
    fn from(i: FinanceSettingsInput) -> Self {
        Self {
            business_name: i.business_name,
            business_abn: i.business_abn,
            business_address: i.business_address,
            business_phone: i.business_phone,
            business_email: i.business_email,
            payment_details: i.payment_details,
            gst_registered: i.gst_registered,
            currency: i.currency,
            payment_terms_days: i.payment_terms_days,
        }
    }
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

impl From<BrandInput> for settings::BrandInput {
    fn from(i: BrandInput) -> Self {
        Self {
            name: i.name,
            email: i.email,
            phone: i.phone,
            address: i.address,
            payment_details: i.payment_details,
        }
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
            is_default: b.id == db::DEFAULT_BRAND_ID,
            brand_id: ID(b.id),
            name: b.name,
            email: b.email,
            phone: b.phone,
            address: b.address,
            payment_details: b.payment_details,
            archived: b.archived,
        }
    }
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
    Ok(settings::brand(&instance, brand_id).into())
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

pub(super) struct FinanceSettingsMutation<A> {
    pub(super) app: Arc<A>,
}

#[Object]
impl<A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static>
    FinanceSettingsMutation<A>
{
    /// Full-replace a finance instance's seller settings/payment footer —
    /// `InstanceUpdateShape::SetFinanceSettings`. Owner-or-superuser, the
    /// same posture as `addInboundAddress`/`createApiToken`: this is
    /// instance settings, not something a plain agent can change. Rejects a
    /// support instance (`db::require_instance_kind`) — see CLAUDE.md's
    /// "Finance" house rule.
    ///
    /// Every string field in `input` is trimmed; a blank result after
    /// trimming `REMOVE`s the corresponding attribute rather than writing an
    /// empty string, per the omit-optional-attributes house rule — this is a
    /// full replace, so a field the caller leaves blank is explicitly
    /// cleared, not left alone. `gstRegistered` is written `true` or
    /// `REMOVE`d — see `db::Instance::gst_registered`'s doc comment.
    /// `currency` follows the same blank-means-absent rule (absent defaults
    /// to `"AUD"` — `db::Instance::currency_or_default`); a non-blank value
    /// must be 3 uppercase ASCII letters (`db::validate_currency_code`).
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn update_finance_settings(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: FinanceSettingsInput,
    ) -> Result<Instance<A>> {
        let row = settings::update(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Add a brand — another name this finance instance issues under
    /// (e.g. a registered business name beside the owner's legal name).
    /// Owner-or-superuser, like `updateFinanceSettings`: brands are
    /// instance settings. At most `db::MAX_BRANDS`. Returns the instance,
    /// so a client's cached `brands` updates in place. See CLAUDE.md's
    /// "Brands" entry.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn add_brand(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        input: BrandInput,
    ) -> Result<Instance<A>> {
        let row = settings::add_brand(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            input.into(),
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Full-replace a brand, including `archived` (default `false`). An
    /// archived brand can't be chosen for a new project or expense but
    /// still appears in filters; there is no delete. The default brand
    /// (`"default"`) is the instance's finance settings — change it with
    /// `updateFinanceSettings`. Changing a brand changes drafts and
    /// future invoices, never a finalized one.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn update_brand(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        brand_id: ID,
        input: BrandInput,
        #[graphql(default)] archived: bool,
    ) -> Result<Instance<A>> {
        let row = settings::update_brand(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            brand_id.as_str(),
            input.into(),
            archived,
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Owner-or-superuser: set the next invoice number to be assigned by
    /// `finalizeInvoice` (`db::Handler::set_last_invoice_number` writes
    /// `next - 1` to the counter). Forward-only — `CONFLICT` if `next`
    /// would move the counter backward. `next` must be at least 1.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn set_next_invoice_number(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        next: i32,
    ) -> Result<Instance<A>> {
        let row = settings::set_next_invoice_number(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            next,
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Owner-or-superuser: the credit-note counterpart of
    /// `setNextInvoiceNumber` — forward-only, `next` at least 1.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn set_next_credit_note_number(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        next: i32,
    ) -> Result<Instance<A>> {
        let row = settings::set_next_credit_note_number(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            next,
        )
        .await?;
        Ok(Instance::new(row))
    }

    /// Owner-or-superuser: how invoice and credit-note numbers print — a
    /// prefix for each (≤ 12 characters of letters, digits, spaces and
    /// `. _ -`; the invoice prefix may be blank, the credit-note one may
    /// not, so the two sequences can't be confused) and a zero-padding
    /// width (`1..=8`). Applies to documents issued from now on: each
    /// document's number is frozen as it was printed.
    #[graphql(
        guard = "AuthGuard::new(AuthRequirement::InstanceOwnerOrSuperuser(instance_id.to_string()))"
    )]
    async fn set_number_format(
        &self,
        ctx: &Context<'_>,
        instance_id: ID,
        invoice_prefix: String,
        credit_note_prefix: String,
        padding: i32,
    ) -> Result<Instance<A>> {
        let row = settings::set_number_format(
            &*self.app,
            actor(ctx).writer()?,
            instance_id.as_str(),
            settings::NumberFormatInput {
                invoice_prefix,
                credit_note_prefix,
                padding,
            },
        )
        .await?;
        Ok(Instance::new(row))
    }
}
