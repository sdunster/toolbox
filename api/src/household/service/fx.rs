//! A household's AUD/USD exchange rates.

use anyhow::{Result, anyhow};

use super::household_instance;
use crate::access::{Actor, Writer};
use crate::app::HasDb;
use crate::db;
use crate::db::prelude::*;
use crate::finance;
use crate::household::fx;

/// What an import of rates wrote.
#[derive(Clone, Debug)]
pub struct FxImport {
    pub pair: String,
    /// Distinct dates written (re-importing a date overwrites it).
    pub imported: usize,
    /// Rows with a date but no usable rate (empty cell, `CLOSED`, …).
    pub skipped: usize,
    pub first_date: Option<String>,
    pub last_date: Option<String>,
}

/// The longest span [`rates_in_range`] returns, in days (two years, like the
/// finance reports): ~500 business-day rows.
const MAX_FX_RANGE_DAYS: i64 = 731;

/// Load every AUD/USD rate of the RBA's table F11.1 CSV
/// ([`fx::parse_rba_f11`]), overwriting the dates already there. A file that
/// doesn't parse writes nothing. Owner only.
pub async fn import(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    csv: &str,
) -> Result<FxImport> {
    who.require_instance_owner(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    if csv.len() > fx::MAX_CSV_BYTES {
        return Err(anyhow!(
            "csv is too large ({} bytes; at most {})",
            csv.len(),
            fx::MAX_CSV_BYTES
        ));
    }
    let parsed = fx::parse_rba_f11(csv).map_err(|e| anyhow!(e))?;
    if parsed.rates.len() > fx::MAX_RATES {
        return Err(anyhow!(
            "csv has {} rates; at most {} per import",
            parsed.rates.len(),
            fx::MAX_RATES
        ));
    }
    if parsed.rates.is_empty() {
        return Err(anyhow!("csv contains no AUD/USD rates"));
    }
    let imported = app
        .db()
        .put_household_fx_rates(
            &instance.id,
            fx::PAIR_AUDUSD,
            fx::SOURCE_RBA_F11,
            &parsed.rates,
        )
        .await?;
    let first_date = parsed.rates.iter().map(|r| r.date.as_str()).min();
    let last_date = parsed.rates.iter().map(|r| r.date.as_str()).max();
    Ok(FxImport {
        pair: fx::PAIR_AUDUSD.to_string(),
        imported,
        skipped: parsed.skipped,
        first_date: first_date.map(str::to_string),
        last_date: last_date.map(str::to_string),
    })
}

/// The nearest rate on or before `date`; it says its own date.
pub async fn rate_on_or_before(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    date: &str,
    pair: &str,
) -> Result<Option<db::FxRate>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let pair = fx::validate_pair(pair).map_err(|e| anyhow!(e))?;
    let date = finance::validate_item_date(date).map_err(|e| anyhow!(e))?;
    Ok(app
        .db()
        .get_household_fx_rate_on_or_before(&instance.id, pair, &date)
        .await?)
}

/// The rates dated `from..=to` (at most two years), oldest first.
pub async fn rates_in_range(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    from: &str,
    to: &str,
    pair: &str,
) -> Result<Vec<db::FxRate>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let pair = fx::validate_pair(pair).map_err(|e| anyhow!(e))?;
    let from = finance::validate_item_date(from).map_err(|e| anyhow!(e))?;
    let to = finance::validate_item_date(to).map_err(|e| anyhow!(e))?;
    let days = finance::report::days_between(&from, &to);
    if days < 0 {
        return Err(anyhow!("from must be on or before to"));
    }
    if days > MAX_FX_RANGE_DAYS {
        return Err(anyhow!("A range can cover at most two years"));
    }
    Ok(app
        .db()
        .list_household_fx_rates(&instance.id, pair, &from, &to)
        .await?)
}
