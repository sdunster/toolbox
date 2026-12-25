//! Receipts, what they say, and their lines.

use crate::db::HasID;

/// Most receipts one household transaction may carry (removed ones aside).
pub const MAX_HOUSEHOLD_RECEIPTS: usize = 10;
/// Most lines a receipt's item list may have.
pub const MAX_HOUSEHOLD_RECEIPT_ITEMS: usize = 200;

/// A `household_receipt`: the evidence for one household transaction — a
/// file (a photo, a PDF, an emailed receipt) under
/// `household-receipts/{instance_id}/…` in the mail bucket, what it says
/// (`details`), or both. Attached to an imported transaction and a
/// provisional one alike; never deleted (`removed_at` detaches it, and the
/// file stays). See CLAUDE.md's "Receipts" entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdReceipt {
    pub id: String,
    pub instance_id: String,
    /// The transaction it is evidence for — the `txn_id-index` hash key.
    pub txn_id: String,
    pub file: Option<ReceiptFile>,
    pub details: ReceiptDetails,
    /// How many lines its item list has (`household_receipt_item` rows
    /// `{id}#001`…); 0 when none were recorded.
    pub item_count: u32,
    pub created_at: u64,
    pub updated_at: u64,
    pub created_by_user_id: Option<String>,
    /// Set once it was taken off its transaction: kept, but left out of
    /// every listing and search.
    pub removed_at: Option<u64>,
    /// The provisional transaction it arrived on, once that was matched to
    /// its bank transaction and the receipt moved across — where it goes
    /// back to if the match is undone.
    pub origin_txn_id: Option<String>,
}

impl HasID for HouseholdReceipt {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A receipt's stored file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptFile {
    pub s3_key: String,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
}

/// What a receipt says, as whoever read it wrote it down. Every part is
/// optional; an absent one is an absent attribute.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiptDetails {
    /// The receipt transcribed, so a later reader rarely needs the file.
    pub text: Option<String>,
    pub merchant_name: Option<String>,
    /// `YYYY-MM-DD`, the day of the purchase as the receipt has it.
    pub purchased_on: Option<String>,
    /// The receipt's total as printed — a magnitude, positive for a
    /// purchase and a refund alike. Its item list adds up to it exactly.
    pub total_cents: Option<i64>,
    /// ISO code of the receipt's own currency.
    pub currency: Option<String>,
}

/// What one line of a receipt is. Only `Product` lines are what was
/// bought; the rest (tax added on top, a tip, a discount…) are shared out
/// over the products when a transaction is split by its items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReceiptLineKind {
    Product,
    Discount,
    Tax,
    Tip,
    Surcharge,
    Shipping,
    Rounding,
    Other,
}

impl ReceiptLineKind {
    pub const ALL: [Self; 8] = [
        Self::Product,
        Self::Discount,
        Self::Tax,
        Self::Tip,
        Self::Surcharge,
        Self::Shipping,
        Self::Rounding,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Product => "product",
            Self::Discount => "discount",
            Self::Tax => "tax",
            Self::Tip => "tip",
            Self::Surcharge => "surcharge",
            Self::Shipping => "shipping",
            Self::Rounding => "rounding",
            Self::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// A `household_receipt_item`: one line of a receipt's item list. The list
/// is replaced whole (`set_household_receipt_items`) and adds up to the
/// receipt's total. Evidence, not spending: a report reads a transaction's
/// split, never its items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdReceiptItem {
    /// `{receipt_id}#{line:03}`.
    pub id: String,
    pub instance_id: String,
    pub receipt_id: String,
    /// 1-based, in the receipt's order.
    pub line: u32,
    /// `YYYY-MM-DD`: the receipt's purchase date, else its transaction's.
    pub date: String,
    pub kind: ReceiptLineKind,
    pub name: String,
    /// `name` normalised like a transaction's description — what a search
    /// matches against.
    pub name_norm: String,
    /// Hundredths (`150` is 1.5), like a billable item's.
    pub quantity_hundredths: Option<i64>,
    pub unit: Option<String>,
    pub unit_price_cents: Option<i64>,
    /// The line's amount as printed: positive for something charged,
    /// negative for a discount.
    pub amount_cents: i64,
}

impl HouseholdReceiptItem {
    pub fn id_for(receipt_id: &str, line: u32) -> String {
        format!("{receipt_id}#{line:03}")
    }

    /// The `instance_id-date_key-index` sort key.
    pub fn date_key(&self) -> String {
        format!("{}#{}", self.date, self.id)
    }
}

impl HasID for HouseholdReceiptItem {
    fn id(&self) -> &str {
        &self.id
    }
}
