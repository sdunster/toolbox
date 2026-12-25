//! Investments: holdings and the history each is replayed from.

use crate::db::HasID;

/// What one entry in a holding's history did (`household::portfolio` says
/// what each means for the cost base). Amounts are cents of the holding's
/// currency; units are hundred-millionths; unit prices are millionths of
/// the currency's major unit.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HoldingEventDetail {
    Buy {
        units: i64,
        /// Before fees.
        amount_cents: i64,
        fees_cents: i64,
    },
    Sell {
        units: i64,
        /// Before fees.
        amount_cents: i64,
        fees_cents: i64,
        /// The parcels sold; empty means first in, first out.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        parcels: Vec<ParcelPick>,
    },
    /// `old_units` became `new_units` (a consolidation when fewer).
    Split {
        new_units: u32,
        old_units: u32,
        /// The whole holding afterwards, when rounding made it differ.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_after: Option<i64>,
    },
    /// The owners named (all of them when empty) became Australian tax
    /// residents, so are taken to have bought at this price on this day.
    BecameResident {
        unit_price_micros: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        person_ids: Vec<String>,
    },
    /// …stopped being residents: taken to have sold at this price.
    CeasedResident {
        unit_price_micros: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        person_ids: Vec<String>,
    },
    /// Cash paid back out of capital: lowers the cost base.
    ReturnOfCapital { amount_cents: i64 },
    /// A change to the cost base with no cash (an AMIT statement), signed.
    CostBaseAdjustment { amount_cents: i64 },
    Dividend {
        /// Before any tax withheld, franking credits not included.
        amount_cents: i64,
        franked_cents: i64,
        franking_credit_cents: i64,
        tax_withheld_cents: i64,
    },
}

/// Units of one parcel — named by the buy that made it — in a sale.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParcelPick {
    pub buy_event_id: String,
    pub units: i64,
}

/// One entry in a [`HouseholdHolding`]'s history.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HoldingEvent {
    pub id: String,
    /// `YYYY-MM-DD`: for a trade, the contract date.
    pub date: String,
    #[serde(flatten)]
    pub detail: HoldingEventDetail,
    /// Units of the holding's currency per 1 AUD, in millionths, when given;
    /// otherwise the household's loaded rate for the day is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_user_id: Option<String>,
    pub created_at: u64,
}

/// A holding's latest known price.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldingPrice {
    pub date: String,
    pub unit_price_micros: i64,
}

/// The editable fields of a [`HouseholdHolding`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdHoldingFields {
    /// Uppercase, e.g. `VAS.AX`.
    pub symbol: String,
    pub name: String,
    pub currency: String,
    /// One person, or several who own it jointly in equal shares.
    pub owner_person_ids: Vec<String>,
    /// The household account (a brokerage) it is held in, if recorded.
    pub account_id: Option<String>,
    pub notes: Option<String>,
}

/// A `household_holding` row: one security held by one person or jointly,
/// with its whole history. Units, cost base and gains are never stored —
/// `household::portfolio` derives them from `events` on every read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdHolding {
    pub id: String,
    pub instance_id: String,
    pub fields: HouseholdHoldingFields,
    /// Stored as one JSON string attribute, absent when empty.
    pub events: Vec<HoldingEvent>,
    pub price: Option<HoldingPrice>,
    /// Bumped by every write, which is conditioned on it.
    pub version: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

impl HasID for HouseholdHolding {
    fn id(&self) -> &str {
        &self.id
    }
}
