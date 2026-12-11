//! Importing one bank export into one household account — shared by the
//! `importHouseholdStatement` mutation (monthly files, through MCP) and
//! `cli household import` (the multi-year backfill).
//!
//! The steps, each safe to repeat:
//!
//! 1. **Parse and check, writing nothing**: the parser (`detect` picks it),
//!    the account number the file names against the account's, and the
//!    running balance ([`statement::check_balance_chain`]). Any failure
//!    refuses the file.
//! 2. **Reserve the file**: the batch row and `{account_id}#file#{sha256}` in
//!    one transaction. The same file again finds that batch — finished, it
//!    is reported as already imported; unfinished (a crash, a timeout), the
//!    import resumes under it.
//! 3. **Keep the evidence**: the file's exact bytes in S3 and every data row
//!    verbatim (`household_raw_row`), both by deterministic keys.
//! 4. **Insert what's new**: each transaction's identity is
//!    `(account, fingerprint, occurrence_idx)`, reserved in
//!    `household_import_key` in the same transaction as the row, so an
//!    overlapping file — or a resumed import — skips what's already there and
//!    nothing is inserted twice.
//! 5. **Raise conflicts, reconcile and finish**: anything the import couldn't
//!    settle becomes a `household_conflict` (below); the file's opening and
//!    closing balances are compared with the account's transactions either
//!    side of its range; the batch is marked complete.
//!
//! Occurrence indexes are counted within the file, which is sound because a
//! parser only ever yields whole days (NAB's drops a partly-processed day).
//!
//! **Overlap** ([`classify_overlap`]): on a day an earlier import of the
//! account also covers, the file and the stored transactions are compared by
//! identity. Rows only the file has are new and inserted — unless the day
//! also has stored rows the file lacks, which is what a reworded description
//! looks like: then the file's extra rows are *held* and the day becomes one
//! `changed` conflict. Stored rows alone missing from the file are a
//! `missing_in_export` conflict. Nothing is ever deleted or guessed; a member
//! resolves each conflict (`resolve`: ignore, insert or supersede).

use std::collections::HashMap;

use anyhow::{Result, anyhow, bail};
use sha2::{Digest, Sha256};

use crate::db;
use crate::household::{apple, capital_one, chase, nab, ofx, rules, statement};
use crate::storage;

/// The largest file accepted (the biggest real NAB export is ~200 KB).
pub const MAX_FILE_BYTES: usize = 5 * 1024 * 1024;
/// The most data rows one file may have.
pub const MAX_ROWS: usize = 50_000;
/// Transactions per `TransactWriteItems` (two actions each, ≤ 100).
const INSERT_CHUNK: usize = 25;
/// Keys per `BatchGetItem`.
const LOOKUP_CHUNK: usize = 100;

/// Pick the parser for a file from how it starts and run it.
pub fn parse_any(text: &str) -> Result<statement::ParsedStatement, String> {
    if ofx::detect(text) {
        return match ofx::markup(text).ok().and_then(ofx::org) {
            Some(apple::ORG) => apple::parse(text),
            Some(capital_one::ORG) => capital_one::parse(text),
            Some(chase::OFX_ORG) => Err(chase::ofx_refusal()),
            Some(other) => Err(format!(
                "this OFX file is from {other:?}; only Apple Card and Capital One OFX exports \
                 are supported so far"
            )),
            None => Err("the OFX file doesn't say which institution it is from".into()),
        };
    }
    let first = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    let header = super::fx::split_csv_line(first);
    if nab::detect(&header) {
        return nab::parse(text);
    }
    if chase::detect(&header) {
        return chase::parse(text);
    }
    Err(
        "unrecognised file: only NAB CSV, Chase checking CSV, Apple Card OFX and Capital One OFX \
         transaction exports are supported so far"
            .into(),
    )
}

/// A transaction about to be inserted, before its id is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedTxn {
    pub row_index: usize,
    pub posted_key: String,
    pub fingerprint: String,
    pub occurrence_idx: u32,
    pub description_norm: String,
}

/// Fingerprint every row (oldest first) and give each its `posted_key`.
pub fn plan(account_id: &str, rows: &[statement::ParsedRow]) -> Vec<PlannedTxn> {
    let norms: Vec<String> = rows
        .iter()
        .map(|r| statement::normalize_description(&r.raw_description))
        .collect();
    let fingerprints: Vec<String> = rows
        .iter()
        .zip(&norms)
        .map(|(r, n)| statement::fingerprint(account_id, &r.posted_date, r.amount_cents, n))
        .collect();
    let occurrences = statement::occurrence_indexes(&fingerprints);
    let mut seq_by_day: HashMap<&str, u32> = HashMap::new();
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let seq = seq_by_day.entry(r.posted_date.as_str()).or_insert(0);
            let key = format!("{}#{:04}", r.posted_date, *seq);
            *seq += 1;
            PlannedTxn {
                row_index: i,
                posted_key: key,
                fingerprint: fingerprints[i].clone(),
                occurrence_idx: occurrences[i],
                description_norm: norms[i].clone(),
            }
        })
        .collect()
}

/// Compare a file's balances with the account's transactions either side.
pub fn reconcile(
    chain: Option<statement::BalanceChain>,
    before: Option<&db::HouseholdTxn>,
    after: Option<&db::HouseholdTxn>,
) -> (db::ReconciliationStatus, Option<String>) {
    let Some(chain) = chain else {
        return (
            db::ReconciliationStatus::Unchecked,
            Some("the file has no running balance".into()),
        );
    };
    let mut problems = Vec::new();
    let mut checked = false;
    if let Some(b) = before.and_then(|t| t.balance_after_cents.map(|bal| (t, bal))) {
        checked = true;
        if b.1 != chain.opening_cents {
            problems.push(format!(
                "the file opens at {} but the account stood at {} after {} — something is missing or doubled in between",
                statement::fmt_cents(chain.opening_cents),
                statement::fmt_cents(b.1),
                b.0.posted_date
            ));
        }
    }
    if let Some(a) = after.and_then(|t| t.balance_after_cents.map(|bal| (t, bal))) {
        checked = true;
        let expected_opening = a.1 - a.0.amount_cents;
        if expected_opening != chain.closing_cents {
            problems.push(format!(
                "the file closes at {} but the next transaction ({}) starts from {}",
                statement::fmt_cents(chain.closing_cents),
                a.0.posted_date,
                statement::fmt_cents(expected_opening)
            ));
        }
    }
    if !problems.is_empty() {
        (
            db::ReconciliationStatus::Mismatch,
            Some(problems.join("; ")),
        )
    } else if checked {
        (db::ReconciliationStatus::Ok, None)
    } else {
        (
            db::ReconciliationStatus::Unchecked,
            Some("no earlier or later transactions to compare with".into()),
        )
    }
}

/// One day an overlapping file disagrees with the stored transactions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayConflict {
    pub date: String,
    /// Stored transactions the file doesn't have.
    pub missing_txn_ids: Vec<String>,
    /// The file's rows (indexes into its rows) held back with the conflict.
    pub held_rows: Vec<usize>,
}

/// Compare a file with the stored transactions on every day an earlier
/// import of the account also covers (`covered`: their `(range_start,
/// range_end)`). `existing` is the account's non-superseded transactions in
/// the file's range `[range_start, range_end]`. Returns one conflict per day
/// that has stored rows the file lacks; the file's own extra rows that day
/// are held in it. Extra rows on a day with nothing missing aren't conflicts
/// — they're inserted.
pub fn classify_overlap(
    rows: &[statement::ParsedRow],
    planned: &[PlannedTxn],
    range: (&str, &str),
    covered: &[(String, String)],
    existing: &[db::HouseholdTxn],
) -> Vec<DayConflict> {
    use std::collections::{BTreeMap, HashSet};
    let is_covered = |d: &str| {
        range.0 <= d
            && d <= range.1
            && covered
                .iter()
                .any(|(s, e)| s.as_str() <= d && d <= e.as_str())
    };
    let mut file: BTreeMap<&str, Vec<(&str, u32, usize)>> = BTreeMap::new();
    for p in planned {
        let date = rows[p.row_index].posted_date.as_str();
        if is_covered(date) {
            file.entry(date)
                .or_default()
                .push((&p.fingerprint, p.occurrence_idx, p.row_index));
        }
    }
    let mut stored: BTreeMap<&str, Vec<&db::HouseholdTxn>> = BTreeMap::new();
    for t in existing.iter().filter(|t| t.superseded_at.is_none()) {
        if is_covered(&t.posted_date) {
            stored.entry(t.posted_date.as_str()).or_default().push(t);
        }
    }
    let mut out = Vec::new();
    for (date, txns) in stored {
        let in_file: HashSet<(&str, u32)> = file
            .get(date)
            .map(|v| v.iter().map(|(fp, occ, _)| (*fp, *occ)).collect())
            .unwrap_or_default();
        let in_store: HashSet<(&str, u32)> = txns
            .iter()
            .map(|t| (t.fingerprint.as_str(), t.occurrence_idx))
            .collect();
        let mut missing: Vec<String> = txns
            .iter()
            .filter(|t| !in_file.contains(&(t.fingerprint.as_str(), t.occurrence_idx)))
            .map(|t| t.id.clone())
            .collect();
        if missing.is_empty() {
            continue;
        }
        missing.sort();
        let held_rows = file
            .get(date)
            .map(|v| {
                v.iter()
                    .filter(|(fp, occ, _)| !in_store.contains(&(*fp, *occ)))
                    .map(|(_, _, i)| *i)
                    .collect()
            })
            .unwrap_or_default();
        out.push(DayConflict {
            date: date.to_string(),
            missing_txn_ids: missing,
            held_rows,
        });
    }
    out
}

/// Which resolutions a kind of conflict accepts: a missing row can be kept
/// (`Ignore`) or superseded; a changed day any of the three; a balance
/// mismatch only acknowledged (`Ignore`).
pub fn resolution_allowed(kind: db::ConflictKind, r: db::ConflictResolution) -> bool {
    use db::{ConflictKind as K, ConflictResolution as R};
    matches!(
        (kind, r),
        (K::MissingInExport, R::Ignore | R::Supersede)
            | (K::Changed, _)
            | (K::BalanceMismatch, R::Ignore)
    )
}

/// The transactions resolving `conflict` with `resolution` inserts, built
/// from its held rows.
pub fn held_to_txns(
    conflict: &db::HouseholdConflict,
    resolution: db::ConflictResolution,
    currency: &str,
) -> Vec<db::HouseholdTxn> {
    if resolution == db::ConflictResolution::Ignore {
        return Vec::new();
    }
    let now = crate::clock::now_sec();
    conflict
        .held
        .iter()
        .map(|h| db::HouseholdTxn {
            id: crate::dynamodb::new_id(),
            instance_id: conflict.instance_id.clone(),
            account_id: Some(conflict.account_id.clone()),
            posted_date: h.posted_date.clone(),
            posted_key: h.posted_key.clone(),
            amount_cents: h.amount_cents,
            currency: currency.to_string(),
            raw_description: h.raw_description.clone(),
            description_norm: h.description_norm.clone(),
            balance_after_cents: h.balance_after_cents,
            bank_txn_type: h.bank_txn_type.clone(),
            bank_category: h.bank_category.clone(),
            bank_merchant: h.bank_merchant.clone(),
            fingerprint: h.fingerprint.clone(),
            fingerprint_version: statement::FINGERPRINT_VERSION,
            occurrence_idx: h.occurrence_idx,
            batch_id: conflict.batch_id.clone(),
            line_no: h.line_no,
            created_at: now,
            superseded_at: None,
            superseded_by: None,
            manual: None,
            matched: None,
            enrichment: Default::default(),
            enrichment_version: 0,
        })
        .collect()
}

/// What an import did.
#[derive(Clone, Debug)]
pub struct ImportOutcome {
    pub batch: db::HouseholdImportBatch,
    /// The same file had already been imported (and finished) — nothing done.
    pub already_imported: bool,
}

/// Parsed and checked, not yet written: what `--dry-run` reports.
#[derive(Clone, Debug)]
pub struct CheckedFile {
    pub statement: statement::ParsedStatement,
    pub chain: Option<statement::BalanceChain>,
    pub sha256: String,
    pub range_start: String,
    pub range_end: String,
}

/// Step 1: parse and check a file for `account`, writing nothing.
pub fn check_file(bytes: &[u8], account: &db::HouseholdAccount) -> Result<CheckedFile> {
    if bytes.len() > MAX_FILE_BYTES {
        bail!(
            "the file is too large ({} bytes; at most {MAX_FILE_BYTES})",
            bytes.len()
        );
    }
    let text = std::str::from_utf8(bytes).map_err(|_| anyhow!("the file is not UTF-8 text"))?;
    let statement = parse_any(text).map_err(|e| anyhow!(e))?;
    if statement.rows.len() + statement.excluded.len() > MAX_ROWS {
        bail!("the file has more than {MAX_ROWS} rows");
    }
    let institution = match statement.parser {
        nab::PARSER_NAME => nab::INSTITUTION,
        apple::PARSER_NAME => apple::INSTITUTION,
        capital_one::PARSER_NAME => capital_one::INSTITUTION,
        chase::PARSER_NAME => chase::INSTITUTION,
        other => bail!("no institution is known for parser {other}"),
    };
    if account.fields.institution != institution {
        bail!(
            "this is a {institution} export, but {} is a {} account",
            account.fields.name,
            account.fields.institution
        );
    }
    if let (Some(file_no), Some(acct_no)) =
        (&statement.account_number, &account.fields.account_number)
        && file_no != acct_no
    {
        bail!(
            "the file is for account {file_no}, but {} is account {acct_no}",
            account.fields.name
        );
    }
    if let Some(currency) = &statement.currency
        && *currency != account.fields.currency
    {
        bail!(
            "the file's amounts are in {currency}, but {} is a {} account",
            account.fields.name,
            account.fields.currency
        );
    }
    let (Some(first), Some(last)) = (statement.rows.first(), statement.rows.last()) else {
        bail!("the file has no transactions to import");
    };
    let chain = statement::check_balance_chain(&statement.rows).map_err(|e| anyhow!(e))?;
    let range_start = first.posted_date.clone();
    // A parser's cap is never before its last row: it stops short of it.
    let range_end = statement
        .range_end_cap
        .clone()
        .unwrap_or_else(|| last.posted_date.clone());
    Ok(CheckedFile {
        chain,
        sha256: hex::encode(Sha256::digest(bytes)),
        range_start,
        range_end,
        statement,
    })
}

/// Find the account a file is for by the account number it names — for the
/// CLI's backfill, where the account isn't given.
pub fn match_account<'a>(
    file_account_number: Option<&str>,
    accounts: &'a [db::HouseholdAccount],
) -> Result<&'a db::HouseholdAccount> {
    let number = file_account_number
        .ok_or_else(|| anyhow!("the file names no account number; pass the account"))?;
    accounts
        .iter()
        .find(|a| a.fields.account_number.as_deref() == Some(number))
        .ok_or_else(|| anyhow!("no account in this instance has the number {number}"))
}

/// A filename safe to use as the last segment of an S3 key.
fn safe_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    storage::sanitize_download_filename(base)
}

/// Run the whole import (steps 2–5). `account` must already be authorised.
pub async fn import_file<D: db::Handler, S: storage::Handler>(
    db: &D,
    storage: &S,
    account: &db::HouseholdAccount,
    filename: &str,
    bytes: &[u8],
    uploaded_by_user_id: Option<&str>,
) -> Result<ImportOutcome> {
    let checked = check_file(bytes, account)?;
    let st = &checked.statement;
    let planned = plan(&account.id, &st.rows);

    // Days an earlier import of this account already vouches for (not this
    // file's own batch, if resuming): compared before anything is written.
    let covered: Vec<(String, String)> = db
        .list_household_import_batches_by_instance(&account.instance_id)
        .await?
        .into_iter()
        .filter(|b| b.account_id == account.id && b.file_sha256 != checked.sha256)
        .filter(|b| b.range_start <= checked.range_end && checked.range_start <= b.range_end)
        .map(|b| (b.range_start, b.range_end))
        .collect();
    let day_conflicts = if covered.is_empty() {
        Vec::new()
    } else {
        let existing = db
            .list_household_txns_by_account(
                &account.id,
                Some(&checked.range_start),
                Some(&checked.range_end),
            )
            .await?;
        classify_overlap(
            &st.rows,
            &planned,
            (&checked.range_start, &checked.range_end),
            &covered,
            &existing,
        )
    };
    let held: std::collections::HashSet<usize> = day_conflicts
        .iter()
        .flat_map(|c| c.held_rows.iter().copied())
        .collect();
    let filename = safe_filename(filename);
    let new_id = crate::dynamodb::new_id();
    let batch = db::HouseholdImportBatch {
        id: new_id.clone(),
        instance_id: account.instance_id.clone(),
        account_id: account.id.clone(),
        s3_key: format!(
            "household-imports/{}/{}/{}/{}",
            account.instance_id, account.id, new_id, filename
        ),
        filename,
        file_sha256: checked.sha256.clone(),
        parser: st.parser.to_string(),
        parser_version: st.parser_version,
        header: st.header.clone(),
        range_start: checked.range_start.clone(),
        range_end: checked.range_end.clone(),
        status: db::ImportBatchStatus::Importing,
        row_count: (st.rows.len() + st.excluded.len()) as u32,
        excluded: st
            .excluded
            .iter()
            .map(|e| db::ImportExcludedRow {
                line_no: e.line_no as u32,
                reason: e.reason.clone(),
            })
            .collect(),
        opening_balance_cents: checked.chain.map(|c| c.opening_cents),
        closing_balance_cents: checked.chain.map(|c| c.closing_cents),
        uploaded_by_user_id: uploaded_by_user_id.map(str::to_string),
        created_at: crate::clock::now_sec(),
        result: None,
    };
    let batch = match db.create_household_import_batch(&batch).await? {
        db::BatchCreate::Created => batch,
        db::BatchCreate::Exists(existing_id) => {
            let existing = db
                .get_household_import_batches(&[existing_id.as_str()])
                .await?
                .into_iter()
                .next()
                .flatten()
                .ok_or_else(|| anyhow!("import batch {existing_id} is reserved but missing"))?;
            if existing.status == db::ImportBatchStatus::Complete {
                return Ok(ImportOutcome {
                    batch: existing,
                    already_imported: true,
                });
            }
            existing
        }
    };

    storage
        .put_bytes(&batch.s3_key, bytes, "text/csv")
        .await
        .map_err(|e| anyhow!("storing the file: {e}"))?;
    // Every data row, the excluded ones included: the evidence is the file.
    let raw: Vec<db::HouseholdRawRow> = st
        .rows
        .iter()
        .map(|r| (r.line_no, &r.cells))
        .chain(st.excluded.iter().map(|e| (e.line_no, &e.cells)))
        .map(|(line_no, cells)| db::HouseholdRawRow {
            batch_id: batch.id.clone(),
            line_no: line_no as u32,
            cells: cells.clone(),
        })
        .collect();
    db.put_household_raw_rows(&raw).await?;

    // Rules enrich a transaction as it is first written (no history row:
    // nothing changed, it was born that way).
    let mut rules = db
        .list_household_rules_by_instance(&account.instance_id)
        .await?;
    rules::sort(&mut rules);

    let mut inserted = 0u32;
    let mut existing = 0u32;
    let now = crate::clock::now_sec();
    let to_insert: Vec<&PlannedTxn> = planned
        .iter()
        .filter(|p| !held.contains(&p.row_index))
        .collect();
    for chunk in to_insert.chunks(LOOKUP_CHUNK) {
        let key_ids: Vec<String> = chunk
            .iter()
            .map(|p| format!("{}#fp#{}#{}", account.id, p.fingerprint, p.occurrence_idx))
            .collect();
        let found = db.get_household_import_keys(&key_ids).await?;
        let mut fresh: Vec<db::HouseholdTxn> = chunk
            .iter()
            .zip(found)
            .filter_map(|(p, key)| match key {
                Some(_) => {
                    existing += 1;
                    None
                }
                None => {
                    let r = &st.rows[p.row_index];
                    Some(db::HouseholdTxn {
                        id: crate::dynamodb::new_id(),
                        instance_id: account.instance_id.clone(),
                        account_id: Some(account.id.clone()),
                        posted_date: r.posted_date.clone(),
                        posted_key: p.posted_key.clone(),
                        amount_cents: r.amount_cents,
                        currency: account.fields.currency.clone(),
                        raw_description: r.raw_description.clone(),
                        description_norm: p.description_norm.clone(),
                        balance_after_cents: r.balance_after_cents,
                        bank_txn_type: r.bank_txn_type.clone(),
                        bank_category: r.bank_category.clone(),
                        bank_merchant: r.bank_merchant.clone(),
                        fingerprint: p.fingerprint.clone(),
                        fingerprint_version: statement::FINGERPRINT_VERSION,
                        occurrence_idx: p.occurrence_idx,
                        batch_id: batch.id.clone(),
                        line_no: r.line_no as u32,
                        created_at: now,
                        superseded_at: None,
                        superseded_by: None,
                        manual: None,
                        matched: None,
                        enrichment: Default::default(),
                        enrichment_version: 0,
                    })
                }
            })
            .collect();
        rules::enrich_new(&rules, &mut fresh);
        for txns in fresh.chunks(INSERT_CHUNK) {
            if !db.insert_household_txns(txns).await? {
                bail!(
                    "another import of this account wrote some of the same transactions at the \
                     same time — import the file again to finish"
                );
            }
            inserted += txns.len() as u32;
        }
    }

    let before = db
        .household_txn_neighbour(&account.id, &checked.range_start, db::Neighbour::Before)
        .await?;
    let after = db
        .household_txn_neighbour(&account.id, &checked.range_end, db::Neighbour::After)
        .await?;
    let (reconciliation, reconciliation_detail) =
        reconcile(checked.chain, before.as_ref(), after.as_ref());

    let mut conflicts: Vec<db::HouseholdConflict> = day_conflicts
        .iter()
        .map(|c| {
            let held: Vec<db::HeldRow> = c
                .held_rows
                .iter()
                .map(|&i| {
                    let r = &st.rows[i];
                    let p = &planned[i];
                    db::HeldRow {
                        line_no: r.line_no as u32,
                        posted_date: r.posted_date.clone(),
                        posted_key: p.posted_key.clone(),
                        amount_cents: r.amount_cents,
                        raw_description: r.raw_description.clone(),
                        description_norm: p.description_norm.clone(),
                        balance_after_cents: r.balance_after_cents,
                        bank_txn_type: r.bank_txn_type.clone(),
                        bank_category: r.bank_category.clone(),
                        bank_merchant: r.bank_merchant.clone(),
                        fingerprint: p.fingerprint.clone(),
                        occurrence_idx: p.occurrence_idx,
                    }
                })
                .collect();
            let (kind, detail) = if held.is_empty() {
                (
                    db::ConflictKind::MissingInExport,
                    format!(
                        "{} stored transaction(s) on {} aren't in this file",
                        c.missing_txn_ids.len(),
                        c.date
                    ),
                )
            } else {
                (
                    db::ConflictKind::Changed,
                    format!(
                        "on {} this file has {} transaction(s) that weren't stored and lacks {} \
                         that were — often the bank rewording a description",
                        c.date,
                        held.len(),
                        c.missing_txn_ids.len()
                    ),
                )
            };
            db::HouseholdConflict {
                id: format!("{}#{}", batch.id, c.date),
                instance_id: account.instance_id.clone(),
                account_id: account.id.clone(),
                batch_id: batch.id.clone(),
                kind,
                posted_date: Some(c.date.clone()),
                existing_txn_ids: c.missing_txn_ids.clone(),
                held,
                detail: Some(detail),
                created_at: now,
                resolution: None,
                resolved_at: None,
                resolved_by_user_id: None,
            }
        })
        .collect();
    if reconciliation == db::ReconciliationStatus::Mismatch {
        conflicts.push(db::HouseholdConflict {
            id: format!("{}#balance", batch.id),
            instance_id: account.instance_id.clone(),
            account_id: account.id.clone(),
            batch_id: batch.id.clone(),
            kind: db::ConflictKind::BalanceMismatch,
            posted_date: None,
            existing_txn_ids: Vec::new(),
            held: Vec::new(),
            detail: reconciliation_detail.clone(),
            created_at: now,
            resolution: None,
            resolved_at: None,
            resolved_by_user_id: None,
        });
    }
    db.put_household_conflicts(&conflicts).await?;

    let result = db::ImportBatchResult {
        inserted_count: inserted,
        existing_count: existing,
        conflict_count: conflicts.len() as u32,
        reconciliation,
        reconciliation_detail,
        completed_at: crate::clock::now_sec(),
    };
    db.complete_household_import_batch(&batch.id, &result)
        .await?;
    Ok(ImportOutcome {
        batch: db::HouseholdImportBatch {
            status: db::ImportBatchStatus::Complete,
            result: Some(result),
            ..batch
        },
        already_imported: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::household::statement::{BalanceChain, ParsedRow};

    fn row(date: &str, amount: i64, desc: &str) -> ParsedRow {
        ParsedRow {
            line_no: 2,
            cells: vec![],
            posted_date: date.into(),
            amount_cents: amount,
            raw_description: desc.into(),
            balance_after_cents: None,
            bank_txn_type: None,
            bank_category: None,
            bank_merchant: None,
        }
    }

    fn txn(date: &str, amount: i64, bal: i64) -> db::HouseholdTxn {
        db::HouseholdTxn {
            id: "t".into(),
            instance_id: "i".into(),
            account_id: Some("a".into()),
            posted_date: date.into(),
            posted_key: format!("{date}#0000"),
            amount_cents: amount,
            currency: "AUD".into(),
            raw_description: String::new(),
            description_norm: String::new(),
            balance_after_cents: Some(bal),
            bank_txn_type: None,
            bank_category: None,
            bank_merchant: None,
            fingerprint: String::new(),
            fingerprint_version: 1,
            occurrence_idx: 0,
            batch_id: "b".into(),
            line_no: 2,
            created_at: 0,
            superseded_at: None,
            superseded_by: None,
            manual: None,
            matched: None,
            enrichment: Default::default(),
            enrichment_version: 0,
        }
    }

    fn account(institution: &str, currency: &str, number: &str) -> db::HouseholdAccount {
        db::HouseholdAccount {
            id: "a".into(),
            instance_id: "i".into(),
            fields: db::HouseholdAccountFields {
                name: "Card".into(),
                institution: institution.into(),
                account_type: db::HouseholdAccountType::CreditCard,
                currency: currency.into(),
                account_number: Some(number.into()),
                card_endings: vec![],
                holder_person_ids: vec![],
                offsets_account_id: None,
                opened_on: None,
                closed_on: None,
                notes: None,
            },
            created_at: 0,
            updated_at: 0,
        }
    }

    /// A synthetic Apple Card OFX export: two purchases on one day.
    const APPLE_OFX: &str = "OFXHEADER:100\nDATA:OFXSGML\n\n<OFX><SIGNONMSGSRSV1><SONRS>\
<FI><ORG>Apple Card<FID>18940</FI></SONRS></SIGNONMSGSRSV1><CREDITCARDMSGSRSV1><CCSTMTTRNRS>\
<CCSTMTRS><CURDEF>USD<CCACCTFROM><ACCTID>0a1b-2c3d</CCACCTFROM><BANKTRANLIST>\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260302120000[0:GMT]<TRNAMT>-5.00<FITID>f2<NAME>EXAMPLE CAFE</STMTTRN>\
<STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260301120000[0:GMT]<TRNAMT>-4.00<FITID>f1<NAME>EXAMPLE CAFE</STMTTRN>\
</BANKTRANLIST><LEDGERBAL><BALAMT>-9.00<DTASOF>20260302120000[0:GMT]</LEDGERBAL>\
</CCSTMTRS></CCSTMTTRNRS></CREDITCARDMSGSRSV1></OFX>";

    #[test]
    fn an_apple_ofx_file_is_checked_against_its_account() {
        let c = check_file(APPLE_OFX.as_bytes(), &account("apple", "USD", "0a1b2c3d")).unwrap();
        assert_eq!(c.statement.parser, "apple_card_ofx");
        assert_eq!(
            (c.range_start.as_str(), c.range_end.as_str()),
            ("2026-03-01", "2026-03-02")
        );
        // No running balance in the export, so nothing to chain.
        assert_eq!(c.chain, None);
        assert_eq!(
            reconcile(c.chain, None, None).0,
            db::ReconciliationStatus::Unchecked
        );

        for (acct, want) in [
            (account("nab", "USD", "0a1b2c3d"), "apple export"),
            (account("apple", "AUD", "0a1b2c3d"), "amounts are in USD"),
            (account("apple", "USD", "ffff"), "is for account 0a1b2c3d"),
        ] {
            let err = check_file(APPLE_OFX.as_bytes(), &acct)
                .unwrap_err()
                .to_string();
            assert!(err.contains(want), "{err}");
        }
    }

    #[test]
    fn plan_orders_days_and_counts_repeats() {
        let rows = [
            row("2026-01-01", -500, "coffee"),
            row("2026-01-01", -500, "COFFEE "),
            row("2026-01-02", 100, "refund"),
            row("2026-01-01", 7, "late"),
        ];
        let p = plan("acct", &rows);
        let keys: Vec<&str> = p.iter().map(|t| t.posted_key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "2026-01-01#0000",
                "2026-01-01#0001",
                "2026-01-02#0000",
                "2026-01-01#0002"
            ]
        );
        assert_eq!(p[0].fingerprint, p[1].fingerprint);
        assert_eq!(
            p.iter().map(|t| t.occurrence_idx).collect::<Vec<_>>(),
            [0, 1, 0, 0]
        );
    }

    #[test]
    fn overlap_is_classified_per_day() {
        let rows = [
            row("2026-01-01", -500, "coffee"),
            row("2026-01-02", 100, "refund"),
            row("2026-01-02", -9, "new on a matching day"),
            row("2026-01-03", -7, "bus"),
        ];
        let p = plan("acct", &rows);
        let stored = |i: usize, id: &str| db::HouseholdTxn {
            id: id.into(),
            fingerprint: p[i].fingerprint.clone(),
            occurrence_idx: p[i].occurrence_idx,
            ..txn(&rows[i].posted_date, rows[i].amount_cents, 0)
        };
        let covered = [("2025-12-01".to_string(), "2026-01-02".to_string())];
        let range = ("2026-01-01", "2026-01-03");
        // Stored rows all in the file: no conflict (the extra Jan 2 row and
        // uncovered Jan 3 are simply inserted).
        assert!(
            classify_overlap(
                &rows,
                &p,
                range,
                &covered,
                &[stored(0, "a"), stored(1, "b")]
            )
            .is_empty()
        );
        // A reworded Jan 1 row: stored "old" missing, the file's row held.
        let mut old = stored(0, "old");
        old.fingerprint = "different".into();
        let c = classify_overlap(&rows, &p, range, &covered, &[old, stored(1, "b")]);
        assert_eq!(
            c,
            [DayConflict {
                date: "2026-01-01".into(),
                missing_txn_ids: vec!["old".into()],
                held_rows: vec![0],
            }]
        );
        // A stored row the file lacks entirely: missing, nothing held.
        let gone = db::HouseholdTxn {
            id: "gone".into(),
            fingerprint: "x".into(),
            ..txn("2025-12-31", 1, 0)
        };
        let wide = ("2025-12-31", "2026-01-03");
        let c = classify_overlap(
            &rows,
            &p,
            wide,
            &covered,
            &[gone.clone(), stored(0, "a"), stored(1, "b")],
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].date, "2025-12-31");
        assert!(c[0].held_rows.is_empty());
        // A superseded row never counts, and nothing covered means nothing to compare.
        let mut sup = gone;
        sup.superseded_at = Some(1);
        assert!(
            classify_overlap(
                &rows,
                &p,
                wide,
                &covered,
                &[sup, stored(0, "a"), stored(1, "b")]
            )
            .is_empty()
        );
        assert!(classify_overlap(&rows, &p, range, &[], &[stored(0, "a")]).is_empty());
    }

    #[test]
    fn resolutions_by_kind() {
        use db::{ConflictKind as K, ConflictResolution as R};
        assert!(resolution_allowed(K::Changed, R::Insert));
        assert!(resolution_allowed(K::MissingInExport, R::Supersede));
        assert!(!resolution_allowed(K::MissingInExport, R::Insert));
        assert!(resolution_allowed(K::BalanceMismatch, R::Ignore));
        assert!(!resolution_allowed(K::BalanceMismatch, R::Supersede));
    }

    #[test]
    fn reconciliation() {
        let chain = Some(BalanceChain {
            opening_cents: 1000,
            closing_cents: 1500,
        });
        let before_ok = txn("2025-12-31", 10, 1000);
        let after_ok = txn("2026-02-01", -200, 1300);
        assert_eq!(
            reconcile(chain, Some(&before_ok), Some(&after_ok)),
            (db::ReconciliationStatus::Ok, None)
        );
        let (status, detail) = reconcile(chain, Some(&txn("2025-12-31", 10, 900)), None);
        assert_eq!(status, db::ReconciliationStatus::Mismatch);
        assert!(detail.unwrap().contains("opens at 10.00"));
        let (status, detail) = reconcile(chain, None, Some(&txn("2026-02-01", 5, 1600)));
        assert_eq!(status, db::ReconciliationStatus::Mismatch);
        assert!(detail.unwrap().contains("closes at 15.00"));
        assert_eq!(
            reconcile(chain, None, None).0,
            db::ReconciliationStatus::Unchecked
        );
        assert_eq!(
            reconcile(None, Some(&before_ok), None).0,
            db::ReconciliationStatus::Unchecked
        );
    }

    #[test]
    fn filenames_are_made_safe() {
        assert_eq!(safe_filename("../../etc/passwd"), "passwd");
        assert_eq!(safe_filename("C:\\x\\Trans 2026.csv"), "Trans2026.csv");
    }
}
