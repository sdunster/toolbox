//! GraphQL types for provisional household transactions (see CLAUDE.md's
//! "Provisional transactions" entry), and their conversions from and to
//! `household::service::provisional`, which holds the operations.

use async_graphql::{ID, InputObject, SimpleObject};

use crate::household::service::provisional;

use super::household::{HouseholdEnrichmentField, HouseholdTransaction, into_all};

/// A purchase entered from its receipt.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdProvisionalInput {
    /// The account it was paid from — where its bank transaction is
    /// expected to turn up. Leave it out when that isn't known: candidates
    /// are then looked for in every account, and matching it to its bank
    /// transaction settles the account.
    pub account_id: Option<ID>,
    /// `YYYY-MM-DD`, the day of the purchase.
    pub date: String,
    /// Signed from the account's side: a purchase is negative, a refund
    /// positive.
    pub amount_cents: i64,
    /// Defaults to the account's currency; required without `accountId`.
    pub currency: Option<String>,
    /// What it was, in a few words — usually the merchant as the receipt
    /// names it (at most 200 characters).
    pub description: String,
    /// What it was entered from (an email's Message-ID, a receipt or order
    /// number; at most 300 characters). Entering the same one again
    /// returns the transaction already there.
    pub source_ref: Option<String>,
}

impl From<HouseholdProvisionalInput> for provisional::ProvisionalInput {
    fn from(i: HouseholdProvisionalInput) -> Self {
        Self {
            account_id: i.account_id.map(|a| a.0),
            date: i.date,
            amount_cents: i.amount_cents,
            currency: i.currency,
            description: i.description,
            source_ref: i.source_ref,
        }
    }
}

/// What `updateHouseholdProvisionalTransaction` corrects: only what is
/// passed changes. The `sourceRef` can't — it is the idempotency key the
/// row was entered under.
#[derive(InputObject, Clone, Debug)]
pub struct HouseholdProvisionalUpdateInput {
    /// Move it to another account. An account can't be taken off.
    pub account_id: Option<ID>,
    /// `YYYY-MM-DD`.
    pub date: Option<String>,
    /// Signed from the account's side: a purchase is negative.
    pub amount_cents: Option<i64>,
    /// ISO code. Never defaulted: an edit that names none keeps the
    /// row's own, even when the account changes.
    pub currency: Option<String>,
    pub description: Option<String>,
}

impl From<HouseholdProvisionalUpdateInput> for provisional::ProvisionalUpdate {
    fn from(i: HouseholdProvisionalUpdateInput) -> Self {
        Self {
            account_id: i.account_id.map(|a| a.0),
            date: i.date,
            amount_cents: i.amount_cents,
            currency: i.currency,
            description: i.description,
        }
    }
}

/// `createHouseholdProvisionalTransaction`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalCreateResult {
    /// The provisional transaction — new, or the one already entered from
    /// the same `sourceRef`. `null` when nothing was created because
    /// `candidates` were found.
    pub transaction: Option<HouseholdTransaction>,
    pub created: bool,
    /// The same `sourceRef` was entered before; `transaction` is that one
    /// (which may since have been matched or voided).
    pub already_exists: bool,
    /// Imported transactions that could already be this purchase (the
    /// same amount, within a week). When there are any and `createAnyway`
    /// wasn't passed, nothing is created: attach the receipt to the right
    /// one instead.
    pub candidates: Vec<HouseholdTransaction>,
}

impl From<provisional::Created> for HouseholdProvisionalCreateResult {
    fn from(c: provisional::Created) -> Self {
        Self {
            transaction: c.transaction.map(Into::into),
            created: c.created,
            already_exists: c.already_exists,
            candidates: into_all(c.candidates),
        }
    }
}

/// An open provisional transaction and where it stands.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalItem {
    pub transaction: HouseholdTransaction,
    /// Its account's imports have gone a week or more past it and it is
    /// still unmatched: its bank transaction is probably there under
    /// another amount or date (and counted twice), or it never reached
    /// the account. Without an account: every open account in its currency
    /// has been imported that far.
    pub stale: bool,
    /// Imported transactions that could be its bank side — the same
    /// amount, within a week — closest first.
    pub candidates: Vec<HouseholdTransaction>,
}

impl From<provisional::Waiting> for HouseholdProvisionalItem {
    fn from(w: provisional::Waiting) -> Self {
        Self {
            transaction: w.transaction.into(),
            stale: w.stale,
            candidates: into_all(w.candidates),
        }
    }
}

/// A provisional transaction and the imported one it could be matched to.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalSuggestion {
    pub provisional: HouseholdTransaction,
    pub transaction: HouseholdTransaction,
    pub days_apart: i32,
}

impl From<provisional::Suggestion> for HouseholdProvisionalSuggestion {
    fn from(s: provisional::Suggestion) -> Self {
        Self {
            provisional: s.provisional.into(),
            transaction: s.transaction.into(),
            days_apart: s.days_apart as i32,
        }
    }
}

/// `matchHouseholdProvisionalTransaction`/`unmatch…`'s result.
#[derive(SimpleObject, Clone, Debug)]
pub struct HouseholdProvisionalMatchResult {
    /// The imported transaction, as it is now.
    pub transaction: HouseholdTransaction,
    /// The provisional one, as it is now.
    pub provisional: HouseholdTransaction,
    /// `false` when they were already matched (or unmatched): nothing was
    /// written.
    pub changed: bool,
    /// Fields the imported transaction took from the provisional one (on
    /// an unmatch: fields put back as they were).
    pub taken: Vec<HouseholdEnrichmentField>,
    /// Fields the provisional one had that the imported one kept its own
    /// value for, because a person set or confirmed it.
    pub kept: Vec<HouseholdEnrichmentField>,
    /// The amounts differ, so the split was scaled to the imported amount.
    pub splits_scaled: bool,
    /// The split couldn't be scaled (a part would round to nothing) and
    /// was left behind.
    pub splits_dropped: bool,
    /// Receipts that changed hands.
    pub receipts_moved: i32,
}

impl From<provisional::Matched> for HouseholdProvisionalMatchResult {
    fn from(m: provisional::Matched) -> Self {
        Self {
            transaction: m.transaction.into(),
            provisional: m.provisional.into(),
            changed: m.changed,
            taken: into_all(m.taken),
            kept: into_all(m.kept),
            splits_scaled: m.splits_scaled,
            splits_dropped: m.splits_dropped,
            receipts_moved: m.receipts_moved as i32,
        }
    }
}
