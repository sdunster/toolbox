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
//! 5. **Reconcile and finish**: compare the file's opening/closing balances
//!    with the account's transactions either side of its range, and mark the
//!    batch complete.
//!
//! Occurrence indexes are counted within the file, which is sound because a
//! parser only ever yields whole days (NAB's drops a partly-processed day).
//! A file may overlap earlier imports, but on every day they share it must
//! hold exactly the transactions already stored ([`check_overlap`]) or it is
//! refused before anything is written — a reworded description would
//! otherwise insert a second copy. (Resolving such a disagreement is future
//! work.)

use std::collections::HashMap;

use anyhow::{Result, anyhow, bail};
use sha2::{Digest, Sha256};

use crate::db;
use crate::household::{nab, statement};
use crate::storage;

/// The largest file accepted (the biggest real NAB export is ~200 KB).
pub const MAX_FILE_BYTES: usize = 5 * 1024 * 1024;
/// The most data rows one file may have.
pub const MAX_ROWS: usize = 50_000;
/// Transactions per `TransactWriteItems` (two actions each, ≤ 100).
const INSERT_CHUNK: usize = 25;
/// Keys per `BatchGetItem`.
const LOOKUP_CHUNK: usize = 100;

/// Pick the parser for a file from its header and run it.
pub fn parse_any(text: &str) -> Result<statement::ParsedStatement, String> {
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
    Err("unrecognised file: only NAB CSV transaction exports are supported so far".into())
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

/// Refuse a file that disagrees with an earlier import about a day both
/// cover: on every such day the file's transactions (by fingerprint, repeats
/// counted) must be exactly the ones already stored. Days no earlier import
/// covers are new and unchecked. `covered` holds the earlier imports'
/// `(range_start, range_end)`; `existing` the account's stored transactions
/// within the file's range.
pub fn check_overlap(
    rows: &[statement::ParsedRow],
    planned: &[PlannedTxn],
    covered: &[(String, String)],
    existing: &[db::HouseholdTxn],
) -> Result<(), String> {
    use std::collections::BTreeMap;
    let is_covered = |d: &str| {
        covered
            .iter()
            .any(|(s, e)| s.as_str() <= d && d <= e.as_str())
    };
    let mut file: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for p in planned {
        let date = rows[p.row_index].posted_date.as_str();
        if is_covered(date) {
            file.entry(date).or_default().push(&p.fingerprint);
        }
    }
    let mut stored: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for t in existing {
        if is_covered(&t.posted_date) {
            stored
                .entry(t.posted_date.as_str())
                .or_default()
                .push(&t.fingerprint);
        }
    }
    let first = rows.first().map_or("", |r| r.posted_date.as_str());
    let last = rows.last().map_or("", |r| r.posted_date.as_str());
    let days: std::collections::BTreeSet<&str> = file
        .keys()
        .chain(stored.keys().filter(|d| first <= **d && **d <= last))
        .copied()
        .collect();
    for day in days {
        let mut a = file.get(day).cloned().unwrap_or_default();
        let mut b = stored.get(day).cloned().unwrap_or_default();
        a.sort_unstable();
        b.sort_unstable();
        if a != b {
            return Err(format!(
                "on {day} the file has {} transaction(s) but an earlier import of this account \
                 recorded {} different ones — the overlap can't be merged automatically yet; \
                 export a range that starts after the last import instead",
                a.len(),
                b.len()
            ));
        }
    }
    Ok(())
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

    // Days an earlier import of this account already vouches for must agree
    // with this file exactly (not this file's own batch, if resuming).
    let covered: Vec<(String, String)> = db
        .list_household_import_batches_by_instance(&account.instance_id)
        .await?
        .into_iter()
        .filter(|b| b.account_id == account.id && b.file_sha256 != checked.sha256)
        .filter(|b| b.range_start <= checked.range_end && checked.range_start <= b.range_end)
        .map(|b| (b.range_start, b.range_end))
        .collect();
    if !covered.is_empty() {
        let existing = db
            .list_household_txns_by_account(
                &account.id,
                Some(&checked.range_start),
                Some(&checked.range_end),
            )
            .await?;
        check_overlap(&st.rows, &planned, &covered, &existing).map_err(|e| anyhow!(e))?;
    }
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

    let mut inserted = 0u32;
    let mut existing = 0u32;
    let now = crate::clock::now_sec();
    for chunk in planned.chunks(LOOKUP_CHUNK) {
        let key_ids: Vec<String> = chunk
            .iter()
            .map(|p| format!("{}#fp#{}#{}", account.id, p.fingerprint, p.occurrence_idx))
            .collect();
        let found = db.get_household_import_keys(&key_ids).await?;
        let fresh: Vec<db::HouseholdTxn> = chunk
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
                        account_id: account.id.clone(),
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
                    })
                }
            })
            .collect();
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
    let result = db::ImportBatchResult {
        inserted_count: inserted,
        existing_count: existing,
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
            account_id: "a".into(),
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
    fn overlap_must_agree_on_shared_days() {
        let rows = [
            row("2026-01-01", -500, "coffee"),
            row("2026-01-02", 100, "refund"),
            row("2026-01-03", -7, "bus"),
        ];
        let p = plan("acct", &rows);
        let stored = |i: usize| db::HouseholdTxn {
            posted_date: rows[i].posted_date.clone(),
            fingerprint: p[i].fingerprint.clone(),
            ..txn(&rows[i].posted_date, rows[i].amount_cents, 0)
        };
        let covered = [("2025-12-01".to_string(), "2026-01-02".to_string())];
        // Same rows on the shared days: fine (Jan 3 is new).
        assert!(check_overlap(&rows, &p, &covered, &[stored(0), stored(1)]).is_ok());
        // A shared day missing a stored row, or with one the file lacks.
        let err = check_overlap(&rows, &p, &covered, &[stored(0)]).unwrap_err();
        assert!(err.starts_with("on 2026-01-02"), "{err}");
        let mut reworded = stored(0);
        reworded.fingerprint = "different".into();
        let err = check_overlap(&rows, &p, &covered, &[reworded, stored(1)]).unwrap_err();
        assert!(err.starts_with("on 2026-01-01"), "{err}");
        // Nothing covered: nothing to compare.
        assert!(check_overlap(&rows, &p, &[], &[]).is_ok());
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
