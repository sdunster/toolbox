//! Historical AUD/USD exchange rates.

/// One historical exchange rate to store (`put_household_fx_rates`'s input).
/// Never an `f64`: the rate is kept as published (`rate`) and as integer
/// millionths (`rate_micros`) — see `household::fx`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FxRateInput {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Quote-currency units per 1 base unit, as published (`"0.6828"`).
    pub rate: String,
    /// `rate` × 1,000,000.
    pub rate_micros: u64,
}

/// A `household_fx_rate` row: one pair's rate on one day of one household
/// instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FxRate {
    pub instance_id: String,
    /// `AUDUSD` — base AUD, quote USD.
    pub pair: String,
    pub date: String,
    pub rate: String,
    pub rate_micros: u64,
    /// Where it came from, e.g. `rba_f11`.
    pub source: String,
    pub imported_at: u64,
}
