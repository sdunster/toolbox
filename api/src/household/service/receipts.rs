//! Receipts: the evidence for a transaction, the lines on them, and splitting
//! a transaction by those lines.
//!
//! Nothing here is deleted: a receipt taken off its transaction keeps its row
//! and its file. A receipt that's missing, removed or another instance's is
//! `NOT_FOUND`.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, anyhow};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use futures_util::stream::{self, StreamExt as _, TryStreamExt as _};

use super::enrichment::{Enriched, EnrichmentInput};
use super::links::{self, SplitInput};
use super::{household_instance, instance_txn, one};
use crate::access::{Actor, Writer};
use crate::app::{HasDb, HasStorage};
use crate::db;
use crate::db::prelude::*;
use crate::error::ApiError;
use crate::finance;
use crate::household::receipt;
use crate::storage::Handler as _;

/// A receipt and the lines recorded for it, in order.
#[derive(Clone, Debug)]
pub struct Receipt {
    pub receipt: db::HouseholdReceipt,
    pub items: Vec<db::HouseholdReceiptItem>,
}

/// What a receipt says, as a caller gives it: whole, so a part left out or
/// blank is removed.
#[derive(Clone, Debug, Default)]
pub struct DetailsInput {
    /// The receipt transcribed.
    pub text: Option<String>,
    pub merchant_name: Option<String>,
    pub purchased_on: Option<String>,
    /// As printed, more than zero.
    pub total_cents: Option<i64>,
    pub currency: Option<String>,
}

/// One line of a receipt as a caller gives it.
#[derive(Clone, Debug)]
pub struct ItemInput {
    pub kind: db::ReceiptLineKind,
    pub name: String,
    /// A decimal with at most two places (`"1.5"`).
    pub quantity: Option<String>,
    pub unit: Option<String>,
    pub unit_price_cents: Option<i64>,
    /// As printed: negative for a discount.
    pub amount_cents: i64,
}

/// Where to upload a receipt's file, and the key to [`attach`] it by.
#[derive(Clone, Debug)]
pub struct ReceiptUpload {
    pub key: String,
    pub upload_url: String,
}

/// A receipt's stored file and short-lived links to it.
#[derive(Clone, Debug)]
pub struct StoredFile {
    pub file: db::ReceiptFile,
    /// Downloads it.
    pub url: String,
    /// Shows it in a browser tab: a PDF or an image only.
    pub view_url: Option<String>,
    /// The bytes, when they were asked for and are few enough to send.
    pub content: Option<Vec<u8>>,
}

/// A receipt line a search found, with where it is.
#[derive(Clone, Debug)]
pub struct ItemMatch {
    pub receipt_id: String,
    pub txn_id: String,
    pub merchant_name: Option<String>,
    pub item: db::HouseholdReceiptItem,
}

/// The first of the lines found, and how many there are in all.
#[derive(Clone, Debug)]
pub struct ItemMatches {
    /// Newest first.
    pub items: Vec<ItemMatch>,
    pub total: usize,
}

/// A group of a receipt's lines that become one part of a split.
#[derive(Clone, Debug)]
pub struct ItemGroup {
    /// Line numbers, from 1.
    pub lines: Vec<i32>,
    pub note: Option<String>,
    /// What differs from the transaction's own values.
    pub values: EnrichmentInput,
}

/// What [`split_by_items`] did.
#[derive(Clone, Debug)]
pub struct ItemSplit {
    pub result: Enriched,
    /// What the receipt's lines add up to.
    pub receipt_total_cents: i64,
    /// That isn't the transaction's amount, so every part was scaled to it.
    pub scaled: bool,
}

const MAX_RECEIPT_TXNS: usize = 100;
/// How many transactions' receipts [`list`] reads at a time.
const CONCURRENT_READS: usize = 10;
const MAX_ITEM_RANGE_DAYS: i64 = 731;
const DEFAULT_ITEM_LIMIT: i32 = 50;
const MAX_ITEM_LIMIT: i32 = 200;

/// The receipts of these transactions (at most 100), oldest first within each,
/// with their items. A transaction of another instance simply has none.
pub async fn list(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    txn_ids: &[String],
) -> Result<Vec<Receipt>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    if txn_ids.len() > MAX_RECEIPT_TXNS {
        return Err(anyhow!("At most {MAX_RECEIPT_TXNS} transactions at a time"));
    }
    let mut reads = Vec::with_capacity(txn_ids.len());
    for txn_id in txn_ids {
        reads.push(of_txn(app, &instance, txn_id));
    }
    let of_each: Vec<Vec<Receipt>> = stream::iter(reads)
        .buffered(CONCURRENT_READS)
        .try_collect()
        .await?;
    Ok(of_each.into_iter().flatten().collect())
}

/// One transaction's receipts with their items, oldest first.
async fn of_txn(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    txn_id: &str,
) -> Result<Vec<Receipt>> {
    let mut out = Vec::new();
    for r in app.db().list_household_receipts_by_txn(txn_id).await? {
        if r.instance_id == instance.id && r.removed_at.is_none() {
            out.push(with_items(app, r).await?);
        }
    }
    Ok(out)
}

/// Every transaction of the instance that has a receipt, with how many.
pub async fn counts(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
) -> Result<Vec<(String, i32)>> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let mut counts: BTreeMap<String, i32> = BTreeMap::new();
    for txn_id in app
        .db()
        .list_household_receipt_txn_ids(&instance.id)
        .await?
    {
        *counts.entry(txn_id).or_default() += 1;
    }
    Ok(counts.into_iter().collect())
}

/// One receipt with its items.
pub async fn get(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    receipt_id: &str,
) -> Result<Receipt> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let r = live_receipt(app, &instance, receipt_id).await?;
    with_items(app, r).await
}

/// A download link for a receipt's file and, on request, the file itself when
/// it is small enough to send `inline`.
pub async fn file(
    app: &(impl HasDb + HasStorage + Sync),
    who: Actor<'_>,
    instance_id: &str,
    receipt_id: &str,
    inline: bool,
) -> Result<StoredFile> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let r = live_receipt(app, &instance, receipt_id).await?;
    let file = r
        .file
        .ok_or_else(|| anyhow!("That receipt has no file, only its text"))?;
    let url = app
        .storage()
        .presign_get_download(&file.s3_key, &file.filename)
        .await?;
    let view_url = if receipt::viewable(&file.content_type) {
        Some(
            app.storage()
                .presign_get_inline(&file.s3_key, &file.filename, &file.content_type)
                .await?,
        )
    } else {
        None
    };
    let content = if inline && file.size <= receipt::MAX_INLINE_BYTES as u64 {
        Some(app.storage().get_bytes(&file.s3_key).await?)
    } else {
        None
    };
    Ok(StoredFile {
        file,
        url,
        view_url,
        content,
    })
}

/// A presigned PUT for a receipt's file. The key is per household, not per
/// transaction, so a file can be uploaded before the transaction it belongs to
/// exists (`txn_id` is checked only when given): attaching is what ties it to
/// one. Any member.
pub async fn create_upload(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: Option<&str>,
    filename: &str,
    content_type: &str,
) -> Result<ReceiptUpload> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    if let Some(txn_id) = txn_id {
        live_txn(app, &instance, txn_id).await?;
    }
    let content_type = receipt::check_content_type(content_type).map_err(|e| anyhow!(e))?;
    let key = new_key(&instance.id, filename);
    let upload_url = app.storage().presign_put(&key, content_type).await?;
    Ok(ReceiptUpload { key, upload_url })
}

/// Record a receipt on a transaction: a file uploaded to a `key` from
/// [`create_upload`], what it says, or both. `FORBIDDEN` for a key outside this
/// household. Any member.
pub async fn attach(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    key: Option<&str>,
    content_type: Option<&str>,
    details: Option<&DetailsInput>,
) -> Result<Receipt> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let txn = live_txn(app, &instance, txn_id).await?;
    let details = details_of(details)?;
    let file = match key {
        Some(key) => {
            let filename = key
                .strip_prefix(&key_prefix(&instance.id))
                .and_then(|rest| rest.split_once('/'))
                .map(|(_, name)| name)
                .filter(|name| !name.is_empty() && !name.contains('/'))
                .ok_or_else(|| ApiError::forbidden("That upload doesn't belong to this household"))?
                .to_string();
            let content_type =
                receipt::check_content_type(content_type.ok_or_else(|| {
                    anyhow!("A receipt's file needs its content type with its key")
                })?)
                .map_err(|e| anyhow!(e))?;
            let size = app
                .storage()
                .object_size(key)
                .await
                .map_err(|_| anyhow!("The receipt hasn't finished uploading"))?;
            if size > receipt::MAX_RECEIPT_BYTES {
                return Err(anyhow!("A receipt can be at most 20 MB"));
            }
            Some(db::ReceiptFile {
                s3_key: key.to_string(),
                filename,
                content_type: content_type.to_string(),
                size,
            })
        }
        None => None,
    };
    add_receipt(app, user_id, &txn, file, details).await
}

/// [`attach`] in one call, for a file small enough
/// (1 MiB) to send as base64 — the fallback for a client that can't PUT.
/// Any member.
#[allow(clippy::too_many_arguments)]
pub async fn upload_inline(
    app: &(impl HasDb + HasStorage + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    filename: &str,
    content_type: &str,
    content_base64: &str,
    details: Option<&DetailsInput>,
) -> Result<Receipt> {
    let user_id = who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let txn = live_txn(app, &instance, txn_id).await?;
    let details = details_of(details)?;
    let content_type = receipt::check_content_type(content_type).map_err(|e| anyhow!(e))?;
    let compact: String = content_base64
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let bytes = BASE64_STANDARD
        .decode(compact.as_bytes())
        .map_err(|_| anyhow!("The file is not valid base64"))?;
    if bytes.is_empty() {
        return Err(anyhow!("The file is empty"));
    }
    if bytes.len() > receipt::MAX_INLINE_UPLOAD_BYTES {
        return Err(anyhow!(
            "A file sent inline can be at most 1 MiB: for this one, ask for an upload URL, PUT \
             the file to it, then attach the receipt by its key"
        ));
    }
    // Before the file is stored, as nothing would point at it.
    attached_to(app, &txn).await?;
    let key = new_key(&instance.id, filename);
    let stored_name = key.rsplit('/').next().unwrap_or_default().to_string();
    app.storage().put_bytes(&key, &bytes, content_type).await?;
    let file = db::ReceiptFile {
        s3_key: key,
        filename: stored_name,
        content_type: content_type.to_string(),
        size: bytes.len() as u64,
    };
    add_receipt(app, user_id, &txn, Some(file), details).await
}

/// Replace what a receipt says. The total can't change while it has items —
/// they add up to it. Its items are dated as it is, so they are written again
/// when that changes; a call that failed between the two can be repeated. Any
/// member.
pub async fn update(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    receipt_id: &str,
    details: &DetailsInput,
) -> Result<Receipt> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let mut r = live_receipt(app, &instance, receipt_id).await?;
    let details = details_of(Some(details))?;
    if r.file.is_none() && details.text.is_none() {
        return Err(anyhow!("A receipt with no file needs its text"));
    }
    if r.item_count > 0 && details.total_cents != r.details.total_cents {
        return Err(anyhow!(
            "This receipt's items add up to its total: to change the total, set its items again \
             with it"
        ));
    }
    app.db()
        .update_household_receipt_details(&r.id, &details)
        .await?;
    r.details = details;
    let mut items = items_of(app, &r).await?;
    if !items.is_empty() {
        let date = item_date(app, &instance, &r).await?;
        if items.iter().any(|i| i.date != date) {
            for item in &mut items {
                item.date.clone_from(&date);
            }
            app.db().put_household_receipt_items(&items).await?;
        }
    }
    Ok(Receipt { receipt: r, items })
}

/// Take a receipt off its transaction. The row and the file are kept. Any
/// member.
pub async fn remove(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    receipt_id: &str,
) -> Result<()> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let r = live_receipt(app, &instance, receipt_id).await?;
    app.db()
        .remove_household_receipt(&r.id, crate::clock::now_sec())
        .await?;
    Ok(())
}

/// Replace a receipt's item list. The lines must add up to `total_cents`, which
/// becomes the receipt's total. Any member.
pub async fn set_items(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    receipt_id: &str,
    items: &[ItemInput],
    total_cents: i64,
) -> Result<Receipt> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let mut r = live_receipt(app, &instance, receipt_id).await?;
    let date = item_date(app, &instance, &r).await?;
    let raw: Vec<receipt::RawItem<'_>> = items
        .iter()
        .map(|i| receipt::RawItem {
            kind: i.kind,
            name: &i.name,
            quantity: i.quantity.as_deref(),
            unit: i.unit.as_deref(),
            unit_price_cents: i.unit_price_cents,
            amount_cents: i.amount_cents,
        })
        .collect();
    let rows = receipt::validate_items(&instance.id, &r.id, &date, &raw, total_cents)
        .map_err(|e| anyhow!(e))?;
    app.db()
        .set_household_receipt_items(&r, &rows, total_cents)
        .await?;
    r.item_count = rows.len() as u32;
    r.details.total_cents = Some(total_cents);
    Ok(Receipt {
        receipt: r,
        items: rows,
    })
}

/// Receipt lines whose name contains every word of `query`, dated `from..=to`
/// (at most two years; by default the two years to today), newest first.
pub async fn search_items(
    app: &(impl HasDb + Sync),
    who: Actor<'_>,
    instance_id: &str,
    query: &str,
    from: Option<&str>,
    to: Option<&str>,
    limit: Option<i32>,
) -> Result<ItemMatches> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let tokens = receipt::search_tokens(query).map_err(|e| anyhow!(e))?;
    let to = match to {
        Some(t) => finance::validate_item_date(t).map_err(|e| anyhow!(e))?,
        None => finance::today_utc(),
    };
    let from = match from {
        Some(f) => finance::validate_item_date(f).map_err(|e| anyhow!(e))?,
        None => chrono::NaiveDate::parse_from_str(&to, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.checked_sub_days(chrono::Days::new(MAX_ITEM_RANGE_DAYS as u64)))
            .map(|d| d.format("%Y-%m-%d").to_string())
            .ok_or_else(|| anyhow!("to is out of range"))?,
    };
    let days = finance::report::days_between(&from, &to);
    if days < 0 {
        return Err(anyhow!("from must be on or before to"));
    }
    if days > MAX_ITEM_RANGE_DAYS {
        return Err(anyhow!("A range can cover at most two years"));
    }
    let limit = limit.unwrap_or(DEFAULT_ITEM_LIMIT).clamp(1, MAX_ITEM_LIMIT) as usize;
    let mut found = app
        .db()
        .search_household_receipt_items(&instance.id, &from, &to, &tokens)
        .await?;
    found.reverse();
    // A line counts only while its receipt is attached and still lists it.
    let mut receipt_ids: Vec<String> = found.iter().map(|i| i.receipt_id.clone()).collect();
    receipt_ids.sort();
    receipt_ids.dedup();
    let live: HashMap<String, db::HouseholdReceipt> = app
        .db()
        .get_household_receipts(&receipt_ids)
        .await?
        .into_iter()
        .flatten()
        .filter(|r| r.removed_at.is_none())
        .map(|r| (r.id.clone(), r))
        .collect();
    let matches: Vec<ItemMatch> = found
        .into_iter()
        .filter_map(|i| {
            let r = live.get(&i.receipt_id).filter(|r| i.line <= r.item_count)?;
            Some(ItemMatch {
                receipt_id: r.id.clone(),
                txn_id: r.txn_id.clone(),
                merchant_name: r.details.merchant_name.clone(),
                item: i,
            })
        })
        .collect();
    Ok(ItemMatches {
        total: matches.len(),
        items: matches.into_iter().take(limit).collect(),
    })
}

/// Propose a split from groups of the lines of one of the transaction's
/// receipts. This only does the arithmetic (`receipt::allocate`); the split
/// itself goes through [`links::split`], with everything that checks. Any
/// member.
#[allow(clippy::too_many_arguments)]
pub async fn split_by_items(
    app: &(impl HasDb + Sync),
    who: Writer<'_>,
    instance_id: &str,
    txn_id: &str,
    receipt_id: &str,
    groups: &[ItemGroup],
    remainder_note: Option<&str>,
    allow_scaling: bool,
    confidence: i32,
) -> Result<ItemSplit> {
    who.require_member(instance_id)?;
    let instance = household_instance(app, instance_id).await?;
    let txn = live_txn(app, &instance, txn_id).await?;
    let r = live_receipt(app, &instance, receipt_id).await?;
    if r.txn_id != txn.id {
        return Err(anyhow!("That receipt belongs to another transaction"));
    }
    let items = items_of(app, &r).await?;
    let lines: Vec<Vec<u32>> = groups
        .iter()
        .enumerate()
        .map(|(g, group)| {
            group
                .lines
                .iter()
                .map(|l| {
                    u32::try_from(*l)
                        .map_err(|_| anyhow!("group {}: {l} is not a line number", g + 1))
                })
                .collect()
        })
        .collect::<Result<_>>()?;
    let shares = receipt::allocate(txn.amount_cents, &items, &lines, allow_scaling)
        .map_err(|e| anyhow!(e))?;
    let mut parts: Vec<SplitInput> = groups
        .iter()
        .zip(&shares.group_cents)
        .map(|(group, amount_cents)| SplitInput {
            amount_cents: *amount_cents,
            note: group.note.clone(),
            values: group.values.clone(),
        })
        .collect();
    if shares.remainder_cents != 0 {
        parts.push(SplitInput {
            amount_cents: shares.remainder_cents,
            note: remainder_note.map(str::to_string),
            values: Default::default(),
        });
    }
    if parts.len() < 2 {
        return Err(anyhow!(
            "The groups take every line, so there is nothing to split: propose the values on \
             the transaction itself"
        ));
    }
    let result = links::split(app, who, instance_id, txn_id, &parts, confidence).await?;
    Ok(ItemSplit {
        result,
        receipt_total_cents: shares.receipt_total_cents,
        scaled: shares.scaled,
    })
}

fn details_of(input: Option<&DetailsInput>) -> Result<db::ReceiptDetails> {
    let Some(d) = input else {
        return Ok(db::ReceiptDetails::default());
    };
    receipt::validate_details(&receipt::RawDetails {
        text: d.text.as_deref(),
        merchant_name: d.merchant_name.as_deref(),
        purchased_on: d.purchased_on.as_deref(),
        total_cents: d.total_cents,
        currency: d.currency.as_deref(),
    })
    .map_err(|e| anyhow!(e))
}

/// `household-receipts/{instance_id}/` — every receipt file of an instance
/// is under it, which is what attaching checks. Not per transaction: a
/// receipt moves when a provisional transaction is matched to its bank
/// one, and the file stays where it is.
fn key_prefix(instance_id: &str) -> String {
    format!("household-receipts/{instance_id}/")
}

/// A transaction of the instance that can still take receipts.
async fn live_txn(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    txn_id: &str,
) -> Result<db::HouseholdTxn> {
    let txn = instance_txn(app, instance, txn_id).await?;
    if txn.superseded_at.is_some() {
        return Err(anyhow!(
            "transaction {txn_id} was superseded and can't take a receipt"
        ));
    }
    Ok(txn)
}

/// A receipt of the instance that hasn't been removed; `NOT_FOUND` otherwise.
async fn live_receipt(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    receipt_id: &str,
) -> Result<db::HouseholdReceipt> {
    one(app.db().get_household_receipts(&[receipt_id]).await?)
        .filter(|r| r.instance_id == instance.id && r.removed_at.is_none())
        .ok_or_else(|| ApiError::not_found("HouseholdReceipt", receipt_id).into())
}

/// The day a receipt's items are searched by: its own, else its transaction's.
async fn item_date(
    app: &(impl HasDb + Sync),
    instance: &db::Instance,
    receipt: &db::HouseholdReceipt,
) -> Result<String> {
    Ok(match &receipt.details.purchased_on {
        Some(date) => date.clone(),
        None => {
            instance_txn(app, instance, &receipt.txn_id)
                .await?
                .posted_date
        }
    })
}

async fn items_of(
    app: &(impl HasDb + Sync),
    receipt: &db::HouseholdReceipt,
) -> Result<Vec<db::HouseholdReceiptItem>> {
    let ids: Vec<String> = (1..=receipt.item_count)
        .map(|line| db::HouseholdReceiptItem::id_for(&receipt.id, line))
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(app
        .db()
        .get_household_receipt_items(&ids)
        .await?
        .into_iter()
        .flatten()
        .collect())
}

async fn with_items(app: &(impl HasDb + Sync), receipt: db::HouseholdReceipt) -> Result<Receipt> {
    let items = items_of(app, &receipt).await?;
    Ok(Receipt { receipt, items })
}

fn new_key(instance_id: &str, filename: &str) -> String {
    let safe_name = crate::inbound::attachments::sanitize_filename(Some(filename), 0);
    format!(
        "{}{}/{safe_name}",
        key_prefix(instance_id),
        crate::dynamodb::new_id()
    )
}

/// The receipts on `txn`, refused when there is no room for another.
async fn attached_to(
    app: &(impl HasDb + Sync),
    txn: &db::HouseholdTxn,
) -> Result<Vec<db::HouseholdReceipt>> {
    let mut existing = app.db().list_household_receipts_by_txn(&txn.id).await?;
    existing.retain(|r| r.removed_at.is_none());
    if existing.len() >= db::MAX_HOUSEHOLD_RECEIPTS {
        return Err(anyhow!(
            "A transaction can have at most {} receipts",
            db::MAX_HOUSEHOLD_RECEIPTS
        ));
    }
    Ok(existing)
}

/// Write a receipt for `txn`, after the checks every way of adding one
/// shares: room for another, and not the same file twice.
async fn add_receipt(
    app: &(impl HasDb + Sync),
    user_id: &str,
    txn: &db::HouseholdTxn,
    file: Option<db::ReceiptFile>,
    details: db::ReceiptDetails,
) -> Result<Receipt> {
    if file.is_none() && details.text.is_none() {
        return Err(anyhow!("A receipt needs a file or its text"));
    }
    let existing = attached_to(app, txn).await?;
    if let Some(f) = &file
        && existing
            .iter()
            .any(|r| r.file.as_ref().is_some_and(|e| e.s3_key == f.s3_key))
    {
        return Err(ApiError::conflict("That receipt is already attached").into());
    }
    let now = crate::clock::now_sec();
    let receipt = db::HouseholdReceipt {
        id: crate::dynamodb::new_id(),
        instance_id: txn.instance_id.clone(),
        txn_id: txn.id.clone(),
        file,
        details,
        item_count: 0,
        created_at: now,
        updated_at: now,
        created_by_user_id: Some(user_id.to_string()),
        removed_at: None,
        origin_txn_id: None,
    };
    app.db().put_household_receipt(&receipt).await?;
    Ok(Receipt {
        receipt,
        items: Vec::new(),
    })
}
