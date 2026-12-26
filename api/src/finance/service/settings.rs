//! A finance instance's settings: the seller's details, its brands, and how
//! its documents are numbered. Changing any of them takes an owner of the
//! instance or a superuser; none changes a finalized document.

use anyhow::{Result, anyhow};

use super::{MAX_FIELD_LEN, MAX_LONG_FIELD_LEN, normalize_field, one, require_finance_instance};
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;

/// The seller details an invoice prints and its defaults. A blank string
/// clears its attribute.
#[derive(Clone, Debug, Default)]
pub struct FinanceSettingsInput {
    pub business_name: String,
    pub business_abn: String,
    pub business_address: String,
    pub business_phone: String,
    pub business_email: String,
    pub payment_details: String,
    pub gst_registered: bool,
    /// 3 uppercase letters; blank for the default (`AUD`).
    pub currency: String,
    /// `0..=365`; `None` for the default (14).
    pub payment_terms_days: Option<i32>,
}

/// A brand as a caller gives it. An unset or blank optional field uses the
/// default brand's when an invoice is printed.
#[derive(Clone, Debug, Default)]
pub struct BrandInput {
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub payment_details: Option<String>,
}

/// How document numbers print.
#[derive(Clone, Debug)]
pub struct NumberFormatInput {
    pub invoice_prefix: String,
    pub credit_note_prefix: String,
    pub padding: i32,
}

/// Full-replace the seller settings: a field left blank is cleared, not left
/// alone.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: FinanceSettingsInput,
) -> Result<db::Instance> {
    who.require_owner_or_superuser(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;

    let business_name = short_field(&input.business_name, "businessName")?;
    let business_abn = short_field(&input.business_abn, "businessAbn")?;
    let business_address = long_field(&input.business_address, "businessAddress")?;
    let business_phone = short_field(&input.business_phone, "businessPhone")?;
    let business_email = short_field(&input.business_email, "businessEmail")?;
    let payment_details = long_field(&input.payment_details, "paymentDetails")?;
    let currency = {
        let trimmed = input.currency.trim();
        if trimmed.is_empty() {
            None
        } else {
            db::validate_currency_code(trimmed).map_err(|e| anyhow!(e))?;
            Some(trimmed.to_string())
        }
    };
    let payment_terms_days = input
        .payment_terms_days
        .map(finance::validate_payment_terms_days)
        .transpose()
        .map_err(|e| anyhow!(e))?;

    app.db()
        .update_instance(
            &instance.id,
            db::InstanceUpdateShape::SetFinanceSettings {
                business_name: business_name.as_deref(),
                business_abn: business_abn.as_deref(),
                business_address: business_address.as_deref(),
                business_phone: business_phone.as_deref(),
                business_email: business_email.as_deref(),
                payment_details: payment_details.as_deref(),
                gst_registered: input.gst_registered,
                currency: currency.as_deref(),
                payment_terms_days,
            },
        )
        .await?;

    Ok(db::Instance {
        business_name,
        business_abn,
        business_address,
        business_phone,
        business_email,
        payment_details,
        gst_registered: input.gst_registered,
        currency,
        payment_terms_days,
        ..instance
    })
}

/// Add a brand, at most `db::MAX_BRANDS`. Returns the instance.
pub async fn add_brand(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: BrandInput,
) -> Result<db::Instance> {
    who.require_owner_or_superuser(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    if instance.brands.len() >= db::MAX_BRANDS {
        return Err(anyhow!(
            "An instance can have at most {} brands",
            db::MAX_BRANDS
        ));
    }
    let brand = validate_brand(&instance, crate::dynamodb::new_id(), &input, false)?;
    let mut brands = instance.brands.clone();
    brands.push(brand);
    save_brands(app, instance, brands).await
}

/// Full-replace a brand, including `archived`. The default brand is the
/// seller settings, so it is refused here. Returns the instance.
pub async fn update_brand(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    brand_id: &str,
    input: BrandInput,
    archived: bool,
) -> Result<db::Instance> {
    who.require_owner_or_superuser(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    if brand_id == db::DEFAULT_BRAND_ID {
        return Err(anyhow!(
            "The default brand is the finance settings — edit those instead"
        ));
    }
    let Some(index) = instance.brands.iter().position(|b| b.id == brand_id) else {
        return Err(ApiError::not_found("Brand", brand_id).into());
    };
    let brand = validate_brand(&instance, brand_id.to_string(), &input, archived)?;
    let mut brands = instance.brands.clone();
    brands[index] = brand;
    save_brands(app, instance, brands).await
}

/// Set the next invoice number to be assigned: at least 1, and forward only
/// (`CONFLICT` otherwise).
pub async fn set_next_invoice_number(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    next: i32,
) -> Result<db::Instance> {
    who.require_owner_or_superuser(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let last = last_before(next)?;
    if !app.db().set_last_invoice_number(&instance.id, last).await? {
        return Err(ApiError::conflict("The next invoice number can only move forward").into());
    }
    Ok(instance)
}

/// [`set_next_invoice_number`] for credit notes, which have a sequence of
/// their own.
pub async fn set_next_credit_note_number(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    next: i32,
) -> Result<db::Instance> {
    who.require_owner_or_superuser(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let last = last_before(next)?;
    if !app
        .db()
        .set_last_credit_note_number(&instance.id, last)
        .await?
    {
        return Err(ApiError::conflict("The next credit note number can only move forward").into());
    }
    Ok(instance)
}

/// Set how invoice and credit-note numbers print, for documents issued from
/// now on. The two prefixes must differ and a credit note's can't be blank,
/// so the sequences can't be confused.
pub async fn set_number_format(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    input: NumberFormatInput,
) -> Result<db::Instance> {
    who.require_owner_or_superuser(instance_id)?;
    let instance = require_finance_instance(app, instance_id).await?;
    let invoice_prefix = input.invoice_prefix.trim();
    let credit_note_prefix = input.credit_note_prefix.trim();
    db::validate_number_prefix(invoice_prefix).map_err(|e| anyhow!(e))?;
    db::validate_number_prefix(credit_note_prefix).map_err(|e| anyhow!(e))?;
    if credit_note_prefix.is_empty() {
        return Err(anyhow!(
            "Give credit notes a prefix, so their numbers can't be mistaken for invoices'"
        ));
    }
    if credit_note_prefix == invoice_prefix {
        return Err(anyhow!("Invoices and credit notes need different prefixes"));
    }
    let padding = u32::try_from(input.padding)
        .ok()
        .filter(|p| (1..=db::MAX_NUMBER_PADDING).contains(p))
        .ok_or_else(|| {
            anyhow!(
                "Padding must be between 1 and {} digits",
                db::MAX_NUMBER_PADDING
            )
        })?;
    // Defaults are stored as absent attributes.
    let format = db::NumberFormat {
        invoice_prefix: (!invoice_prefix.is_empty()).then(|| invoice_prefix.to_string()),
        credit_note_prefix: (credit_note_prefix != db::DEFAULT_CREDIT_NOTE_PREFIX)
            .then(|| credit_note_prefix.to_string()),
        padding: (padding != db::DEFAULT_NUMBER_PADDING).then_some(padding),
    };
    app.db()
        .update_instance(
            &instance.id,
            db::InstanceUpdateShape::SetNumberFormat(&format),
        )
        .await?;
    Ok(db::Instance {
        number_format: format,
        ..instance
    })
}

/// The number the next finalized invoice will get. For an instance the
/// caller has already been allowed to read.
pub async fn next_invoice_number(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
) -> Result<i32> {
    Ok(number_after(
        app.db().get_invoice_counter(&instance.id).await?,
    ))
}

/// The credit-note counterpart of [`next_invoice_number`].
pub async fn next_credit_note_number(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
) -> Result<i32> {
    Ok(number_after(
        app.db().get_credit_note_counter(&instance.id).await?,
    ))
}

/// An instance the caller is a member of, whatever its kind, or `None`: what
/// its brands, terms and GST registration are read from.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Option<db::Instance>> {
    if !who.require_user()?.is_member(instance_id) {
        return Ok(None);
    }
    Ok(one(app.db().get_instances(&[instance_id]).await?))
}

/// Every name an instance issues under: the default brand, then the others in
/// the order they were added, archived ones included. Empty for an instance
/// that isn't a finance one.
pub fn brands(instance: &db::Instance) -> Vec<db::Brand> {
    if instance.kind != db::InstanceKind::Finance {
        return Vec::new();
    }
    std::iter::once(default_brand(instance))
        .chain(instance.brands.iter().cloned())
        .collect()
}

/// The brand `brand_id` names on `instance` — the default brand for `None`
/// (and for an id the instance doesn't have).
pub fn brand(instance: &db::Instance, brand_id: Option<&str>) -> db::Brand {
    finance::brand::find(instance, brand_id)
        .cloned()
        .unwrap_or_else(|| default_brand(instance))
}

/// The default brand (id `db::DEFAULT_BRAND_ID`), which is never stored: it is
/// the instance's own seller settings.
fn default_brand(instance: &db::Instance) -> db::Brand {
    db::Brand {
        id: db::DEFAULT_BRAND_ID.to_string(),
        name: instance.business_name.clone().unwrap_or_default(),
        email: instance.business_email.clone(),
        phone: instance.business_phone.clone(),
        address: instance.business_address.clone(),
        payment_details: instance.payment_details.clone(),
        archived: false,
    }
}

/// The counter value that makes `next` the next number: the counters hold the
/// last one used.
fn last_before(next: i32) -> Result<u64> {
    if next < 1 {
        return Err(anyhow!("next must be at least 1"));
    }
    Ok(u64::try_from(next - 1).unwrap_or(0))
}

/// The number that follows a counter's value, `0` meaning none used yet.
fn number_after(counter: u64) -> i32 {
    i32::try_from(counter.saturating_add(1)).unwrap_or(i32::MAX)
}

/// Trim a settings field; blank is `None`, which clears the attribute. At
/// most [`MAX_FIELD_LEN`].
fn short_field(raw: &str, field_name: &str) -> Result<Option<String>> {
    normalize_field(Some(raw), field_name, MAX_FIELD_LEN)
}

/// [`short_field`] for a multi-line field, at most [`MAX_LONG_FIELD_LEN`].
fn long_field(raw: &str, field_name: &str) -> Result<Option<String>> {
    normalize_field(Some(raw), field_name, MAX_LONG_FIELD_LEN)
}

/// Trim and validate a [`BrandInput`] into a brand with the given `id` and
/// `archived` flag. Names must be unique (case-insensitively) among the
/// instance's other brands.
fn validate_brand(
    instance: &db::Instance,
    id: String,
    input: &BrandInput,
    archived: bool,
) -> Result<db::Brand> {
    let name =
        short_field(&input.name, "name")?.ok_or_else(|| anyhow!("Brand name is required"))?;
    if instance
        .brands
        .iter()
        .any(|b| b.id != id && b.name.to_lowercase() == name.to_lowercase())
    {
        return Err(anyhow!("There is already a brand called {name:?}"));
    }
    let opt = |v: &Option<String>, field: &str| short_field(v.as_deref().unwrap_or(""), field);
    let opt_long = |v: &Option<String>, field: &str| long_field(v.as_deref().unwrap_or(""), field);
    Ok(db::Brand {
        id,
        name,
        email: opt(&input.email, "email")?,
        phone: opt(&input.phone, "phone")?,
        address: opt_long(&input.address, "address")?,
        payment_details: opt_long(&input.payment_details, "paymentDetails")?,
        archived,
    })
}

/// Write `brands` over the list `instance` was read with — `CONFLICT` if it
/// changed in between — and return the instance as it now stands.
async fn save_brands(
    app: &(impl HasDb + Sync),
    mut instance: db::Instance,
    brands: Vec<db::Brand>,
) -> Result<db::Instance> {
    if !app
        .db()
        .set_brands(&instance.id, &instance.brands, &brands)
        .await?
    {
        return Err(ApiError::conflict(
            "Brands changed while you were editing them — reload and try again",
        )
        .into());
    }
    instance.brands = brands;
    Ok(instance)
}
