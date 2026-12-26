//! [`db::HouseholdStore`] on DynamoDB: everything a household instance holds.

use super::{
    CapKind, Handler, HydrationError, Item, conditional_write_result, hydrate_items,
    map_update_err, new_id, query_all, record_capacity, sdk_err_msg,
};
use crate::db;
use anyhow::anyhow;
use aws_sdk_dynamodb::error::SdkError;
use aws_sdk_dynamodb::types::{
    AttributeValue, Put, ReturnConsumedCapacity, TransactWriteItem, Update,
};
use std::collections::HashMap;

impl TryInto<db::HouseholdImportBatch> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdImportBatch, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdImportBatch missing {f}");
        let status = self.string_field("status")?.ok_or_else(|| need("status"))?;
        let header: Vec<String> = match self.string_field("header")? {
            Some(j) => serde_json::from_str(&j).map_err(|e| anyhow!("bad header JSON: {e}"))?,
            None => Vec::new(),
        };
        let excluded: Vec<db::ImportExcludedRow> = match self.string_field("excluded")? {
            Some(j) => serde_json::from_str(&j).map_err(|e| anyhow!("bad excluded JSON: {e}"))?,
            None => Vec::new(),
        };
        let result = match self.i64_field("completed_at")? {
            None => None,
            Some(completed_at) => {
                let rec = self
                    .string_field("reconciliation")?
                    .ok_or_else(|| need("reconciliation"))?;
                Some(db::ImportBatchResult {
                    inserted_count: self.i64_field("inserted_count")?.unwrap_or(0) as u32,
                    existing_count: self.i64_field("existing_count")?.unwrap_or(0) as u32,
                    conflict_count: self.i64_field("conflict_count")?.unwrap_or(0) as u32,
                    reconciliation: db::ReconciliationStatus::parse(&rec)
                        .ok_or_else(|| anyhow!("unrecognized reconciliation: {rec}"))?,
                    reconciliation_detail: self.string_field("reconciliation_detail")?,
                    completed_at: completed_at as u64,
                })
            }
        };
        Ok(db::HouseholdImportBatch {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| need("instance_id"))?,
            account_id: self
                .string_field("account_id")?
                .ok_or_else(|| need("account_id"))?,
            filename: self
                .string_field("filename")?
                .ok_or_else(|| need("filename"))?,
            file_sha256: self
                .string_field("file_sha256")?
                .ok_or_else(|| need("file_sha256"))?,
            s3_key: self.string_field("s3_key")?.ok_or_else(|| need("s3_key"))?,
            parser: self.string_field("parser")?.ok_or_else(|| need("parser"))?,
            parser_version: self.i64_field("parser_version")?.unwrap_or(0) as u32,
            header,
            range_start: self
                .string_field("range_start")?
                .ok_or_else(|| need("range_start"))?,
            range_end: self
                .string_field("range_end")?
                .ok_or_else(|| need("range_end"))?,
            status: db::ImportBatchStatus::parse(&status)
                .ok_or_else(|| anyhow!("unrecognized batch status: {status}"))?,
            row_count: self.i64_field("row_count")?.unwrap_or(0) as u32,
            excluded,
            opening_balance_cents: self.i64_field("opening_balance_cents")?,
            closing_balance_cents: self.i64_field("closing_balance_cents")?,
            uploaded_by_user_id: self.string_field("uploaded_by_user_id")?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| need("created_at"))? as u64,
            result,
        })
    }
}

impl TryInto<db::HouseholdRawRow> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdRawRow, Self::Error> {
        let cells = self
            .string_field("cells")?
            .ok_or_else(|| anyhow!("HouseholdRawRow missing cells"))?;
        Ok(db::HouseholdRawRow {
            batch_id: self
                .string_field("batch_id")?
                .ok_or_else(|| anyhow!("HouseholdRawRow missing batch_id"))?,
            line_no: self
                .i64_field("line_no")?
                .ok_or_else(|| anyhow!("HouseholdRawRow missing line_no"))?
                as u32,
            cells: serde_json::from_str(&cells).map_err(|e| anyhow!("bad cells JSON: {e}"))?,
        })
    }
}

impl TryInto<db::HouseholdTxn> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdTxn, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdTxn missing {f}");
        let s = |f: &str| -> Result<String, HydrationError> {
            Ok(self.string_field(f)?.ok_or_else(|| need(f))?)
        };
        let n = |f: &str| -> Result<i64, HydrationError> {
            Ok(self.i64_field(f)?.ok_or_else(|| need(f))?)
        };
        Ok(db::HouseholdTxn {
            id: self.id()?,
            instance_id: s("instance_id")?,
            // A manual transaction keeps its account out of the account
            // index, under another name (`db::ManualTxn`) — and may have
            // none. An imported one always has one.
            account_id: match self.string_field("account_id")? {
                Some(a) => Some(a),
                None if self.string_field("origin")?.is_some() => {
                    self.string_field("expected_account_id")?
                }
                None => return Err(need("account_id").into()),
            },
            posted_date: s("posted_date")?,
            posted_key: s("posted_key")?,
            amount_cents: n("amount_cents")?,
            currency: s("currency")?,
            raw_description: self.string_field("raw_description")?.unwrap_or_default(),
            description_norm: self.string_field("description_norm")?.unwrap_or_default(),
            balance_after_cents: self.i64_field("balance_after_cents")?,
            bank_txn_type: self.string_field("bank_txn_type")?,
            bank_category: self.string_field("bank_category")?,
            bank_merchant: self.string_field("bank_merchant")?,
            // Absent on a manual transaction: it came from no file.
            fingerprint: self.string_field("fingerprint")?.unwrap_or_default(),
            fingerprint_version: self.i64_field("fingerprint_version")?.unwrap_or(0) as u32,
            occurrence_idx: self.i64_field("occurrence_idx")?.unwrap_or(0) as u32,
            batch_id: self.string_field("batch_id")?.unwrap_or_default(),
            line_no: self.i64_field("line_no")?.unwrap_or(0) as u32,
            created_at: n("created_at")? as u64,
            superseded_at: self.i64_field("superseded_at")?.map(|v| v as u64),
            superseded_by: self.string_field("superseded_by")?,
            manual: match self.string_field("origin")?.as_deref() {
                Some("manual") => Some(db::ManualTxn {
                    source_ref: self.string_field("source_ref")?,
                    created_by_user_id: self.string_field("created_by_user_id")?,
                    matched_txn_id: self.string_field("matched_txn_id")?,
                    voided_at: self.i64_field("voided_at")?.map(|v| v as u64),
                    void_reason: self.string_field("void_reason")?,
                }),
                Some(other) => return Err(anyhow!("unrecognized txn origin: {other}").into()),
                None => None,
            },
            matched: match self.string_field("provisional_match")? {
                Some(j) => Some(
                    serde_json::from_str(&j)
                        .map_err(|e| anyhow!("bad provisional_match JSON: {e}"))?,
                ),
                None => None,
            },
            enrichment: match self.string_field("enrichment")? {
                Some(j) => {
                    serde_json::from_str(&j).map_err(|e| anyhow!("bad enrichment JSON: {e}"))?
                }
                None => db::TxnEnrichment::default(),
            },
            enrichment_version: self.i64_field("enrichment_version")?.unwrap_or(0) as u32,
        })
    }
}

impl TryInto<db::HouseholdImportKey> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdImportKey, Self::Error> {
        Ok(db::HouseholdImportKey {
            id: self.id()?,
            batch_id: self.string_field("batch_id")?,
            txn_id: self.string_field("txn_id")?,
        })
    }
}

impl TryInto<db::HouseholdConflict> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdConflict, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdConflict missing {f}");
        let kind = self.string_field("kind")?.ok_or_else(|| need("kind"))?;
        let held: Vec<db::HeldRow> = match self.string_field("held")? {
            Some(j) => serde_json::from_str(&j).map_err(|e| anyhow!("bad held JSON: {e}"))?,
            None => Vec::new(),
        };
        let resolution = match self.string_field("resolution")? {
            Some(r) => Some(
                db::ConflictResolution::parse(&r)
                    .ok_or_else(|| anyhow!("unrecognized resolution: {r}"))?,
            ),
            None => None,
        };
        let existing_txn_ids = match self.0.get("existing_txn_ids") {
            Some(AttributeValue::Ss(v)) => {
                let mut v = v.clone();
                v.sort();
                v
            }
            _ => Vec::new(),
        };
        Ok(db::HouseholdConflict {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| need("instance_id"))?,
            account_id: self
                .string_field("account_id")?
                .ok_or_else(|| need("account_id"))?,
            batch_id: self
                .string_field("batch_id")?
                .ok_or_else(|| need("batch_id"))?,
            kind: db::ConflictKind::parse(&kind)
                .ok_or_else(|| anyhow!("unrecognized conflict kind: {kind}"))?,
            posted_date: self.string_field("posted_date")?,
            existing_txn_ids,
            held,
            detail: self.string_field("detail")?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| need("created_at"))? as u64,
            resolution,
            resolved_at: self.i64_field("resolved_at")?.map(|v| v as u64),
            resolved_by_user_id: self.string_field("resolved_by_user_id")?,
        })
    }
}

impl TryInto<db::HouseholdMerchant> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdMerchant, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdMerchant missing {f}");
        Ok(db::HouseholdMerchant {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| need("instance_id"))?,
            name: self.string_field("name")?.ok_or_else(|| need("name"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| need("created_at"))? as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| need("updated_at"))? as u64,
        })
    }
}

impl TryInto<db::HouseholdRule> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdRule, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdRule missing {f}");
        let matcher = self
            .string_field("matcher")?
            .ok_or_else(|| need("matcher"))?;
        let set = self
            .string_field("set_values")?
            .ok_or_else(|| need("set_values"))?;
        Ok(db::HouseholdRule {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| need("instance_id"))?,
            fields: db::HouseholdRuleFields {
                name: self.string_field("name")?.ok_or_else(|| need("name"))?,
                priority: self
                    .i64_field("priority")?
                    .ok_or_else(|| need("priority"))? as i32,
                disabled: self.bool_field("disabled")?.unwrap_or(false),
                matcher: serde_json::from_str(&matcher)
                    .map_err(|e| anyhow!("bad rule matcher JSON: {e}"))?,
                set: serde_json::from_str(&set)
                    .map_err(|e| anyhow!("bad rule set_values JSON: {e}"))?,
            },
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| need("created_at"))? as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| need("updated_at"))? as u64,
        })
    }
}

impl TryInto<db::HouseholdEnrichmentEvent> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdEnrichmentEvent, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdEnrichmentEvent missing {f}");
        let action = self.string_field("action")?.ok_or_else(|| need("action"))?;
        let source = self.string_field("source")?.ok_or_else(|| need("source"))?;
        let after = self.string_field("after")?.ok_or_else(|| need("after"))?;
        let fields = match self.0.get("fields") {
            Some(AttributeValue::Ss(v)) => {
                let mut v = v.clone();
                v.sort();
                v
            }
            _ => Vec::new(),
        };
        Ok(db::HouseholdEnrichmentEvent {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| need("instance_id"))?,
            txn_id: self.string_field("txn_id")?.ok_or_else(|| need("txn_id"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| need("created_at"))? as u64,
            actor_user_id: self.string_field("actor_user_id")?,
            action: db::EnrichmentAction::parse(&action)
                .ok_or_else(|| anyhow!("unrecognized enrichment action: {action}"))?,
            source: db::EnrichmentSource::parse(&source)
                .ok_or_else(|| anyhow!("unrecognized enrichment source: {source}"))?,
            confidence: self.i64_field("confidence")?.map(|v| v as u8),
            fields,
            after: serde_json::from_str(&after)
                .map_err(|e| anyhow!("bad enrichment event JSON: {e}"))?,
        })
    }
}

impl TryInto<db::HouseholdReceipt> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdReceipt, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdReceipt missing {f}");
        let file = match self.string_field("s3_key")? {
            Some(s3_key) => Some(db::ReceiptFile {
                s3_key,
                filename: self.string_field("filename")?.unwrap_or_default(),
                content_type: self.string_field("content_type")?.unwrap_or_default(),
                size: self.i64_field("size")?.unwrap_or(0) as u64,
            }),
            None => None,
        };
        Ok(db::HouseholdReceipt {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| need("instance_id"))?,
            txn_id: self.string_field("txn_id")?.ok_or_else(|| need("txn_id"))?,
            file,
            details: db::ReceiptDetails {
                text: self.string_field("text")?,
                merchant_name: self.string_field("merchant_name")?,
                purchased_on: self.string_field("purchased_on")?,
                total_cents: self.i64_field("total_cents")?,
                currency: self.string_field("currency")?,
            },
            item_count: self.i64_field("item_count")?.unwrap_or(0) as u32,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| need("created_at"))? as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| need("updated_at"))? as u64,
            created_by_user_id: self.string_field("created_by_user_id")?,
            removed_at: self.i64_field("removed_at")?.map(|v| v as u64),
            origin_txn_id: self.string_field("origin_txn_id")?,
        })
    }
}

impl TryInto<db::HouseholdReceiptItem> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdReceiptItem, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdReceiptItem missing {f}");
        let kind = self.string_field("kind")?.ok_or_else(|| need("kind"))?;
        Ok(db::HouseholdReceiptItem {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| need("instance_id"))?,
            receipt_id: self
                .string_field("receipt_id")?
                .ok_or_else(|| need("receipt_id"))?,
            line: self.i64_field("line")?.ok_or_else(|| need("line"))? as u32,
            date: self.string_field("date")?.ok_or_else(|| need("date"))?,
            kind: db::ReceiptLineKind::parse(&kind)
                .ok_or_else(|| anyhow!("unrecognized receipt line kind: {kind}"))?,
            name: self.string_field("name")?.ok_or_else(|| need("name"))?,
            name_norm: self.string_field("name_norm")?.unwrap_or_default(),
            quantity_hundredths: self.i64_field("quantity_hundredths")?,
            unit: self.string_field("unit")?,
            unit_price_cents: self.i64_field("unit_price_cents")?,
            amount_cents: self
                .i64_field("amount_cents")?
                .ok_or_else(|| need("amount_cents"))?,
        })
    }
}

impl TryInto<db::HouseholdBalanceCheck> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdBalanceCheck, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdBalanceCheck missing {f}");
        Ok(db::HouseholdBalanceCheck {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| need("instance_id"))?,
            account_id: self
                .string_field("account_id")?
                .ok_or_else(|| need("account_id"))?,
            date: self.string_field("date")?.ok_or_else(|| need("date"))?,
            balance_cents: self
                .i64_field("balance_cents")?
                .ok_or_else(|| need("balance_cents"))?,
            note: self.string_field("note")?,
            recorded_by_user_id: self.string_field("recorded_by_user_id")?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| need("created_at"))? as u64,
        })
    }
}

impl TryInto<db::HouseholdHolding> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdHolding, Self::Error> {
        let need = |f: &str| anyhow!("HouseholdHolding missing {f}");
        let text = |f: &str| self.string_field(f)?.ok_or_else(|| need(f));
        let price = match (
            self.string_field("price_date")?,
            self.i64_field("price_micros")?,
        ) {
            (Some(date), Some(unit_price_micros)) => Some(db::HoldingPrice {
                date,
                unit_price_micros,
            }),
            _ => None,
        };
        Ok(db::HouseholdHolding {
            id: self.id()?,
            instance_id: text("instance_id")?,
            fields: db::HouseholdHoldingFields {
                symbol: text("symbol")?,
                name: text("name")?,
                currency: text("currency")?,
                owner_person_ids: serde_json::from_str(&text("owner_person_ids")?)
                    .map_err(|e| anyhow!("HouseholdHolding has corrupt owner_person_ids: {e}"))?,
                account_id: self.string_field("account_id")?,
                notes: self.string_field("notes")?,
            },
            events: match self.string_field("events")? {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow!("HouseholdHolding has corrupt events: {e}"))?,
                None => Vec::new(),
            },
            price,
            version: self.i64_field("version")?.ok_or_else(|| need("version"))? as u64,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| need("created_at"))? as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| need("updated_at"))? as u64,
        })
    }
}

/// A holding's whole row; optional attributes are left out when unset.
fn household_holding_item(h: &db::HouseholdHolding) -> db::Result<HashMap<String, AttributeValue>> {
    let s = |v: &str| AttributeValue::S(v.to_string());
    let n = |v: i64| AttributeValue::N(v.to_string());
    let json_err = |e: serde_json::Error| {
        db::Error::Infrastructure(format!("serializing household holding: {e}"))
    };
    let owners = serde_json::to_string(&h.fields.owner_person_ids).map_err(json_err)?;
    let mut item = HashMap::from([
        ("id".to_string(), s(&h.id)),
        ("instance_id".to_string(), s(&h.instance_id)),
        ("symbol".to_string(), s(&h.fields.symbol)),
        ("name".to_string(), s(&h.fields.name)),
        ("currency".to_string(), s(&h.fields.currency)),
        ("owner_person_ids".to_string(), s(&owners)),
        ("version".to_string(), n(h.version as i64)),
        ("created_at".to_string(), n(h.created_at as i64)),
        ("updated_at".to_string(), n(h.updated_at as i64)),
    ]);
    if let Some(a) = &h.fields.account_id {
        item.insert("account_id".to_string(), s(a));
    }
    if let Some(notes) = &h.fields.notes {
        item.insert("notes".to_string(), s(notes));
    }
    if !h.events.is_empty() {
        let events = serde_json::to_string(&h.events).map_err(json_err)?;
        item.insert("events".to_string(), s(&events));
    }
    if let Some(p) = &h.price {
        item.insert("price_date".to_string(), s(&p.date));
        item.insert("price_micros".to_string(), n(p.unit_price_micros));
    }
    Ok(item)
}

impl TryInto<db::HouseholdPerson> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdPerson, Self::Error> {
        let kind = self
            .string_field("kind")?
            .ok_or_else(|| anyhow!("HouseholdPerson missing kind"))?;
        Ok(db::HouseholdPerson {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("HouseholdPerson missing instance_id"))?,
            fields: db::HouseholdPersonFields {
                name: self
                    .string_field("name")?
                    .ok_or_else(|| anyhow!("HouseholdPerson missing name"))?,
                kind: db::HouseholdPersonKind::parse(&kind)
                    .ok_or_else(|| anyhow!("HouseholdPerson has unrecognized kind: {kind}"))?,
            },
            archived: self.bool_field("archived")?.unwrap_or(false),
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("HouseholdPerson missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("HouseholdPerson missing updated_at"))?
                as u64,
        })
    }
}

impl TryInto<db::HouseholdAccount> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::HouseholdAccount, Self::Error> {
        let account_type = self
            .string_field("account_type")?
            .ok_or_else(|| anyhow!("HouseholdAccount missing account_type"))?;
        Ok(db::HouseholdAccount {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("HouseholdAccount missing instance_id"))?,
            fields: db::HouseholdAccountFields {
                name: self
                    .string_field("name")?
                    .ok_or_else(|| anyhow!("HouseholdAccount missing name"))?,
                institution: self
                    .string_field("institution")?
                    .ok_or_else(|| anyhow!("HouseholdAccount missing institution"))?,
                account_type: db::HouseholdAccountType::parse(&account_type).ok_or_else(|| {
                    anyhow!("HouseholdAccount has unrecognized account_type: {account_type}")
                })?,
                currency: self
                    .string_field("currency")?
                    .ok_or_else(|| anyhow!("HouseholdAccount missing currency"))?,
                account_number: self.string_field("account_number")?,
                card_endings: {
                    // A DynamoDB set has no order; sorted, a read is stable.
                    let mut endings = self.string_set_field("card_endings")?;
                    endings.sort();
                    endings
                },
                holder_person_ids: self.string_set_field("holder_person_ids")?,
                offsets_account_id: self.string_field("offsets_account_id")?,
                opened_on: self.string_field("opened_on")?,
                closed_on: self.string_field("closed_on")?,
                notes: self.string_field("notes")?,
            },
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("HouseholdAccount missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("HouseholdAccount missing updated_at"))?
                as u64,
        })
    }
}

impl TryInto<db::FxRate> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::FxRate, Self::Error> {
        let missing = |f: &str| anyhow!("FxRate missing {f}");
        Ok(db::FxRate {
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| missing("instance_id"))?,
            pair: self.string_field("pair")?.ok_or_else(|| missing("pair"))?,
            date: self.string_field("date")?.ok_or_else(|| missing("date"))?,
            rate: self.string_field("rate")?.ok_or_else(|| missing("rate"))?,
            rate_micros: self
                .i64_field("rate_micros")?
                .ok_or_else(|| missing("rate_micros"))? as u64,
            source: self
                .string_field("source")?
                .ok_or_else(|| missing("source"))?,
            imported_at: self
                .i64_field("imported_at")?
                .ok_or_else(|| missing("imported_at"))? as u64,
        })
    }
}

/// Every editable `household_person` attribute as `(name, placeholder,
/// value)` — the `finance::client_attributes` shape. `name` and `kind` are aliased
/// (`#n`, `#k`): `name` is a DynamoDB reserved word, and aliasing `kind` costs
/// nothing.
fn household_person_attributes(
    f: &db::HouseholdPersonFields,
) -> Vec<(&'static str, &'static str, Option<AttributeValue>)> {
    vec![
        ("#n", ":name", Some(AttributeValue::S(f.name.clone()))),
        (
            "#k",
            ":kind",
            Some(AttributeValue::S(f.kind.as_str().to_string())),
        ),
    ]
}

/// Every editable `household_rule` attribute as `(name, placeholder,
/// value)`. `disabled` is only ever written `true`.
fn household_rule_attributes(
    f: &db::HouseholdRuleFields,
) -> Vec<(&'static str, &'static str, Option<AttributeValue>)> {
    let json = |v: String| Some(AttributeValue::S(v));
    vec![
        ("#n", ":name", Some(AttributeValue::S(f.name.clone()))),
        (
            "priority",
            ":priority",
            Some(AttributeValue::N(f.priority.to_string())),
        ),
        (
            "disabled",
            ":disabled",
            f.disabled.then_some(AttributeValue::Bool(true)),
        ),
        (
            "matcher",
            ":matcher",
            json(serde_json::to_string(&f.matcher).unwrap_or_default()),
        ),
        (
            "set_values",
            ":set_values",
            json(serde_json::to_string(&f.set).unwrap_or_default()),
        ),
    ]
}

/// Every editable `household_account` attribute as `(name, placeholder,
/// value)`. `holder_person_ids` is a string set, absent when empty (a set
/// can't be empty in DynamoDB anyway).
fn household_account_attributes(
    f: &db::HouseholdAccountFields,
) -> Vec<(&'static str, &'static str, Option<AttributeValue>)> {
    let s = |v: &Option<String>| v.as_ref().map(|v| AttributeValue::S(v.clone()));
    vec![
        ("#n", ":name", Some(AttributeValue::S(f.name.clone()))),
        (
            "institution",
            ":institution",
            Some(AttributeValue::S(f.institution.clone())),
        ),
        (
            "account_type",
            ":account_type",
            Some(AttributeValue::S(f.account_type.as_str().to_string())),
        ),
        (
            "currency",
            ":currency",
            Some(AttributeValue::S(f.currency.clone())),
        ),
        ("account_number", ":account_number", s(&f.account_number)),
        (
            "card_endings",
            ":card_endings",
            (!f.card_endings.is_empty()).then(|| AttributeValue::Ss(f.card_endings.clone())),
        ),
        (
            "holder_person_ids",
            ":holders",
            (!f.holder_person_ids.is_empty())
                .then(|| AttributeValue::Ss(f.holder_person_ids.clone())),
        ),
        ("offsets_account_id", ":offsets", s(&f.offsets_account_id)),
        ("opened_on", ":opened_on", s(&f.opened_on)),
        ("closed_on", ":closed_on", s(&f.closed_on)),
        ("notes", ":notes", s(&f.notes)),
    ]
}

/// A `household_import_batch` row as written when the import starts.
fn import_batch_item(b: &db::HouseholdImportBatch) -> HashMap<String, AttributeValue> {
    let str_ = |v: &str| AttributeValue::S(v.to_string());
    let num = |v: i64| AttributeValue::N(v.to_string());
    let mut item = HashMap::from([
        ("id".to_string(), str_(&b.id)),
        ("instance_id".to_string(), str_(&b.instance_id)),
        ("account_id".to_string(), str_(&b.account_id)),
        ("filename".to_string(), str_(&b.filename)),
        ("file_sha256".to_string(), str_(&b.file_sha256)),
        ("s3_key".to_string(), str_(&b.s3_key)),
        ("parser".to_string(), str_(&b.parser)),
        ("parser_version".to_string(), num(b.parser_version.into())),
        (
            "header".to_string(),
            str_(&serde_json::to_string(&b.header).unwrap_or_default()),
        ),
        ("range_start".to_string(), str_(&b.range_start)),
        ("range_end".to_string(), str_(&b.range_end)),
        ("status".to_string(), str_(b.status.as_str())),
        ("row_count".to_string(), num(b.row_count.into())),
        ("created_at".to_string(), num(b.created_at as i64)),
    ]);
    if !b.excluded.is_empty() {
        item.insert(
            "excluded".to_string(),
            str_(&serde_json::to_string(&b.excluded).unwrap_or_default()),
        );
    }
    if let Some(v) = b.opening_balance_cents {
        item.insert("opening_balance_cents".to_string(), num(v));
    }
    if let Some(v) = b.closing_balance_cents {
        item.insert("closing_balance_cents".to_string(), num(v));
    }
    if let Some(u) = &b.uploaded_by_user_id {
        item.insert("uploaded_by_user_id".to_string(), str_(u));
    }
    item
}

/// A new `household_conflict` row. Optional attributes are omitted.
fn household_conflict_item(c: &db::HouseholdConflict) -> HashMap<String, AttributeValue> {
    let str_ = |v: &str| AttributeValue::S(v.to_string());
    let mut item = HashMap::from([
        ("id".to_string(), str_(&c.id)),
        ("instance_id".to_string(), str_(&c.instance_id)),
        ("account_id".to_string(), str_(&c.account_id)),
        ("batch_id".to_string(), str_(&c.batch_id)),
        ("kind".to_string(), str_(c.kind.as_str())),
        (
            "created_at".to_string(),
            AttributeValue::N(c.created_at.to_string()),
        ),
    ]);
    if let Some(d) = &c.posted_date {
        item.insert("posted_date".to_string(), str_(d));
    }
    if !c.existing_txn_ids.is_empty() {
        item.insert(
            "existing_txn_ids".to_string(),
            AttributeValue::Ss(c.existing_txn_ids.clone()),
        );
    }
    if !c.held.is_empty() {
        item.insert(
            "held".to_string(),
            str_(&serde_json::to_string(&c.held).unwrap_or_default()),
        );
    }
    if let Some(d) = &c.detail {
        item.insert("detail".to_string(), str_(d));
    }
    item
}

/// A `household_txn` row. Optional attributes are omitted when absent.
fn household_txn_item(t: &db::HouseholdTxn) -> db::Result<HashMap<String, AttributeValue>> {
    let str_ = |v: &str| AttributeValue::S(v.to_string());
    let num = |v: i64| AttributeValue::N(v.to_string());
    let mut item = HashMap::from([
        ("id".to_string(), str_(&t.id)),
        ("instance_id".to_string(), str_(&t.instance_id)),
        ("posted_date".to_string(), str_(&t.posted_date)),
        ("posted_key".to_string(), str_(&t.posted_key)),
        ("amount_cents".to_string(), num(t.amount_cents)),
        ("currency".to_string(), str_(&t.currency)),
        ("created_at".to_string(), num(t.created_at as i64)),
    ]);
    match &t.manual {
        // An imported transaction: the bank's facts and where they came from.
        None => {
            let account_id = t.account_id.as_deref().ok_or_else(|| {
                db::Error::Infrastructure(format!("imported transaction {} has no account", t.id))
            })?;
            item.insert("account_id".to_string(), str_(account_id));
            item.insert("fingerprint".to_string(), str_(&t.fingerprint));
            item.insert(
                "fingerprint_version".to_string(),
                num(t.fingerprint_version.into()),
            );
            item.insert("occurrence_idx".to_string(), num(t.occurrence_idx.into()));
            item.insert("batch_id".to_string(), str_(&t.batch_id));
            item.insert("line_no".to_string(), num(t.line_no.into()));
        }
        // A manual one: its account (if it has one) under
        // `expected_account_id`, so it is in no account's index, and
        // `provisional_key` while it is open.
        Some(m) => {
            item.insert("origin".to_string(), str_("manual"));
            if let Some(a) = &t.account_id {
                item.insert("expected_account_id".to_string(), str_(a));
            }
            if t.superseded_at.is_none() {
                item.insert("provisional_key".to_string(), str_(&t.posted_key));
            }
            let optional = [
                ("source_ref", m.source_ref.as_deref()),
                ("created_by_user_id", m.created_by_user_id.as_deref()),
                ("matched_txn_id", m.matched_txn_id.as_deref()),
                ("void_reason", m.void_reason.as_deref()),
            ];
            for (name, value) in optional {
                if let Some(v) = value {
                    item.insert(name.to_string(), str_(v));
                }
            }
            if let Some(at) = m.voided_at {
                item.insert("voided_at".to_string(), num(at as i64));
            }
        }
    }
    if let Some(at) = t.superseded_at {
        item.insert("superseded_at".to_string(), num(at as i64));
    }
    let optional = [
        ("raw_description", Some(t.raw_description.as_str())),
        ("description_norm", Some(t.description_norm.as_str())),
        ("bank_txn_type", t.bank_txn_type.as_deref()),
        ("bank_category", t.bank_category.as_deref()),
        ("bank_merchant", t.bank_merchant.as_deref()),
    ];
    for (name, value) in optional {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            item.insert(name.to_string(), str_(v));
        }
    }
    if let Some(b) = t.balance_after_cents {
        item.insert("balance_after_cents".to_string(), num(b));
    }
    // Rules may have enriched it before it was first written.
    if !t.enrichment.is_empty() {
        item.insert(
            "enrichment".to_string(),
            str_(&serde_json::to_string(&t.enrichment).unwrap_or_default()),
        );
    }
    if let Some(end) = spread_end(&t.enrichment) {
        item.insert("spread_end".to_string(), str_(&end));
    }
    Ok(item)
}

/// A receipt's details as `(name, placeholder, value)` for a full replace:
/// an absent part is an absent attribute. `text` is aliased (a reserved
/// word).
fn receipt_detail_attributes(
    d: &db::ReceiptDetails,
) -> Vec<(&'static str, &'static str, Option<AttributeValue>)> {
    let s = |v: &Option<String>| v.as_ref().map(|v| AttributeValue::S(v.clone()));
    vec![
        ("#text", ":text", s(&d.text)),
        ("merchant_name", ":merchant_name", s(&d.merchant_name)),
        ("purchased_on", ":purchased_on", s(&d.purchased_on)),
        (
            "total_cents",
            ":total_cents",
            d.total_cents.map(|v| AttributeValue::N(v.to_string())),
        ),
        ("currency", ":currency", s(&d.currency)),
    ]
}

fn household_receipt_item_item(i: &db::HouseholdReceiptItem) -> HashMap<String, AttributeValue> {
    let str_ = |v: &str| AttributeValue::S(v.to_string());
    let num = |v: i64| AttributeValue::N(v.to_string());
    let mut item = HashMap::from([
        ("id".to_string(), str_(&i.id)),
        ("instance_id".to_string(), str_(&i.instance_id)),
        ("receipt_id".to_string(), str_(&i.receipt_id)),
        ("line".to_string(), num(i.line.into())),
        ("date".to_string(), str_(&i.date)),
        ("date_key".to_string(), str_(&i.date_key())),
        ("kind".to_string(), str_(i.kind.as_str())),
        ("name".to_string(), str_(&i.name)),
        ("name_norm".to_string(), str_(&i.name_norm)),
        ("amount_cents".to_string(), num(i.amount_cents)),
    ]);
    if let Some(q) = i.quantity_hundredths {
        item.insert("quantity_hundredths".to_string(), num(q));
    }
    if let Some(u) = &i.unit {
        item.insert("unit".to_string(), str_(u));
    }
    if let Some(p) = i.unit_price_cents {
        item.insert("unit_price_cents".to_string(), num(p));
    }
    item
}

/// `household_txn.spread_end`: the last day any spread of the transaction
/// covers, present only while it has one — the sort key of the sparse
/// `instance_id-spread_end-index`. Written by every enrichment write.
fn spread_end(e: &db::TxnEnrichment) -> Option<String> {
    crate::household::spread::bounds(e).map(|(_, to)| to)
}

/// The `SET … REMOVE …` of an enrichment write, and the values it names
/// beside `:next`: the JSON and `spread_end` when present, removed when
/// not (the omit-optional-attributes house rule).
fn enrichment_update(
    e: &db::TxnEnrichment,
) -> db::Result<(String, Vec<(&'static str, AttributeValue)>)> {
    enrichment_update_with(e, &[], &[])
}

/// The same, with further `SET` assignments and `REMOVE`d attributes in the
/// one expression (their values are the caller's to bind).
fn enrichment_update_with(
    e: &db::TxnEnrichment,
    extra_sets: &[&'static str],
    extra_removes: &[&'static str],
) -> db::Result<(String, Vec<(&'static str, AttributeValue)>)> {
    let mut sets = vec!["enrichment_version = :next"];
    sets.extend_from_slice(extra_sets);
    let mut removes: Vec<&'static str> = extra_removes.to_vec();
    let mut values = Vec::new();
    if e.is_empty() {
        removes.push("enrichment");
    } else {
        let json =
            serde_json::to_string(e).map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        sets.push("enrichment = :e");
        values.push((":e", AttributeValue::S(json)));
    }
    match spread_end(e) {
        Some(end) => {
            sets.push("spread_end = :se");
            values.push((":se", AttributeValue::S(end)));
        }
        None => removes.push("spread_end"),
    }
    let mut expression = format!("SET {}", sets.join(", "));
    if !removes.is_empty() {
        expression.push_str(&format!(" REMOVE {}", removes.join(", ")));
    }
    Ok((expression, values))
}

/// What a transactional enrichment write does to the row beside the
/// enrichment itself (a provisional match sets or removes its record).
#[derive(Default)]
struct EnrichmentExtras {
    /// `#alias` → attribute name, for an extra assignment that needs one.
    names: Vec<(&'static str, &'static str)>,
    sets: Vec<&'static str>,
    removes: Vec<&'static str>,
    values: Vec<(&'static str, AttributeValue)>,
    /// `AND`ed onto the version condition.
    condition: Option<&'static str>,
}

impl Handler {
    /// Transactions on one of `household_txn`'s listing GSIs (hash `key`,
    /// sort `posted_key`), oldest first, optionally within `from..=to`.
    async fn list_txns_by(
        &self,
        index: &'static str,
        key: &'static str,
        value: &str,
        from: Option<&str>,
        to: Option<&str>,
        op: &'static str,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        let lo = from.unwrap_or("0000-00-00").to_string();
        // `{to}~` sorts after every `{to}#seq`.
        let hi = format!("{}~", to.unwrap_or("9999-12-31"));
        query_all(op, || {
            self.client
                .query()
                .table_name(self.table_name("household_txn"))
                .index_name(index)
                .key_condition_expression(format!("{key} = :v AND posted_key BETWEEN :lo AND :hi"))
                .expression_attribute_values(":v", AttributeValue::S(value.to_string()))
                .expression_attribute_values(":lo", AttributeValue::S(lo.clone()))
                .expression_attribute_values(":hi", AttributeValue::S(hi.clone()))
        })
        .await
    }
    /// The two items of one transaction's enrichment write inside a
    /// `TransactWriteItems`: the row, conditioned on the version the caller
    /// read, and its history row.
    fn enrichment_write_items(
        &self,
        w: &db::TxnEnrichmentWrite,
        extras: &EnrichmentExtras,
    ) -> db::Result<[TransactWriteItem; 2]> {
        let json = |e: &db::TxnEnrichment| {
            serde_json::to_string(e).map_err(|e| db::Error::Infrastructure(e.to_string()))
        };
        let str_ = |v: &str| AttributeValue::S(v.to_string());
        let mut update = Update::builder()
            .table_name(self.table_name("household_txn"))
            .key("id", str_(&w.txn_id))
            .expression_attribute_values(
                ":next",
                AttributeValue::N((w.expected_version + 1).to_string()),
            );
        let (expression, values) =
            enrichment_update_with(&w.enrichment, &extras.sets, &extras.removes)?;
        update = update.update_expression(expression);
        for (alias, name) in &extras.names {
            update = update.expression_attribute_names(*alias, *name);
        }
        for (name, value) in values.into_iter().chain(extras.values.iter().cloned()) {
            update = update.expression_attribute_values(name, value);
        }
        let version = if w.expected_version == 0 {
            "attribute_exists(id) AND attribute_not_exists(enrichment_version)"
        } else {
            update = update.expression_attribute_values(
                ":cur",
                AttributeValue::N(w.expected_version.to_string()),
            );
            "enrichment_version = :cur"
        };
        update = update.condition_expression(match extras.condition {
            Some(c) => format!("{version} AND {c}"),
            None => version.to_string(),
        });
        let update = update
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let event = &w.event;
        let mut put = Put::builder()
            .table_name(self.table_name("household_enrichment_event"))
            .item("id", str_(&event.id))
            .item("instance_id", str_(&event.instance_id))
            .item("txn_id", str_(&event.txn_id))
            .item(
                "created_at",
                AttributeValue::N(event.created_at.to_string()),
            )
            .item("action", str_(event.action.as_str()))
            .item("source", str_(event.source.as_str()))
            .item("after", str_(&json(&event.after)?))
            .condition_expression("attribute_not_exists(id)");
        if let Some(u) = &event.actor_user_id {
            put = put.item("actor_user_id", str_(u));
        }
        if let Some(c) = event.confidence {
            put = put.item("confidence", AttributeValue::N(c.to_string()));
        }
        if !event.fields.is_empty() {
            put = put.item("fields", AttributeValue::Ss(event.fields.clone()));
        }
        let put = put
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        Ok([
            TransactWriteItem::builder().update(update).build(),
            TransactWriteItem::builder().put(put).build(),
        ])
    }

    /// A receipt changing hands inside a match or its undoing: `txn_id`
    /// moves from `from` to `to`, and `origin_txn_id` is set to `origin` or
    /// removed.
    fn receipt_move_item(
        &self,
        receipt_id: &str,
        from: &str,
        to: &str,
        origin: Option<&str>,
    ) -> db::Result<TransactWriteItem> {
        let str_ = |v: &str| AttributeValue::S(v.to_string());
        let mut update = Update::builder()
            .table_name(self.table_name("household_receipt"))
            .key("id", str_(receipt_id))
            .condition_expression("txn_id = :from")
            .expression_attribute_values(":from", str_(from))
            .expression_attribute_values(":to", str_(to));
        update = match origin {
            Some(o) => update
                .update_expression("SET txn_id = :to, origin_txn_id = :origin")
                .expression_attribute_values(":origin", str_(o)),
            None => update.update_expression("SET txn_id = :to REMOVE origin_txn_id"),
        };
        Ok(TransactWriteItem::builder()
            .update(
                update
                    .build()
                    .map_err(|e| db::Error::Infrastructure(e.to_string()))?,
            )
            .build())
    }
}

impl db::HouseholdStore for Handler {
    // ── household ─────────────────────────────────────────────────────────

    async fn create_household_person(
        &self,
        instance_id: &str,
        fields: &db::HouseholdPersonFields,
    ) -> db::Result<db::HouseholdPerson> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let item = self.new_row_item(&id, instance_id, now, household_person_attributes(fields));
        self.put_new_row("household_person", "create_household_person", item)
            .await?;
        Ok(db::HouseholdPerson {
            id,
            instance_id: instance_id.to_string(),
            fields: fields.clone(),
            archived: false,
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_household_people<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdPerson>>> {
        self.get_records("household_person", ids).await
    }

    async fn list_household_people_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdPerson>> {
        self.list_by_instance(
            "household_person",
            "list_household_people_by_instance",
            instance_id,
        )
        .await
    }

    async fn update_household_person(
        &self,
        id: &str,
        fields: &db::HouseholdPersonFields,
        archived: bool,
    ) -> db::Result<()> {
        let mut attrs = household_person_attributes(fields);
        // Omit-optional-attributes house rule: only ever written `true`.
        attrs.push((
            "archived",
            ":archived",
            archived.then_some(AttributeValue::Bool(true)),
        ));
        self.replace_row_attributes(
            "household_person",
            "update_household_person",
            id,
            "HouseholdPerson",
            attrs,
        )
        .await
    }

    async fn create_household_account(
        &self,
        instance_id: &str,
        fields: &db::HouseholdAccountFields,
    ) -> db::Result<db::HouseholdAccount> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let item = self.new_row_item(&id, instance_id, now, household_account_attributes(fields));
        self.put_new_row("household_account", "create_household_account", item)
            .await?;
        Ok(db::HouseholdAccount {
            id,
            instance_id: instance_id.to_string(),
            fields: fields.clone(),
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_household_accounts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdAccount>>> {
        self.get_records("household_account", ids).await
    }

    async fn list_household_accounts_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdAccount>> {
        self.list_by_instance(
            "household_account",
            "list_household_accounts_by_instance",
            instance_id,
        )
        .await
    }

    async fn update_household_account(
        &self,
        id: &str,
        fields: &db::HouseholdAccountFields,
    ) -> db::Result<()> {
        self.replace_row_attributes(
            "household_account",
            "update_household_account",
            id,
            "HouseholdAccount",
            household_account_attributes(fields),
        )
        .await
    }

    // ── household imports ─────────────────────────────────────────────────

    async fn create_household_import_batch(
        &self,
        batch: &db::HouseholdImportBatch,
    ) -> db::Result<db::BatchCreate> {
        self.ensure_writable()?;
        let key_id = format!("{}#file#{}", batch.account_id, batch.file_sha256);
        let put_batch = Put::builder()
            .table_name(self.table_name("household_import_batch"))
            .set_item(Some(import_batch_item(batch)))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let put_key = Put::builder()
            .table_name(self.table_name("household_import_key"))
            .item("id", AttributeValue::S(key_id.clone()))
            .item("batch_id", AttributeValue::S(batch.id.clone()))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let written = self
            .transact_write(
                "create_household_import_batch",
                vec![
                    TransactWriteItem::builder().put(put_batch).build(),
                    TransactWriteItem::builder().put(put_key).build(),
                ],
            )
            .await?;
        if written {
            return Ok(db::BatchCreate::Created);
        }
        let existing = self
            .get_household_import_keys(&[key_id.as_str()])
            .await?
            .into_iter()
            .next()
            .flatten()
            .and_then(|k| k.batch_id)
            .ok_or_else(|| {
                db::Error::Infrastructure(format!(
                    "creating import batch {} failed, and no reservation exists for its file",
                    batch.id
                ))
            })?;
        Ok(db::BatchCreate::Exists(existing))
    }

    async fn get_household_import_batches<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdImportBatch>>> {
        self.get_records_consistent("household_import_batch", ids)
            .await
    }

    async fn list_household_import_batches_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdImportBatch>> {
        query_all("list_household_import_batches_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("household_import_batch"))
                .index_name("instance_id-created_at-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
                .scan_index_forward(false)
        })
        .await
    }

    async fn complete_household_import_batch(
        &self,
        id: &str,
        result: &db::ImportBatchResult,
    ) -> db::Result<()> {
        let num = |v: i64| Some(AttributeValue::N(v.to_string()));
        self.replace_row_attributes(
            "household_import_batch",
            "complete_household_import_batch",
            id,
            "HouseholdImportBatch",
            vec![
                (
                    "#st",
                    ":status",
                    Some(AttributeValue::S(
                        db::ImportBatchStatus::Complete.as_str().to_string(),
                    )),
                ),
                (
                    "inserted_count",
                    ":inserted",
                    num(result.inserted_count.into()),
                ),
                (
                    "existing_count",
                    ":existing",
                    num(result.existing_count.into()),
                ),
                (
                    "conflict_count",
                    ":conflicts",
                    num(result.conflict_count.into()),
                ),
                (
                    "reconciliation",
                    ":rec",
                    Some(AttributeValue::S(
                        result.reconciliation.as_str().to_string(),
                    )),
                ),
                (
                    "reconciliation_detail",
                    ":rec_detail",
                    result
                        .reconciliation_detail
                        .as_ref()
                        .map(|d| AttributeValue::S(d.clone())),
                ),
                (
                    "completed_at",
                    ":completed_at",
                    num(result.completed_at as i64),
                ),
            ],
        )
        .await
    }

    async fn put_household_raw_rows(&self, rows: &[db::HouseholdRawRow]) -> db::Result<()> {
        let items = rows
            .iter()
            .map(|r| {
                HashMap::from([
                    (
                        "id".to_string(),
                        AttributeValue::S(db::HouseholdRawRow::id_for(&r.batch_id, r.line_no)),
                    ),
                    (
                        "batch_id".to_string(),
                        AttributeValue::S(r.batch_id.clone()),
                    ),
                    (
                        "line_no".to_string(),
                        AttributeValue::N(r.line_no.to_string()),
                    ),
                    (
                        "cells".to_string(),
                        AttributeValue::S(serde_json::to_string(&r.cells).unwrap_or_default()),
                    ),
                ])
            })
            .collect();
        self.batch_put_items("household_raw_row", "put_household_raw_rows", items)
            .await
    }

    async fn list_household_raw_rows(
        &self,
        batch_id: &str,
    ) -> db::Result<Vec<db::HouseholdRawRow>> {
        query_all("list_household_raw_rows", || {
            self.client
                .query()
                .table_name(self.table_name("household_raw_row"))
                .index_name("batch_id-line_no-index")
                .key_condition_expression("batch_id = :batch_id")
                .expression_attribute_values(":batch_id", AttributeValue::S(batch_id.to_string()))
        })
        .await
    }

    async fn get_household_import_keys<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdImportKey>>> {
        self.get_records_consistent("household_import_key", ids)
            .await
    }

    async fn insert_household_txns(&self, txns: &[db::HouseholdTxn]) -> db::Result<bool> {
        if txns.is_empty() {
            return Ok(true);
        }
        if txns.len() > 50 {
            return Err(db::Error::Infrastructure(format!(
                "insert_household_txns: {} transactions in one call (at most 50)",
                txns.len()
            )));
        }
        let mut items = Vec::with_capacity(txns.len() * 2);
        for t in txns {
            let put_txn = Put::builder()
                .table_name(self.table_name("household_txn"))
                .set_item(Some(household_txn_item(t)?))
                .condition_expression("attribute_not_exists(id)")
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            let put_key = Put::builder()
                .table_name(self.table_name("household_import_key"))
                .item("id", AttributeValue::S(t.key_id()))
                .item("txn_id", AttributeValue::S(t.id.clone()))
                .condition_expression("attribute_not_exists(id)")
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            items.push(TransactWriteItem::builder().put(put_txn).build());
            items.push(TransactWriteItem::builder().put(put_key).build());
        }
        self.transact_write("insert_household_txns", items).await
    }

    async fn get_household_txns<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdTxn>>> {
        self.get_records_consistent("household_txn", ids).await
    }

    async fn list_household_txns_by_account(
        &self,
        account_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        self.list_txns_by(
            "account_id-posted_key-index",
            "account_id",
            account_id,
            from,
            to,
            "list_household_txns_by_account",
        )
        .await
    }

    async fn list_household_txns_by_instance(
        &self,
        instance_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        self.list_txns_by(
            "instance_id-posted_key-index",
            "instance_id",
            instance_id,
            from,
            to,
            "list_household_txns_by_instance",
        )
        .await
    }

    async fn list_household_txns_spread_until(
        &self,
        instance_id: &str,
        from: &str,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        query_all("list_household_txns_spread_until", || {
            self.client
                .query()
                .table_name(self.table_name("household_txn"))
                .index_name("instance_id-spread_end-index")
                .key_condition_expression("instance_id = :i AND spread_end >= :from")
                .expression_attribute_values(":i", AttributeValue::S(instance_id.to_string()))
                .expression_attribute_values(":from", AttributeValue::S(from.to_string()))
        })
        .await
    }

    async fn put_household_conflicts(&self, conflicts: &[db::HouseholdConflict]) -> db::Result<()> {
        self.ensure_writable()?;
        for c in conflicts {
            let resp = self
                .client
                .put_item()
                .table_name(self.table_name("household_conflict"))
                .set_item(Some(household_conflict_item(c)))
                .condition_expression("attribute_not_exists(id)")
                .return_consumed_capacity(ReturnConsumedCapacity::Total)
                .send()
                .await;
            match resp {
                Ok(r) => record_capacity(
                    "put_household_conflicts",
                    r.consumed_capacity(),
                    CapKind::Write,
                ),
                Err(SdkError::ServiceError(ref se))
                    if se.err().is_conditional_check_failed_exception() => {}
                Err(e) => return Err(db::Error::Infrastructure(sdk_err_msg(e))),
            }
        }
        Ok(())
    }

    async fn get_household_conflicts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdConflict>>> {
        self.get_records_consistent("household_conflict", ids).await
    }

    async fn list_household_conflicts_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdConflict>> {
        query_all("list_household_conflicts_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("household_conflict"))
                .index_name("instance_id-created_at-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
                .scan_index_forward(false)
        })
        .await
    }

    async fn resolve_household_conflict(
        &self,
        id: &str,
        resolution: db::ConflictResolution,
        resolved_by_user_id: Option<&str>,
        insert: &[db::HouseholdTxn],
        supersede_ids: &[String],
    ) -> db::Result<bool> {
        let actions = 1 + insert.len() * 2 + supersede_ids.len();
        if actions > 100 {
            return Err(db::Error::Infrastructure(format!(
                "resolving conflict {id} needs {actions} writes (at most 100 in one transaction)"
            )));
        }
        let now = crate::clock::now_sec().to_string();
        let mut set = "SET resolution = :r, resolved_at = :now".to_string();
        let mut conflict = Update::builder()
            .table_name(self.table_name("household_conflict"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id) AND attribute_not_exists(resolution)")
            .expression_attribute_values(":r", AttributeValue::S(resolution.as_str().to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.clone()));
        if let Some(u) = resolved_by_user_id {
            set.push_str(", resolved_by_user_id = :u");
            conflict = conflict.expression_attribute_values(":u", AttributeValue::S(u.to_string()));
        }
        let conflict = conflict
            .update_expression(set)
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let mut items = vec![TransactWriteItem::builder().update(conflict).build()];
        for t in insert {
            let put_txn = Put::builder()
                .table_name(self.table_name("household_txn"))
                .set_item(Some(household_txn_item(t)?))
                .condition_expression("attribute_not_exists(id)")
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            let put_key = Put::builder()
                .table_name(self.table_name("household_import_key"))
                .item("id", AttributeValue::S(t.key_id()))
                .item("txn_id", AttributeValue::S(t.id.clone()))
                .condition_expression("attribute_not_exists(id)")
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            items.push(TransactWriteItem::builder().put(put_txn).build());
            items.push(TransactWriteItem::builder().put(put_key).build());
        }
        for txn_id in supersede_ids {
            let update = Update::builder()
                .table_name(self.table_name("household_txn"))
                .key("id", AttributeValue::S(txn_id.clone()))
                .update_expression("SET superseded_at = :now, superseded_by = :c")
                .condition_expression(
                    "attribute_exists(id) AND attribute_not_exists(superseded_at)",
                )
                .expression_attribute_values(":now", AttributeValue::N(now.clone()))
                .expression_attribute_values(":c", AttributeValue::S(id.to_string()))
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            items.push(TransactWriteItem::builder().update(update).build());
        }
        self.transact_write("resolve_household_conflict", items)
            .await
    }

    async fn list_household_provisional_txns(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        query_all("list_household_provisional_txns", || {
            self.client
                .query()
                .table_name(self.table_name("household_txn"))
                .index_name("instance_id-provisional_key-index")
                .key_condition_expression("instance_id = :i")
                .expression_attribute_values(":i", AttributeValue::S(instance_id.to_string()))
        })
        .await
    }

    async fn void_household_provisional(
        &self,
        id: &str,
        at: u64,
        reason: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("household_txn"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(provisional_key)")
            .expression_attribute_values(":at", AttributeValue::N(at.to_string()));
        req = match reason {
            Some(r) => req
                .update_expression(
                    "SET superseded_at = :at, voided_at = :at, void_reason = :reason \
                     REMOVE provisional_key",
                )
                .expression_attribute_values(":reason", AttributeValue::S(r.to_string())),
            None => req.update_expression(
                "SET superseded_at = :at, voided_at = :at REMOVE provisional_key",
            ),
        };
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("void_household_provisional", resp)
    }

    async fn update_household_provisional(&self, w: &db::ProvisionalEditWrite) -> db::Result<bool> {
        let str_ = |v: &str| AttributeValue::S(v.to_string());
        let t = &w.txn;
        let mut sets = vec![
            "posted_date = :pd",
            "posted_key = :pk",
            "provisional_key = :pk",
            "amount_cents = :amt",
            "#ccy = :ccy",
            "raw_description = :rd",
            "description_norm = :dn",
        ];
        let mut removes = Vec::new();
        let mut values = vec![
            (":pd", str_(&t.posted_date)),
            (":pk", str_(&t.posted_key)),
            (":amt", AttributeValue::N(t.amount_cents.to_string())),
            (":ccy", str_(&t.currency)),
            (":rd", str_(&t.raw_description)),
            (":dn", str_(&t.description_norm)),
        ];
        // An account is only ever set here, never cleared: absent stays absent.
        match &t.account_id {
            Some(a) => {
                sets.push("expected_account_id = :acct");
                values.push((":acct", str_(a)));
            }
            None => removes.push("expected_account_id"),
        }
        let [update, event] = self.enrichment_write_items(
            &db::TxnEnrichmentWrite {
                txn_id: t.id.clone(),
                expected_version: w.expected_version,
                enrichment: t.enrichment.clone(),
                event: w.event.clone(),
            },
            &EnrichmentExtras {
                names: vec![("#ccy", "currency")],
                sets,
                removes,
                values,
                // Still open: a matched or voided one has no `provisional_key`.
                condition: Some("attribute_exists(provisional_key)"),
            },
        )?;
        self.transact_write("update_household_provisional", vec![update, event])
            .await
    }

    async fn match_household_provisional(&self, w: &db::ProvisionalMatchWrite) -> db::Result<bool> {
        let str_ = |v: &str| AttributeValue::S(v.to_string());
        let matched = w.matched.as_ref().ok_or_else(|| {
            db::Error::Infrastructure("match_household_provisional: no match record".into())
        })?;
        let record =
            serde_json::to_string(matched).map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let mut items: Vec<TransactWriteItem> = self
            .enrichment_write_items(
                &w.bank,
                &EnrichmentExtras {
                    names: Vec::new(),
                    sets: vec!["provisional_match = :pm"],
                    removes: Vec::new(),
                    values: vec![(":pm", str_(&record))],
                    condition: Some(
                        "attribute_not_exists(provisional_match) \
                         AND attribute_not_exists(superseded_at) \
                         AND attribute_not_exists(origin)",
                    ),
                },
            )?
            .into();
        let provisional = Update::builder()
            .table_name(self.table_name("household_txn"))
            .key("id", str_(&w.provisional_txn_id))
            .condition_expression("attribute_exists(provisional_key)")
            .update_expression(
                "SET superseded_at = :at, matched_txn_id = :bank REMOVE provisional_key",
            )
            .expression_attribute_values(":at", AttributeValue::N(w.at.to_string()))
            .expression_attribute_values(":bank", str_(&w.bank.txn_id))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        items.push(TransactWriteItem::builder().update(provisional).build());
        for id in &w.receipt_ids {
            items.push(self.receipt_move_item(
                id,
                &w.provisional_txn_id,
                &w.bank.txn_id,
                Some(&w.provisional_txn_id),
            )?);
        }
        self.transact_write("match_household_provisional", items)
            .await
    }

    async fn unmatch_household_provisional(
        &self,
        w: &db::ProvisionalMatchWrite,
    ) -> db::Result<bool> {
        let str_ = |v: &str| AttributeValue::S(v.to_string());
        let mut items: Vec<TransactWriteItem> = self
            .enrichment_write_items(
                &w.bank,
                &EnrichmentExtras {
                    names: Vec::new(),
                    sets: Vec::new(),
                    removes: vec!["provisional_match"],
                    values: Vec::new(),
                    condition: Some("attribute_exists(provisional_match)"),
                },
            )?
            .into();
        let provisional = Update::builder()
            .table_name(self.table_name("household_txn"))
            .key("id", str_(&w.provisional_txn_id))
            .condition_expression("matched_txn_id = :bank")
            .update_expression("SET provisional_key = :key REMOVE superseded_at, matched_txn_id")
            .expression_attribute_values(":bank", str_(&w.bank.txn_id))
            .expression_attribute_values(":key", str_(&w.provisional_posted_key))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        items.push(TransactWriteItem::builder().update(provisional).build());
        for id in &w.receipt_ids {
            items.push(self.receipt_move_item(id, &w.bank.txn_id, &w.provisional_txn_id, None)?);
        }
        self.transact_write("unmatch_household_provisional", items)
            .await
    }

    async fn household_txn_neighbour(
        &self,
        account_id: &str,
        date: &str,
        which: db::Neighbour,
    ) -> db::Result<Option<db::HouseholdTxn>> {
        // posted_key is `{date}#{seq}`: everything dated before `date` sorts
        // below the bare date, everything after above `{date}~` ('~' > '#').
        let (condition, bound, forward) = match which {
            db::Neighbour::Before => (
                "account_id = :a AND posted_key < :k",
                date.to_string(),
                false,
            ),
            db::Neighbour::After => (
                "account_id = :a AND posted_key > :k",
                format!("{date}~"),
                true,
            ),
        };
        // Superseded rows are skipped, so read a few at a time until one isn't.
        let mut start: Option<HashMap<String, AttributeValue>> = None;
        loop {
            let resp = self
                .client
                .query()
                .table_name(self.table_name("household_txn"))
                .index_name("account_id-posted_key-index")
                .key_condition_expression(condition)
                .expression_attribute_values(":a", AttributeValue::S(account_id.to_string()))
                .expression_attribute_values(":k", AttributeValue::S(bound.clone()))
                .scan_index_forward(forward)
                .limit(5)
                .set_exclusive_start_key(start.take())
                .return_consumed_capacity(ReturnConsumedCapacity::Total)
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity(
                "household_txn_neighbour",
                resp.consumed_capacity(),
                CapKind::Read,
            );
            let next = resp.last_evaluated_key.clone();
            let found = hydrate_items::<db::HouseholdTxn>(resp.items)?
                .into_iter()
                .find(|t| t.superseded_at.is_none());
            if found.is_some() || next.is_none() {
                return Ok(found);
            }
            start = next;
        }
    }

    // ── household enrichment ──────────────────────────────────────────────

    async fn update_household_txn_enrichment(
        &self,
        txn_id: &str,
        expected_version: u32,
        enrichment: &db::TxnEnrichment,
        event: &db::HouseholdEnrichmentEvent,
    ) -> db::Result<bool> {
        self.update_household_txn_enrichments(&[db::TxnEnrichmentWrite {
            txn_id: txn_id.to_string(),
            expected_version,
            enrichment: enrichment.clone(),
            event: event.clone(),
        }])
        .await
    }

    async fn rewrite_household_txn_enrichment(
        &self,
        txn_id: &str,
        expected_version: u32,
        enrichment: &db::TxnEnrichment,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("household_txn"))
            .key("id", AttributeValue::S(txn_id.to_string()))
            .expression_attribute_values(
                ":next",
                AttributeValue::N((expected_version + 1).to_string()),
            );
        let (expression, values) = enrichment_update(enrichment)?;
        req = req.update_expression(expression);
        for (name, value) in values {
            req = req.expression_attribute_values(name, value);
        }
        req = if expected_version == 0 {
            req.condition_expression(
                "attribute_exists(id) AND attribute_not_exists(enrichment_version)",
            )
        } else {
            req.condition_expression("enrichment_version = :cur")
                .expression_attribute_values(
                    ":cur",
                    AttributeValue::N(expected_version.to_string()),
                )
        };
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("rewrite_household_txn_enrichment", resp)
    }

    async fn update_household_txn_enrichments(
        &self,
        writes: &[db::TxnEnrichmentWrite],
    ) -> db::Result<bool> {
        let mut items = Vec::with_capacity(writes.len() * 2);
        for w in writes {
            items.extend(self.enrichment_write_items(w, &EnrichmentExtras::default())?);
        }
        self.transact_write("update_household_txn_enrichments", items)
            .await
    }

    async fn list_household_enrichment_events(
        &self,
        txn_id: &str,
    ) -> db::Result<Vec<db::HouseholdEnrichmentEvent>> {
        query_all("list_household_enrichment_events", || {
            self.client
                .query()
                .table_name(self.table_name("household_enrichment_event"))
                .index_name("txn_id-created_at-index")
                .key_condition_expression("txn_id = :txn_id")
                .expression_attribute_values(":txn_id", AttributeValue::S(txn_id.to_string()))
                .scan_index_forward(false)
        })
        .await
    }

    async fn create_household_merchant(
        &self,
        instance_id: &str,
        name: &str,
    ) -> db::Result<db::HouseholdMerchant> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let item = self.new_row_item(
            &id,
            instance_id,
            now,
            vec![("#n", ":name", Some(AttributeValue::S(name.to_string())))],
        );
        self.put_new_row("household_merchant", "create_household_merchant", item)
            .await?;
        Ok(db::HouseholdMerchant {
            id,
            instance_id: instance_id.to_string(),
            name: name.to_string(),
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_household_merchants<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdMerchant>>> {
        self.get_records("household_merchant", ids).await
    }

    async fn list_household_merchants_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdMerchant>> {
        self.list_by_instance(
            "household_merchant",
            "list_household_merchants_by_instance",
            instance_id,
        )
        .await
    }

    async fn update_household_merchant(&self, id: &str, name: &str) -> db::Result<()> {
        self.replace_row_attributes(
            "household_merchant",
            "update_household_merchant",
            id,
            "HouseholdMerchant",
            vec![("#n", ":name", Some(AttributeValue::S(name.to_string())))],
        )
        .await
    }

    async fn create_household_rule(
        &self,
        instance_id: &str,
        fields: &db::HouseholdRuleFields,
    ) -> db::Result<db::HouseholdRule> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let item = self.new_row_item(&id, instance_id, now, household_rule_attributes(fields));
        self.put_new_row("household_rule", "create_household_rule", item)
            .await?;
        Ok(db::HouseholdRule {
            id,
            instance_id: instance_id.to_string(),
            fields: fields.clone(),
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_household_rules<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdRule>>> {
        self.get_records("household_rule", ids).await
    }

    async fn list_household_rules_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdRule>> {
        self.list_by_instance(
            "household_rule",
            "list_household_rules_by_instance",
            instance_id,
        )
        .await
    }

    async fn update_household_rule(
        &self,
        id: &str,
        fields: &db::HouseholdRuleFields,
    ) -> db::Result<()> {
        self.replace_row_attributes(
            "household_rule",
            "update_household_rule",
            id,
            "HouseholdRule",
            household_rule_attributes(fields),
        )
        .await
    }

    // ── household_balance_check ───────────────────────────────────────────

    async fn put_household_balance_check(&self, c: &db::HouseholdBalanceCheck) -> db::Result<()> {
        self.ensure_writable()?;
        let str_ = |v: &str| AttributeValue::S(v.to_string());
        let mut item = HashMap::from([
            ("id".to_string(), str_(&c.id)),
            ("instance_id".to_string(), str_(&c.instance_id)),
            ("account_id".to_string(), str_(&c.account_id)),
            ("date".to_string(), str_(&c.date)),
            (
                "balance_cents".to_string(),
                AttributeValue::N(c.balance_cents.to_string()),
            ),
            (
                "created_at".to_string(),
                AttributeValue::N(c.created_at.to_string()),
            ),
        ]);
        if let Some(n) = &c.note {
            item.insert("note".to_string(), str_(n));
        }
        if let Some(u) = &c.recorded_by_user_id {
            item.insert("recorded_by_user_id".to_string(), str_(u));
        }
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("household_balance_check"))
            .set_item(Some(item))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "put_household_balance_check",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(())
    }

    async fn get_household_balance_checks<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdBalanceCheck>>> {
        self.get_records_consistent("household_balance_check", ids)
            .await
    }

    async fn list_household_balance_checks_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdBalanceCheck>> {
        query_all("list_household_balance_checks_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("household_balance_check"))
                .index_name("instance_id-date-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    async fn delete_household_balance_check(&self, id: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("household_balance_check"))
            .key("id", AttributeValue::S(id.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    // ── household_holding ─────────────────────────────────────────────────

    async fn save_household_holdings(&self, holdings: &[db::HouseholdHolding]) -> db::Result<bool> {
        let mut items = Vec::with_capacity(holdings.len());
        for h in holdings {
            let put = Put::builder()
                .table_name(self.table_name("household_holding"))
                .set_item(Some(household_holding_item(h)?));
            let put = if h.version <= 1 {
                put.condition_expression("attribute_not_exists(id)")
            } else {
                put.condition_expression("#v = :previous")
                    .expression_attribute_names("#v", "version")
                    .expression_attribute_values(
                        ":previous",
                        AttributeValue::N((h.version - 1).to_string()),
                    )
            };
            let put = put
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            items.push(TransactWriteItem::builder().put(put).build());
        }
        self.transact_write("save_household_holdings", items).await
    }

    async fn get_household_holdings<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdHolding>>> {
        self.get_records_consistent("household_holding", ids).await
    }

    async fn list_household_holdings_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdHolding>> {
        self.list_by_instance(
            "household_holding",
            "list_household_holdings_by_instance",
            instance_id,
        )
        .await
    }

    async fn delete_household_holding(&self, id: &str, version: u64) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("household_holding"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("#v = :version")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":version", AttributeValue::N(version.to_string()))
            .send()
            .await;
        match resp {
            Ok(_) => Ok(true),
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    // ── household receipts ────────────────────────────────────────────────

    async fn put_household_receipt(&self, r: &db::HouseholdReceipt) -> db::Result<()> {
        self.ensure_writable()?;
        let s = |v: &str| Some(AttributeValue::S(v.to_string()));
        let mut attrs = vec![("txn_id", ":txn_id", s(&r.txn_id))];
        attrs.extend(receipt_detail_attributes(&r.details));
        if let Some(f) = &r.file {
            attrs.push(("s3_key", ":s3_key", s(&f.s3_key)));
            attrs.push(("filename", ":filename", s(&f.filename)));
            attrs.push(("content_type", ":content_type", s(&f.content_type)));
            attrs.push(("size", ":size", Some(AttributeValue::N(f.size.to_string()))));
        }
        attrs.push((
            "created_by_user_id",
            ":created_by",
            r.created_by_user_id.as_deref().and_then(s),
        ));
        attrs.push((
            "origin_txn_id",
            ":origin",
            r.origin_txn_id.as_deref().and_then(s),
        ));
        let item = self.new_row_item(&r.id, &r.instance_id, r.created_at, attrs);
        self.put_new_row("household_receipt", "put_household_receipt", item)
            .await
    }

    async fn get_household_receipts<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdReceipt>>> {
        self.get_records_consistent("household_receipt", ids).await
    }

    async fn list_household_receipts_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdReceipt>> {
        query_all("list_household_receipts_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("household_receipt"))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :i")
                .expression_attribute_values(":i", AttributeValue::S(instance_id.to_string()))
        })
        .await
    }

    async fn list_household_receipt_txn_ids(&self, instance_id: &str) -> db::Result<Vec<String>> {
        Ok(self
            .list_household_receipts_by_instance(instance_id)
            .await?
            .into_iter()
            .filter(|r| r.removed_at.is_none())
            .map(|r| r.txn_id)
            .collect())
    }

    async fn list_household_receipts_by_txn(
        &self,
        txn_id: &str,
    ) -> db::Result<Vec<db::HouseholdReceipt>> {
        let mut receipts: Vec<db::HouseholdReceipt> =
            query_all("list_household_receipts_by_txn", || {
                self.client
                    .query()
                    .table_name(self.table_name("household_receipt"))
                    .index_name("txn_id-index")
                    .key_condition_expression("txn_id = :txn_id")
                    .expression_attribute_values(":txn_id", AttributeValue::S(txn_id.to_string()))
            })
            .await?;
        receipts.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(receipts)
    }

    async fn update_household_receipt_details(
        &self,
        id: &str,
        details: &db::ReceiptDetails,
    ) -> db::Result<()> {
        self.replace_row_attributes(
            "household_receipt",
            "update_household_receipt_details",
            id,
            "HouseholdReceipt",
            receipt_detail_attributes(details),
        )
        .await
    }

    async fn remove_household_receipt(&self, id: &str, removed_at: u64) -> db::Result<()> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("household_receipt"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id)")
            .update_expression("SET removed_at = if_not_exists(removed_at, :at)")
            .expression_attribute_values(":at", AttributeValue::N(removed_at.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| map_update_err(e, format!("HouseholdReceipt {id}")))?;
        record_capacity(
            "remove_household_receipt",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(())
    }

    async fn put_household_receipt_items(
        &self,
        items: &[db::HouseholdReceiptItem],
    ) -> db::Result<()> {
        self.batch_put_items(
            "household_receipt_item",
            "put_household_receipt_items",
            items.iter().map(household_receipt_item_item).collect(),
        )
        .await
    }

    async fn set_household_receipt_items(
        &self,
        receipt: &db::HouseholdReceipt,
        items: &[db::HouseholdReceiptItem],
        total_cents: i64,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        self.put_household_receipt_items(items).await?;
        for line in (items.len() as u32 + 1)..=receipt.item_count {
            self.client
                .delete_item()
                .table_name(self.table_name("household_receipt_item"))
                .key(
                    "id",
                    AttributeValue::S(db::HouseholdReceiptItem::id_for(&receipt.id, line)),
                )
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        }
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("household_receipt"))
            .key("id", AttributeValue::S(receipt.id.clone()))
            .condition_expression("attribute_exists(id)")
            .update_expression(
                "SET item_count = :n, total_cents = :total, updated_at = :updated_at",
            )
            .expression_attribute_values(":n", AttributeValue::N(items.len().to_string()))
            .expression_attribute_values(":total", AttributeValue::N(total_cents.to_string()))
            .expression_attribute_values(
                ":updated_at",
                AttributeValue::N(crate::clock::now_sec().to_string()),
            )
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| map_update_err(e, format!("HouseholdReceipt {}", receipt.id)))?;
        record_capacity(
            "set_household_receipt_items",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(())
    }

    async fn get_household_receipt_items<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdReceiptItem>>> {
        self.get_records_consistent("household_receipt_item", ids)
            .await
    }

    async fn search_household_receipt_items(
        &self,
        instance_id: &str,
        from: &str,
        to: &str,
        tokens: &[String],
    ) -> db::Result<Vec<db::HouseholdReceiptItem>> {
        let filter = (0..tokens.len())
            .map(|i| format!("contains(name_norm, :t{i})"))
            .collect::<Vec<_>>()
            .join(" AND ");
        // `{to}~` sorts after every `{to}#…`.
        let hi = format!("{to}~");
        query_all("search_household_receipt_items", || {
            let mut q = self
                .client
                .query()
                .table_name(self.table_name("household_receipt_item"))
                .index_name("instance_id-date_key-index")
                .key_condition_expression("instance_id = :i AND date_key BETWEEN :lo AND :hi")
                .expression_attribute_values(":i", AttributeValue::S(instance_id.to_string()))
                .expression_attribute_values(":lo", AttributeValue::S(from.to_string()))
                .expression_attribute_values(":hi", AttributeValue::S(hi.clone()));
            if !filter.is_empty() {
                q = q.filter_expression(filter.clone());
            }
            for (i, t) in tokens.iter().enumerate() {
                q = q.expression_attribute_values(format!(":t{i}"), AttributeValue::S(t.clone()));
            }
            q
        })
        .await
    }

    // ── household_fx_rate ─────────────────────────────────────────────────

    async fn put_household_fx_rates(
        &self,
        instance_id: &str,
        pair: &str,
        source: &str,
        rates: &[db::FxRateInput],
    ) -> db::Result<usize> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        // One item per date (a batch rejects duplicate keys); a later entry
        // for a date wins.
        let by_date: std::collections::BTreeMap<&str, &db::FxRateInput> =
            rates.iter().map(|r| (r.date.as_str(), r)).collect();
        let items: Vec<HashMap<String, AttributeValue>> = by_date
            .values()
            .map(|r| {
                HashMap::from([
                    (
                        "id".to_string(),
                        AttributeValue::S(format!("{instance_id}#{pair}#{}", r.date)),
                    ),
                    (
                        "instance_id".to_string(),
                        AttributeValue::S(instance_id.to_string()),
                    ),
                    ("pair".to_string(), AttributeValue::S(pair.to_string())),
                    (
                        "series".to_string(),
                        AttributeValue::S(format!("{instance_id}#{pair}")),
                    ),
                    ("date".to_string(), AttributeValue::S(r.date.clone())),
                    ("rate".to_string(), AttributeValue::S(r.rate.clone())),
                    (
                        "rate_micros".to_string(),
                        AttributeValue::N(r.rate_micros.to_string()),
                    ),
                    ("source".to_string(), AttributeValue::S(source.to_string())),
                    (
                        "imported_at".to_string(),
                        AttributeValue::N(now.to_string()),
                    ),
                ])
            })
            .collect();
        let count = items.len();
        self.batch_put_items("household_fx_rate", "put_household_fx_rates", items)
            .await?;
        Ok(count)
    }

    async fn get_household_fx_rate_on_or_before(
        &self,
        instance_id: &str,
        pair: &str,
        date: &str,
    ) -> db::Result<Option<db::FxRate>> {
        let resp = self
            .client
            .query()
            .table_name(self.table_name("household_fx_rate"))
            .index_name("series-date-index")
            .key_condition_expression("series = :series AND #d <= :date")
            .expression_attribute_names("#d", "date")
            .expression_attribute_values(
                ":series",
                AttributeValue::S(format!("{instance_id}#{pair}")),
            )
            .expression_attribute_values(":date", AttributeValue::S(date.to_string()))
            .scan_index_forward(false)
            .limit(1)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "get_household_fx_rate_on_or_before",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        Ok(hydrate_items::<db::FxRate>(resp.items)?.into_iter().next())
    }

    async fn list_household_fx_rates(
        &self,
        instance_id: &str,
        pair: &str,
        from: &str,
        to: &str,
    ) -> db::Result<Vec<db::FxRate>> {
        query_all("list_household_fx_rates", || {
            self.client
                .query()
                .table_name(self.table_name("household_fx_rate"))
                .index_name("series-date-index")
                .key_condition_expression("series = :series AND #d BETWEEN :from AND :to")
                .expression_attribute_names("#d", "date")
                .expression_attribute_values(
                    ":series",
                    AttributeValue::S(format!("{instance_id}#{pair}")),
                )
                .expression_attribute_values(":from", AttributeValue::S(from.to_string()))
                .expression_attribute_values(":to", AttributeValue::S(to.to_string()))
        })
        .await
    }

    // ── household_event ───────────────────────────────────────────────────

    async fn set_household_events(
        &self,
        instance_id: &str,
        previous: &[db::HouseholdEvent],
        events: &[db::HouseholdEvent],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let to_json = |list: &[db::HouseholdEvent]| -> db::Result<Option<String>> {
            if list.is_empty() {
                return Ok(None);
            }
            serde_json::to_string(list).map(Some).map_err(|e| {
                db::Error::Infrastructure(format!("serializing household_events: {e}"))
            })
        };
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("instance"))
            .key("id", AttributeValue::S(instance_id.to_string()));
        // Compared as strings, as in `set_brands`.
        req = match to_json(previous)? {
            Some(old) => req
                .condition_expression("attribute_exists(id) AND household_events = :old")
                .expression_attribute_values(":old", AttributeValue::S(old)),
            None => req.condition_expression(
                "attribute_exists(id) AND attribute_not_exists(household_events)",
            ),
        };
        req = match to_json(events)? {
            Some(new) => req
                .update_expression("SET household_events = :new")
                .expression_attribute_values(":new", AttributeValue::S(new)),
            None => req.update_expression("REMOVE household_events"),
        };
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_household_events", resp)
    }
}
