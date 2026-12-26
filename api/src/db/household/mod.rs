//! Household: a family's personal finances (see CLAUDE.md's "Household" entry).
//! The row types are split by topic into the sub-modules; there is one store,
//! [`HouseholdStore`].

pub mod enrichment;
pub mod fx;
pub mod holdings;
pub mod imports;
pub mod people;
pub mod receipts;
pub mod transactions;

pub use enrichment::*;
pub use fx::*;
pub use holdings::*;
pub use imports::*;
pub use people::*;
pub use receipts::*;
pub use transactions::*;

use super::Result;
use std::future::Future;

/// Storage for [household](self).
pub trait HouseholdStore: Sync {
    // ── household_person ─────────────────────────────────────────────────
    fn create_household_person(
        &self,
        instance_id: &str,
        fields: &HouseholdPersonFields,
    ) -> impl Future<Output = Result<HouseholdPerson>> + Send;
    fn get_household_people<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdPerson>>>> + Send;
    /// Every person of one instance, via `instance_id-index` — unpaginated:
    /// a family is a handful of rows.
    fn list_household_people_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdPerson>>> + Send;
    /// Full replace plus `archived` (`SET` when `true`, `REMOVE`d when
    /// `false`), conditioned on `attribute_exists(id)`.
    fn update_household_person(
        &self,
        id: &str,
        fields: &HouseholdPersonFields,
        archived: bool,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── household_account ────────────────────────────────────────────────
    fn create_household_account(
        &self,
        instance_id: &str,
        fields: &HouseholdAccountFields,
    ) -> impl Future<Output = Result<HouseholdAccount>> + Send;
    fn get_household_accounts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdAccount>>>> + Send;
    /// Every account of one instance, via `instance_id-index` — unpaginated,
    /// like [`Self::list_household_people_by_instance`].
    fn list_household_accounts_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdAccount>>> + Send;
    /// Full replace, conditioned on `attribute_exists(id)`.
    fn update_household_account(
        &self,
        id: &str,
        fields: &HouseholdAccountFields,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── household imports ────────────────────────────────────────────────
    /// Write a new `Importing` batch and its file reservation
    /// (`{account_id}#file#{sha256}`) in one transaction. `Exists(batch_id)`
    /// when that file was already imported into the account.
    fn create_household_import_batch(
        &self,
        batch: &HouseholdImportBatch,
    ) -> impl Future<Output = Result<BatchCreate>> + Send;
    fn get_household_import_batches<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdImportBatch>>>> + Send;
    /// Every batch of an instance, newest first (`instance_id-created_at-index`).
    fn list_household_import_batches_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdImportBatch>>> + Send;
    /// Mark a batch `Complete` with its result.
    fn complete_household_import_batch(
        &self,
        id: &str,
        result: &ImportBatchResult,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Upsert raw rows (deterministic ids, so a resumed import rewrites the
    /// same rows).
    fn put_household_raw_rows(
        &self,
        rows: &[HouseholdRawRow],
    ) -> impl Future<Output = Result<()>> + Send;
    /// A batch's raw rows in file order (`batch_id-line_no-index`).
    fn list_household_raw_rows(
        &self,
        batch_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdRawRow>>> + Send;
    fn get_household_import_keys<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdImportKey>>>> + Send;
    /// Insert transactions, each with its identity reservation
    /// ([`HouseholdTxn::key_id`]), in one transaction (at most 50). `false`
    /// (nothing written) when any identity is already taken.
    fn insert_household_txns(
        &self,
        txns: &[HouseholdTxn],
    ) -> impl Future<Output = Result<bool>> + Send;
    fn get_household_txns<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdTxn>>>> + Send;
    /// An account's transactions, oldest first, optionally within
    /// `from..=to` (`YYYY-MM-DD`) — `account_id-posted_key-index`. Every
    /// listing includes superseded rows; callers filter.
    fn list_household_txns_by_account(
        &self,
        account_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> impl Future<Output = Result<Vec<HouseholdTxn>>> + Send;
    /// Every account's transactions of an instance, oldest first —
    /// `instance_id-posted_key-index`.
    fn list_household_txns_by_instance(
        &self,
        instance_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> impl Future<Output = Result<Vec<HouseholdTxn>>> + Send;
    /// An instance's transactions with a spread (their own or a split
    /// part's) whose last day is on or after `from` — the sparse
    /// `instance_id-spread_end-index`, eventually consistent. Superseded
    /// rows included; the caller filters, and checks where each starts.
    fn list_household_txns_spread_until(
        &self,
        instance_id: &str,
        from: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdTxn>>> + Send;
    /// An instance's open provisional transactions (entered by hand, not
    /// yet matched or voided), oldest first — the sparse
    /// `instance_id-provisional_key-index`, eventually consistent.
    fn list_household_provisional_txns(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdTxn>>> + Send;
    /// Give up on an open provisional transaction: `superseded_at` and
    /// `voided_at` set, `provisional_key` removed. `false` when it is no
    /// longer open.
    fn void_household_provisional(
        &self,
        id: &str,
        at: u64,
        reason: Option<&str>,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Correct an open provisional transaction's date, amount, currency,
    /// description and account, with a history row, conditioned on its
    /// still being open (`provisional_key`) and on `expected_version`.
    /// `false` when either no longer holds.
    fn update_household_provisional(
        &self,
        write: &ProvisionalEditWrite,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Match a provisional transaction to an imported one, all or nothing:
    /// the imported one's enrichment (conditioned on its version, and on
    /// its not being matched or superseded already) with its history row
    /// and `provisional_match`; the provisional superseded (conditioned on
    /// its still being open); and every receipt moved across. `false` when
    /// any condition fails.
    fn match_household_provisional(
        &self,
        write: &ProvisionalMatchWrite,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Undo that, all or nothing: the imported transaction's enrichment put
    /// back with a history row and `provisional_match` removed, the
    /// provisional open again, its receipts returned. `false` when any
    /// condition fails.
    fn unmatch_household_provisional(
        &self,
        write: &ProvisionalMatchWrite,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// The account's nearest non-superseded transaction strictly before or
    /// after `date`.
    fn household_txn_neighbour(
        &self,
        account_id: &str,
        date: &str,
        which: Neighbour,
    ) -> impl Future<Output = Result<Option<HouseholdTxn>>> + Send;

    /// Write conflicts that don't exist yet (a resumed import's are kept as
    /// they are, resolved or not).
    fn put_household_conflicts(
        &self,
        conflicts: &[HouseholdConflict],
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_household_conflicts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdConflict>>>> + Send;
    /// Every conflict of an instance, newest first.
    fn list_household_conflicts_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdConflict>>> + Send;
    /// Resolve an open conflict in one transaction: mark it resolved
    /// (conditioned on it still being open), insert `insert` with their
    /// identity reservations, and supersede `supersede_ids` (conditioned on
    /// not already being superseded). `false` when any condition fails.
    fn resolve_household_conflict(
        &self,
        id: &str,
        resolution: ConflictResolution,
        resolved_by_user_id: Option<&str>,
        insert: &[HouseholdTxn],
        supersede_ids: &[String],
    ) -> impl Future<Output = Result<bool>> + Send;

    // ── household enrichment ─────────────────────────────────────────────
    /// Replace a transaction's enrichment and append `event` to its history,
    /// in one transaction conditioned on `expected_version` (the
    /// `enrichment_version` the caller read). `false` when it has moved on.
    fn update_household_txn_enrichment(
        &self,
        txn_id: &str,
        expected_version: u32,
        enrichment: &TxnEnrichment,
        event: &HouseholdEnrichmentEvent,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Replace a transaction's enrichment **without a history row**,
    /// conditioned on `expected_version` like the above. For a data
    /// migration that changes how values are stored, not what they are
    /// (`cli household migrate-events`) — never for a change of meaning.
    fn rewrite_household_txn_enrichment(
        &self,
        txn_id: &str,
        expected_version: u32,
        enrichment: &TxnEnrichment,
    ) -> impl Future<Output = Result<bool>> + Send;
    /// The same for several transactions at once, all or nothing — what a
    /// link between two transactions needs. `false` when any has moved on.
    fn update_household_txn_enrichments(
        &self,
        writes: &[TxnEnrichmentWrite],
    ) -> impl Future<Output = Result<bool>> + Send;
    fn list_household_enrichment_events(
        &self,
        txn_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdEnrichmentEvent>>> + Send;
    fn create_household_merchant(
        &self,
        instance_id: &str,
        name: &str,
    ) -> impl Future<Output = Result<HouseholdMerchant>> + Send;
    fn get_household_merchants<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdMerchant>>>> + Send;
    fn list_household_merchants_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdMerchant>>> + Send;
    fn update_household_merchant(
        &self,
        id: &str,
        name: &str,
    ) -> impl Future<Output = Result<()>> + Send;
    fn create_household_rule(
        &self,
        instance_id: &str,
        fields: &HouseholdRuleFields,
    ) -> impl Future<Output = Result<HouseholdRule>> + Send;
    fn get_household_rules<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdRule>>>> + Send;
    /// Every rule of an instance, disabled ones included, in no order.
    fn list_household_rules_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdRule>>> + Send;
    /// Full replace.
    fn update_household_rule(
        &self,
        id: &str,
        fields: &HouseholdRuleFields,
    ) -> impl Future<Output = Result<()>> + Send;

    // ── household_balance_check ──────────────────────────────────────────
    /// Write a balance check, replacing any for the same account and day.
    fn put_household_balance_check(
        &self,
        check: &HouseholdBalanceCheck,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_household_balance_checks<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdBalanceCheck>>>> + Send;
    /// Every balance check of an instance, oldest date first —
    /// `instance_id-date-index`.
    fn list_household_balance_checks_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdBalanceCheck>>> + Send;
    fn delete_household_balance_check(&self, id: &str) -> impl Future<Output = Result<()>> + Send;

    // ── household receipts ───────────────────────────────────────────────
    /// Write a new receipt (refused if the id is taken).
    fn put_household_receipt(
        &self,
        receipt: &HouseholdReceipt,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_household_receipts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdReceipt>>>> + Send;
    /// Every receipt of an instance, in no order — `instance_id-index`
    /// (eventually consistent). Removed ones included; callers filter.
    fn list_household_receipts_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdReceipt>>> + Send;
    /// The `txn_id` of every live (not removed) receipt of an instance, one
    /// entry per receipt, in no order — for marking which transactions
    /// have one. Read through `instance_id-index` (eventually consistent).
    fn list_household_receipt_txn_ids(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<String>>> + Send;
    /// A transaction's receipts, oldest first — `txn_id-index`. Removed
    /// ones included; callers filter.
    fn list_household_receipts_by_txn(
        &self,
        txn_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdReceipt>>> + Send;
    /// Full replace of what a receipt says: an absent part is `REMOVE`d.
    fn update_household_receipt_details(
        &self,
        id: &str,
        details: &ReceiptDetails,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Mark a receipt removed (`removed_at`). The row and its file stay.
    fn remove_household_receipt(
        &self,
        id: &str,
        removed_at: u64,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Write these lines, over the ones with the same ids. For lines a receipt
    /// already has; [`Self::set_household_receipt_items`] is what gives it them.
    fn put_household_receipt_items(
        &self,
        items: &[HouseholdReceiptItem],
    ) -> impl Future<Output = Result<()>> + Send;
    /// Replace a receipt's item list with `items` (lines `1..=n`, in
    /// order) and record their count and `total_cents` on the receipt. Not
    /// one transaction — the keys are deterministic, so a call that failed
    /// part-way is simply repeated: the new lines are put, then lines past
    /// `n` deleted, then the receipt updated.
    fn set_household_receipt_items(
        &self,
        receipt: &HouseholdReceipt,
        items: &[HouseholdReceiptItem],
        total_cents: i64,
    ) -> impl Future<Output = Result<()>> + Send;
    fn get_household_receipt_items<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdReceiptItem>>>> + Send;
    /// An instance's receipt lines dated `from..=to` whose normalised name
    /// contains every one of `tokens` (already normalised; none = every line), oldest first —
    /// `instance_id-date_key-index` with a filter, so it reads the whole
    /// range. Lines of removed receipts included; callers filter.
    fn search_household_receipt_items(
        &self,
        instance_id: &str,
        from: &str,
        to: &str,
        tokens: &[String],
    ) -> impl Future<Output = Result<Vec<HouseholdReceiptItem>>> + Send;

    // ── household_holding ────────────────────────────────────────────────
    /// Write whole rows in one transaction, each conditioned on the stored
    /// `version` being one less than the row's (`version == 1`: a new row).
    /// `Ok(false)`, with nothing written, when any has changed since. At
    /// most 100.
    fn save_household_holdings(
        &self,
        holdings: &[HouseholdHolding],
    ) -> impl Future<Output = Result<bool>> + Send;
    /// Strongly consistent.
    fn get_household_holdings<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> impl Future<Output = Result<Vec<Option<HouseholdHolding>>>> + Send;
    fn list_household_holdings_by_instance(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<Vec<HouseholdHolding>>> + Send;
    /// Delete a holding, conditioned on `version`. `Ok(false)` if it changed.
    fn delete_household_holding(
        &self,
        id: &str,
        version: u64,
    ) -> impl Future<Output = Result<bool>> + Send;

    // ── household_fx_rate ────────────────────────────────────────────────
    /// Upsert daily rates for `pair`, keyed `{instance_id}#{pair}#{date}`, so
    /// re-importing a rate overwrites it (idempotent). `BatchWriteItem`, 25
    /// per request, retrying unprocessed items. Returns how many were written.
    fn put_household_fx_rates(
        &self,
        instance_id: &str,
        pair: &str,
        source: &str,
        rates: &[FxRateInput],
    ) -> impl Future<Output = Result<usize>> + Send;
    /// The latest rate dated on or before `date` (weekends and holidays have
    /// none), via `series-date-index`.
    fn get_household_fx_rate_on_or_before(
        &self,
        instance_id: &str,
        pair: &str,
        date: &str,
    ) -> impl Future<Output = Result<Option<FxRate>>> + Send;
    /// Rates dated `from..=to` (inclusive), ascending.
    fn list_household_fx_rates(
        &self,
        instance_id: &str,
        pair: &str,
        from: &str,
        to: &str,
    ) -> impl Future<Output = Result<Vec<FxRate>>> + Send;

    // ── household_event ───────────────────────────────────────────────────

    /// Replace a household instance's events (JSON; `REMOVE`d when empty),
    /// conditioned on the stored list still being `previous` — the
    /// [`super::FinanceStore::set_brands`] pattern, behind `createHouseholdEvent`/
    /// `updateHouseholdEvent`. `Ok(false)` when the instance is gone or the
    /// list changed since it was read.
    fn set_household_events(
        &self,
        instance_id: &str,
        previous: &[HouseholdEvent],
        events: &[HouseholdEvent],
    ) -> impl Future<Output = Result<bool>> + Send;
}
