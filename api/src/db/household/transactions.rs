//! Transactions, imported or provisional, and the writes that match, unmatch and
//! correct a provisional one.

use crate::db::{HasID, HouseholdEnrichmentEvent, TxnEnrichment, TxnEnrichmentWrite};

/// A `household_txn`: one canonical (deduplicated) transaction. The fields
/// here are facts from the bank's export and are never edited; enrichment
/// (category, merchant, links…) will live beside them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdTxn {
    pub id: String,
    pub instance_id: String,
    /// Always set on an imported transaction. On a provisional one, the
    /// account it is expected to be paid from — `None` when whoever entered
    /// it didn't know which; matching it to its bank side settles that.
    pub account_id: Option<String>,
    /// `YYYY-MM-DD`.
    pub posted_date: String,
    /// `{posted_date}#{seq:04}` — the sort key of both listing GSIs; `seq`
    /// orders a day's transactions as they happened.
    pub posted_key: String,
    /// Signed, from the account's perspective, in `currency`.
    pub amount_cents: i64,
    pub currency: String,
    pub raw_description: String,
    pub description_norm: String,
    pub balance_after_cents: Option<i64>,
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub bank_merchant: Option<String>,
    pub fingerprint: String,
    pub fingerprint_version: u32,
    pub occurrence_idx: u32,
    /// The import that first wrote it, and its line in that file.
    pub batch_id: String,
    pub line_no: u32,
    pub created_at: u64,
    /// Set when a conflict's resolution replaced or removed it: kept, but
    /// left out of every listing and comparison.
    pub superseded_at: Option<u64>,
    /// The conflict that did.
    pub superseded_by: Option<String>,
    /// Set on a transaction a person or an AI client entered from a receipt
    /// rather than a bank's export supplying it — see [`ManualTxn`]. `None`
    /// for an imported one.
    pub manual: Option<ManualTxn>,
    /// On an imported transaction: the provisional one that was matched to
    /// it, whose enrichment and receipts it took over.
    pub matched: Option<ProvisionalMatch>,
    /// What the transaction means — the only part of the row that changes
    /// after import (`update_household_txn_enrichment`).
    pub enrichment: TxnEnrichment,
    /// Bumped by every enrichment write; `0` (absent) until the first.
    pub enrichment_version: u32,
}

impl HouseholdTxn {
    /// The `household_import_key` row reserving this transaction's identity:
    /// its fingerprint in its account for an imported one; for a manual one
    /// the source it was entered from (so the same email or photo read
    /// twice is one transaction), else just its own id.
    pub fn key_id(&self) -> String {
        match &self.manual {
            Some(m) => ManualTxn::key_id(&self.instance_id, m.source_ref.as_deref(), &self.id),
            None => format!(
                "{}#fp#{}#{}",
                self.account_id.as_deref().unwrap_or_default(),
                self.fingerprint,
                self.occurrence_idx
            ),
        }
    }

    /// Entered by hand and still waiting for its bank transaction: counted
    /// as spending like any other until it is matched or voided.
    pub fn is_provisional(&self) -> bool {
        self.manual.is_some() && self.superseded_at.is_none()
    }
}

/// What a manually entered ("provisional") household transaction carries
/// beside the fields every transaction has. It is a row of `household_txn`
/// like an imported one, so enrichment, splits, spreads and reports treat
/// it the same — but it is **not a fact from a bank**: it has no
/// fingerprint, batch or balance, and it is stored under
/// `expected_account_id` (absent when no account was given) rather than
/// `account_id`, which keeps it out of
/// `account_id-posted_key-index` and so out of everything that reasons
/// about what a bank said (overlap, reconciliation, balance checks). While
/// open it carries `provisional_key`, the sparse
/// `instance_id-provisional_key-index` sort key. See CLAUDE.md's
/// "Provisional transactions" entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManualTxn {
    /// What it was entered from — an email's Message-ID, a receipt number —
    /// as the caller gave it. Entering the same one again finds this row.
    pub source_ref: Option<String>,
    pub created_by_user_id: Option<String>,
    /// The imported transaction that took its place (`superseded_at` is set
    /// with it).
    pub matched_txn_id: Option<String>,
    /// Set when it was given up on rather than matched (`superseded_at` is
    /// set with it): entered by mistake, or it never reached the account.
    pub voided_at: Option<u64>,
    pub void_reason: Option<String>,
}

impl ManualTxn {
    pub fn key_id(instance_id: &str, source_ref: Option<&str>, txn_id: &str) -> String {
        use sha2::{Digest, Sha256};
        match source_ref {
            Some(r) => format!(
                "{instance_id}#manual#{}",
                &hex::encode(Sha256::digest(r.as_bytes()))[..32]
            ),
            None => format!("{instance_id}#manual#id#{txn_id}"),
        }
    }
}

/// On an imported transaction: the provisional one matched to it
/// (`household::provisional::merge`). Stored as one JSON attribute
/// (`provisional_match`), removed when the match is undone.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProvisionalMatch {
    pub provisional_txn_id: String,
    /// 0–100: how sure whoever matched them was.
    pub confidence: u8,
    pub matched_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_by_user_id: Option<String>,
    /// The imported transaction's enrichment as it was before the match —
    /// what undoing it puts back.
    #[serde(default)]
    pub before: TxnEnrichment,
}

/// One `match_household_provisional` / `unmatch_household_provisional`:
/// everything a match changes, written in one transaction.
#[derive(Clone, Debug)]
pub struct ProvisionalMatchWrite {
    /// The imported transaction's enrichment write and its history row.
    pub bank: TxnEnrichmentWrite,
    /// What to store on it; `None` removes it (an unmatch).
    pub matched: Option<ProvisionalMatch>,
    pub provisional_txn_id: String,
    /// The provisional's own `posted_key`, put back as its
    /// `provisional_key` by an unmatch.
    pub provisional_posted_key: String,
    /// When the provisional was superseded (a match).
    pub at: u64,
    /// Receipts that change hands: to the imported transaction on a match
    /// (every live one of the provisional's), back to the provisional on
    /// an unmatch (those that came from it).
    pub receipt_ids: Vec<String>,
}

/// One `update_household_provisional`: an open provisional transaction's
/// corrected facts, with the history row that records the edit.
#[derive(Clone, Debug)]
pub struct ProvisionalEditWrite {
    /// The row as it should now be: `posted_date`, `posted_key`,
    /// `amount_cents`, `currency`, descriptions and account. Its
    /// enrichment is the one already stored.
    pub txn: HouseholdTxn,
    /// The `enrichment_version` the caller read; the write bumps it and
    /// appends `event` (action [`super::EnrichmentAction::Edit`]).
    pub expected_version: u32,
    pub event: HouseholdEnrichmentEvent,
}

impl HasID for HouseholdTxn {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Which neighbour [`super::HouseholdStore::household_txn_neighbour`] looks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Neighbour {
    /// The latest transaction dated before the date.
    Before,
    /// The earliest transaction dated after the date.
    After,
}
