//! Statement imports: batches, raw rows, the identity keys that make an import
//! repeatable, conflicts, and the balances recorded to check them against.

use crate::db::HasID;

/// Where an import batch is: `Importing` from the moment its row is written
/// until every transaction is in, then `Complete`. A batch left `Importing`
/// (a crash, a timeout) is resumed by importing the same file again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportBatchStatus {
    Importing,
    Complete,
}

impl ImportBatchStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Importing => "importing",
            Self::Complete => "complete",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "importing" => Some(Self::Importing),
            "complete" => Some(Self::Complete),
            _ => None,
        }
    }
}

/// Whether an import's balances agree with the transactions either side of
/// it: `Ok`, `Mismatch` (a gap or a duplicate somewhere — see the detail), or
/// `Unchecked` (no balances, or nothing either side to compare with).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconciliationStatus {
    Ok,
    Mismatch,
    Unchecked,
}

impl ReconciliationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Mismatch => "mismatch",
            Self::Unchecked => "unchecked",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ok" => Some(Self::Ok),
            "mismatch" => Some(Self::Mismatch),
            "unchecked" => Some(Self::Unchecked),
            _ => None,
        }
    }
}

/// A row of an export the parser left out, and why (stored on the batch).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportExcludedRow {
    pub line_no: u32,
    pub reason: String,
}

/// A `household_import_batch` row: one bank export, imported into one
/// account. Append-only apart from finishing (`complete_household_import_batch`).
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdImportBatch {
    pub id: String,
    pub instance_id: String,
    pub account_id: String,
    pub filename: String,
    /// Hex sha256 of the file's bytes — the same file twice is one batch.
    pub file_sha256: String,
    /// Where the file's exact bytes are kept (the mail bucket), forever.
    pub s3_key: String,
    pub parser: String,
    pub parser_version: u32,
    /// The file's header row, verbatim (a JSON string attribute).
    pub header: Vec<String>,
    /// `YYYY-MM-DD`: the days this file is authoritative for.
    pub range_start: String,
    pub range_end: String,
    pub status: ImportBatchStatus,
    /// Data rows in the file (excluded ones included).
    pub row_count: u32,
    pub excluded: Vec<ImportExcludedRow>,
    pub opening_balance_cents: Option<i64>,
    pub closing_balance_cents: Option<i64>,
    pub uploaded_by_user_id: Option<String>,
    pub created_at: u64,
    /// Set by `complete_household_import_batch`.
    pub result: Option<ImportBatchResult>,
}

/// What finishing an import records on its batch.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportBatchResult {
    /// Transactions this import wrote.
    pub inserted_count: u32,
    /// Transactions that were already there (an overlapping file, or an
    /// interrupted import resumed).
    pub existing_count: u32,
    /// Conflicts this import raised (`household_conflict`).
    pub conflict_count: u32,
    pub reconciliation: ReconciliationStatus,
    pub reconciliation_detail: Option<String>,
    pub completed_at: u64,
}

impl HasID for HouseholdImportBatch {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A `household_raw_row`: one data row of an imported file, verbatim.
/// `id = {batch_id}#{line_no:06}`; never edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdRawRow {
    pub batch_id: String,
    pub line_no: u32,
    pub cells: Vec<String>,
}

impl HouseholdRawRow {
    pub fn id_for(batch_id: &str, line_no: u32) -> String {
        format!("{batch_id}#{line_no:06}")
    }
}

/// A `household_import_key` row: a uniqueness reservation — either a file
/// (`{account_id}#file#{sha256}` → `batch_id`) or a transaction identity
/// (`{account_id}#fp#{fingerprint}#{occurrence}` → `txn_id`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdImportKey {
    pub id: String,
    pub batch_id: Option<String>,
    pub txn_id: Option<String>,
}

impl HasID for HouseholdImportKey {
    fn id(&self) -> &str {
        &self.id
    }
}

/// What a `household_conflict` is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    /// Transactions stored for a day this file covers aren't in it.
    MissingInExport,
    /// A day's stored transactions and the file's differ both ways — most
    /// often the bank rewording a description. The file's rows are held.
    Changed,
    /// The file's balances don't line up with the account's other
    /// transactions (see the batch's reconciliation).
    BalanceMismatch,
}

impl ConflictKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingInExport => "missing_in_export",
            Self::Changed => "changed",
            Self::BalanceMismatch => "balance_mismatch",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "missing_in_export" => Some(Self::MissingInExport),
            "changed" => Some(Self::Changed),
            "balance_mismatch" => Some(Self::BalanceMismatch),
            _ => None,
        }
    }
}

/// How a conflict was resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictResolution {
    /// Leave the stored transactions as they are; drop the held rows.
    Ignore,
    /// Insert the held rows beside the stored ones.
    Insert,
    /// Insert the held rows (if any) and supersede the stored ones.
    Supersede,
}

impl ConflictResolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ignore => "ignore",
            Self::Insert => "insert",
            Self::Supersede => "supersede",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ignore" => Some(Self::Ignore),
            "insert" => Some(Self::Insert),
            "supersede" => Some(Self::Supersede),
            _ => None,
        }
    }
}

/// A row of an export held back by a conflict, with everything needed to
/// insert it if the conflict is resolved that way.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HeldRow {
    pub line_no: u32,
    pub posted_date: String,
    pub posted_key: String,
    pub amount_cents: i64,
    pub raw_description: String,
    pub description_norm: String,
    pub balance_after_cents: Option<i64>,
    pub bank_txn_type: Option<String>,
    pub bank_category: Option<String>,
    pub bank_merchant: Option<String>,
    pub fingerprint: String,
    pub occurrence_idx: u32,
}

/// A `household_conflict`: something an import couldn't settle on its own.
/// Nothing is ever deleted to resolve one — at most superseded.
#[derive(Clone, Debug, PartialEq)]
pub struct HouseholdConflict {
    /// `{batch_id}#{posted_date}` or `{batch_id}#balance` — deterministic,
    /// so a resumed import doesn't raise it twice.
    pub id: String,
    pub instance_id: String,
    pub account_id: String,
    pub batch_id: String,
    pub kind: ConflictKind,
    /// The day it's about (absent for a balance mismatch).
    pub posted_date: Option<String>,
    /// Stored transactions the file disagrees with.
    pub existing_txn_ids: Vec<String>,
    /// The file's rows held back.
    pub held: Vec<HeldRow>,
    pub detail: Option<String>,
    pub created_at: u64,
    pub resolution: Option<ConflictResolution>,
    pub resolved_at: Option<u64>,
    pub resolved_by_user_id: Option<String>,
}

impl HasID for HouseholdConflict {
    fn id(&self) -> &str {
        &self.id
    }
}

/// A `household_balance_check`: the closing balance someone read off a
/// statement for one account on one day. Whether it agrees with the
/// transactions is derived on read (`household::balance::evaluate`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HouseholdBalanceCheck {
    /// `{account_id}#{date}` — one per account per day; recording the day
    /// again replaces it.
    pub id: String,
    pub instance_id: String,
    pub account_id: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Signed from the account's perspective (money owed is negative).
    pub balance_cents: i64,
    pub note: Option<String>,
    pub recorded_by_user_id: Option<String>,
    pub created_at: u64,
}

impl HouseholdBalanceCheck {
    pub fn make_id(account_id: &str, date: &str) -> String {
        format!("{account_id}#{date}")
    }
}

impl HasID for HouseholdBalanceCheck {
    fn id(&self) -> &str {
        &self.id
    }
}

/// [`super::HouseholdStore::create_household_import_batch`]'s outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchCreate {
    Created,
    /// The same file was already imported into this account, as this batch.
    Exists(String),
}
