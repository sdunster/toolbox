//! DynamoDB backend.
//!
//! This module holds the *generic* half only: connecting, naming tables, the
//! read-only guard, hydrating raw rows into typed records, and the batching/paging
//! machinery ([`Handler::get_records`], [`query_all`], [`scan_all`],
//! [`Handler::scan_page`]). Domain-specific query/write methods land on
//! [`crate::db::Handler`] and are implemented here as later steps add them.
//!
//! **House rule: omit optional attributes, never write `Null`.** An absent
//! attribute means "not set"; writing an explicit `Null` breaks sparse GSIs (an
//! attribute has to be *absent*, not null, for a row to drop out of a GSI that
//! projects it) and complicates hydration. Deleting or clearing an optional value
//! means removing the attribute (`REMOVE` in an update expression), not setting it
//! to null. See `CLAUDE.md`.

use crate::db::{self, HasID};
use crate::request_metrics::METRICS;
use anyhow::anyhow;
use aws_config::meta::region::RegionProviderChain;
use aws_sdk_dynamodb::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_dynamodb::operation::query::builders::QueryFluentBuilder;
use aws_sdk_dynamodb::operation::scan::builders::ScanFluentBuilder;
use aws_sdk_dynamodb::types::{
    ConsumedCapacity, Delete, KeysAndAttributes, Put, PutRequest, ReturnConsumedCapacity,
    ReturnValue, TransactWriteItem, Update, WriteRequest,
};
use aws_sdk_dynamodb::{Client, types::AttributeValue};
use nanoid::nanoid;
use std::collections::HashMap;

const NANOID_ALPHABET: [char; 62] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I',
    'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', 'a', 'b',
    'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's', 't', 'u',
    'v', 'w', 'x', 'y', 'z',
];

/// Turn a failed `UpdateItem` into a [`db::Error`], recognizing the
/// `condition_expression("attribute_exists(id)")` failure every update method
/// below uses to distinguish "this row doesn't exist" from an infrastructure
/// error — otherwise both look identical to the caller.
fn map_update_err(
    e: SdkError<aws_sdk_dynamodb::operation::update_item::UpdateItemError>,
    not_found_msg: String,
) -> db::Error {
    if let SdkError::ServiceError(ref se) = e
        && se.err().is_conditional_check_failed_exception()
    {
        return db::Error::NotFound(not_found_msg);
    }
    db::Error::Infrastructure(sdk_err_msg(e))
}

/// Extract the most useful info from a DynamoDB SdkError.
/// `{}` just prints "service error"; `{:?}` dumps raw HTTP responses.
/// This gives the DynamoDB error code + message for service errors, or the variant
/// name for infrastructure errors (dispatch failure, timeout, etc.).
fn sdk_err_msg<E: ProvideErrorMetadata>(e: SdkError<E>) -> String {
    match (e.code(), e.message()) {
        (Some(code), Some(msg)) => format!("{code}: {msg}"),
        (Some(code), None) => code.to_string(),
        (None, Some(msg)) => msg.to_string(),
        (None, None) => format!("{e}"),
    }
}

/// Generate a new unique ID for DB entities: a 12-char nanoid over a fixed
/// alphanumeric alphabet.
///
/// <https://alex7kom.github.io/nano-nanoid-cc/?alphabet=0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz&size=12&speed=1000&speedUnit=hour>
pub fn new_id() -> String {
    nanoid!(12, &NANOID_ALPHABET)
}

/// A raw DynamoDB row, with typed accessors that turn "wrong type" and
/// "missing/present" into `Result`/`Option` instead of panics.
#[derive(Clone, Debug, PartialEq)]
pub struct Item(HashMap<String, AttributeValue>);

impl Item {
    /// The item's primary key.
    ///
    /// A row with no `id`, or an `id` that is not a string, is corrupt rather than
    /// merely unexpected — but it is still just one bad row, so this reports a
    /// hydration error and leaves the rest of the table readable.
    pub fn id(&self) -> HydrationResult<String> {
        let value = self
            .0
            .get("id")
            .ok_or_else(|| anyhow!("Encountered an item with a missing id field"))?;
        let id = value
            .as_s()
            .map_err(|_| anyhow!("Encountered an item with an ID that is not a string"))?;
        Ok(id.to_string())
    }

    /// True if the attribute is present at all, regardless of type. Used for
    /// presence-marker attributes (like `ticket`'s `instance_visible`) that encode
    /// state by existence.
    pub fn has_field(&self, field: &str) -> bool {
        self.0.contains_key(field)
    }

    pub fn string_field(&self, field: &str) -> anyhow::Result<Option<String>> {
        if let Some(v) = self.0.get(field) {
            match v {
                AttributeValue::S(s) => Ok(Some(s.to_owned())),
                AttributeValue::Null(_) => Ok(None),
                _ => Err(anyhow!("Item had string field of wrong type: {}", field)),
            }
        } else {
            Ok(None)
        }
    }

    pub fn i64_field(&self, field: &str) -> anyhow::Result<Option<i64>> {
        if let Some(v) = self.0.get(field) {
            if let Ok(n) = v.as_n() {
                if let Ok(n) = n.parse::<i64>() {
                    Ok(Some(n))
                } else {
                    Err(anyhow!("Item had unparseable number field: {}", field))
                }
            } else {
                Err(anyhow!("Item had number field of wrong type: {}", field))
            }
        } else {
            Ok(None)
        }
    }

    pub fn bool_field(&self, field: &str) -> anyhow::Result<Option<bool>> {
        if let Some(v) = self.0.get(field) {
            if let Ok(b) = v.as_bool() {
                Ok(Some(*b))
            } else {
                Err(anyhow!("Item had bool field of wrong type: {}", field))
            }
        } else {
            Ok(None)
        }
    }

    /// Get a string set field, erroring if it is of the wrong type. If missing (or
    /// `Null`), returns an empty `Vec` — a String Set can't itself be empty in
    /// DynamoDB, so an empty set is always represented by the attribute's absence.
    pub fn string_set_field(&self, field: &str) -> anyhow::Result<Vec<String>> {
        if let Some(v) = self.0.get(field) {
            if let Ok(ss) = v.as_ss() {
                Ok(ss.to_owned())
            } else if v.as_null().is_ok() {
                Ok(vec![])
            } else {
                Err(anyhow!(
                    "Item had string set/null field of wrong type: {}",
                    field
                ))
            }
        } else {
            Ok(vec![])
        }
    }

    /// `ticket_message.attachments`: a list of `{s3_key, filename,
    /// content_type, size}` maps. Missing is empty — no write path in this
    /// step ever populates this (see [`db::Attachment`]'s doc comment), but
    /// the parser is written correctly now so a future (step 7) write doesn't
    /// need a matching hydration change.
    pub fn attachment_list_field(&self, field: &str) -> anyhow::Result<Vec<db::Attachment>> {
        let Some(v) = self.0.get(field) else {
            return Ok(vec![]);
        };
        let list = v
            .as_l()
            .map_err(|_| anyhow!("Item had attachments field of wrong type: {}", field))?;
        list.iter()
            .map(|entry| {
                let m = entry
                    .as_m()
                    .map_err(|_| anyhow!("attachments entry in {} is not a map", field))?;
                let item = Item(m.clone());
                Ok(db::Attachment {
                    s3_key: item
                        .string_field("s3_key")?
                        .ok_or_else(|| anyhow!("attachment missing s3_key"))?,
                    filename: item
                        .string_field("filename")?
                        .ok_or_else(|| anyhow!("attachment missing filename"))?,
                    content_type: item
                        .string_field("content_type")?
                        .ok_or_else(|| anyhow!("attachment missing content_type"))?,
                    size: item
                        .i64_field("size")?
                        .ok_or_else(|| anyhow!("attachment missing size"))?
                        as u64,
                })
            })
            .collect()
    }
}

impl TryInto<db::User> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::User, Self::Error> {
        Ok(db::User {
            id: self.id()?,
            email: self
                .string_field("email")?
                .ok_or_else(|| anyhow!("User missing email"))?,
            name: self.string_field("name")?.unwrap_or_default(),
            enabled: self.bool_field("enabled")?.unwrap_or(false),
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("User missing created_at"))? as u64,
            access_time: self.i64_field("access_time")?.map(|i| i as u64),
            superuser: self.bool_field("superuser")?.unwrap_or(false),
        })
    }
}

impl TryInto<db::LoginCode> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::LoginCode, Self::Error> {
        Ok(db::LoginCode {
            email: self
                .string_field("email")?
                .ok_or_else(|| anyhow!("LoginCode missing email"))?,
            code_hash: self
                .string_field("code_hash")?
                .ok_or_else(|| anyhow!("LoginCode missing code_hash"))?,
            expires_at: self
                .i64_field("expires_at")?
                .ok_or_else(|| anyhow!("LoginCode missing expires_at"))?
                as u64,
            attempts: self.i64_field("attempts")?.unwrap_or(0) as u64,
            last_sent_at: self
                .i64_field("last_sent_at")?
                .ok_or_else(|| anyhow!("LoginCode missing last_sent_at"))?
                as u64,
        })
    }
}

impl TryInto<db::UserToken> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::UserToken, Self::Error> {
        Ok(db::UserToken {
            id: self.id()?,
            token_hash: self
                .string_field("token_hash")?
                .ok_or_else(|| anyhow!("UserToken missing token_hash"))?,
            user_id: self
                .string_field("user_id")?
                .ok_or_else(|| anyhow!("UserToken missing user_id"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("UserToken missing created_at"))?
                as u64,
            expires_at: self
                .i64_field("expires_at")?
                .ok_or_else(|| anyhow!("UserToken missing expires_at"))?
                as u64,
            last_used_at: self.i64_field("last_used_at")?.map(|i| i as u64),
        })
    }
}

impl TryInto<db::OAuthGrant> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::OAuthGrant, Self::Error> {
        Ok(db::OAuthGrant {
            id: self.id()?,
            user_id: self
                .string_field("user_id")?
                .ok_or_else(|| anyhow!("OAuthGrant missing user_id"))?,
            client_id: self
                .string_field("client_id")?
                .ok_or_else(|| anyhow!("OAuthGrant missing client_id"))?,
            client_name: self.string_field("client_name")?.unwrap_or_default(),
            redirect_uri: self
                .string_field("redirect_uri")?
                .ok_or_else(|| anyhow!("OAuthGrant missing redirect_uri"))?,
            resource: self
                .string_field("resource")?
                .ok_or_else(|| anyhow!("OAuthGrant missing resource"))?,
            scope: self
                .string_field("scope")?
                .ok_or_else(|| anyhow!("OAuthGrant missing scope"))?,
            access_token_hash: self
                .string_field("access_token_hash")?
                .ok_or_else(|| anyhow!("OAuthGrant missing access_token_hash"))?,
            access_expires_at: self
                .i64_field("access_expires_at")?
                .ok_or_else(|| anyhow!("OAuthGrant missing access_expires_at"))?
                as u64,
            refresh_token_hash: self
                .string_field("refresh_token_hash")?
                .ok_or_else(|| anyhow!("OAuthGrant missing refresh_token_hash"))?,
            refresh_expires_at: self
                .i64_field("refresh_expires_at")?
                .ok_or_else(|| anyhow!("OAuthGrant missing refresh_expires_at"))?
                as u64,
            expires_at: self
                .i64_field("expires_at")?
                .ok_or_else(|| anyhow!("OAuthGrant missing expires_at"))?
                as u64,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("OAuthGrant missing created_at"))?
                as u64,
            last_used_at: self.i64_field("last_used_at")?.map(|i| i as u64),
            // A String Set can't be empty, so absent is the only "no limit".
            instance_ids: if self.has_field("instance_ids") {
                Some(self.string_set_field("instance_ids")?)
            } else {
                None
            },
            read_only: self.bool_field("read_only")?.unwrap_or(false),
        })
    }
}

impl TryInto<db::ApiToken> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::ApiToken, Self::Error> {
        Ok(db::ApiToken {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("ApiToken missing instance_id"))?,
            name: self
                .string_field("name")?
                .ok_or_else(|| anyhow!("ApiToken missing name"))?,
            token_hash: self
                .string_field("token_hash")?
                .ok_or_else(|| anyhow!("ApiToken missing token_hash"))?,
            enabled: self
                .bool_field("enabled")?
                .ok_or_else(|| anyhow!("ApiToken missing enabled"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("ApiToken missing created_at"))?
                as u64,
            created_by_user_id: self
                .string_field("created_by_user_id")?
                .ok_or_else(|| anyhow!("ApiToken missing created_by_user_id"))?,
            last_used_at: self.i64_field("last_used_at")?.map(|i| i as u64),
        })
    }
}

impl TryInto<db::EmailSuppression> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::EmailSuppression, Self::Error> {
        let reason_str = self
            .string_field("reason")?
            .ok_or_else(|| anyhow!("EmailSuppression missing reason"))?;
        let suppressed_at = self
            .i64_field("suppressed_at")?
            .ok_or_else(|| anyhow!("EmailSuppression missing suppressed_at"))?
            as u64;
        Ok(db::EmailSuppression {
            email: self.id()?,
            reason: db::SuppressionReason::parse(&reason_str)
                .ok_or_else(|| anyhow!("EmailSuppression has unknown reason {reason_str:?}"))?,
            detail: self.string_field("detail")?,
            suppressed_at,
            last_event_at: self
                .i64_field("last_event_at")?
                .map(|i| i as u64)
                .unwrap_or(suppressed_at),
            event_count: self
                .i64_field("event_count")?
                .map(|i| i as u64)
                .unwrap_or(1),
        })
    }
}

impl TryInto<db::WebauthnCredential> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::WebauthnCredential, Self::Error> {
        Ok(db::WebauthnCredential {
            id: self.id()?,
            user_id: self
                .string_field("user_id")?
                .ok_or_else(|| anyhow!("WebauthnCredential missing user_id"))?,
            name: self
                .string_field("name")?
                .ok_or_else(|| anyhow!("WebauthnCredential missing name"))?,
            passkey_json: self
                .string_field("passkey")?
                .ok_or_else(|| anyhow!("WebauthnCredential missing passkey_json"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("WebauthnCredential missing created_at"))?
                as u64,
            last_used_at: self.i64_field("last_used_at")?.map(|i| i as u64),
        })
    }
}

impl TryInto<db::Instance> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Instance, Self::Error> {
        let kind = match self.string_field("kind")? {
            None => db::InstanceKind::Support,
            Some(s) => db::InstanceKind::parse(&s)
                .ok_or_else(|| anyhow!("Instance has unrecognized kind: {s}"))?,
        };
        Ok(db::Instance {
            id: self.id()?,
            name: self
                .string_field("name")?
                .ok_or_else(|| anyhow!("Instance missing name"))?,
            slug: self
                .string_field("slug")?
                .ok_or_else(|| anyhow!("Instance missing slug"))?,
            kind,
            public_submission_enabled: self
                .bool_field("public_submission_enabled")?
                .unwrap_or(false),
            from_name: self.string_field("from_name")?.unwrap_or_default(),
            signature: self.string_field("signature")?.unwrap_or_default(),
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Instance missing created_at"))?
                as u64,
            deleted: self.bool_field("deleted")?.unwrap_or(false),
            business_name: self.string_field("business_name")?,
            business_abn: self.string_field("business_abn")?,
            business_address: self.string_field("business_address")?,
            business_phone: self.string_field("business_phone")?,
            business_email: self.string_field("business_email")?,
            payment_details: self.string_field("payment_details")?,
            gst_registered: self.bool_field("gst_registered")?.unwrap_or(false),
            currency: self.string_field("currency")?,
            payment_terms_days: self.i64_field("payment_terms_days")?.map(|d| d as u32),
            broadcast_senders: match self.string_field("broadcast_senders")? {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow!("Instance has corrupt broadcast_senders: {e}"))?,
                None => Vec::new(),
            },
            brands: match self.string_field("brands")? {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow!("Instance has corrupt brands: {e}"))?,
                None => Vec::new(),
            },
            household_events: match self.string_field("household_events")? {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow!("Instance has corrupt household_events: {e}"))?,
                None => Vec::new(),
            },
            number_format: db::NumberFormat {
                invoice_prefix: self.string_field("invoice_number_prefix")?,
                credit_note_prefix: self.string_field("credit_note_number_prefix")?,
                padding: self.i64_field("number_padding")?.map(|p| p as u32),
            },
        })
    }
}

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

impl TryInto<db::Client> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Client, Self::Error> {
        Ok(db::Client {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Client missing instance_id"))?,
            fields: db::ClientFields {
                name: self
                    .string_field("name")?
                    .ok_or_else(|| anyhow!("Client missing name"))?,
                abn: self.string_field("abn")?,
                address: self.string_field("address")?,
                email: self.string_field("email")?,
                payment_terms_days: self.i64_field("payment_terms_days")?.map(|d| d as u32),
            },
            archived: self.bool_field("archived")?.unwrap_or(false),
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Client missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Client missing updated_at"))?
                as u64,
        })
    }
}

impl TryInto<db::InboundAddress> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::InboundAddress, Self::Error> {
        let address = self
            .string_field("address")?
            .ok_or_else(|| anyhow!("InboundAddress missing address"))?;
        let kind_str = self
            .string_field("kind")?
            .ok_or_else(|| anyhow!("InboundAddress missing kind"))?;
        let kind = db::AddressKind::parse(&kind_str)
            .ok_or_else(|| anyhow!("InboundAddress has unrecognized kind: {kind_str}"))?;
        Ok(db::InboundAddress {
            address,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("InboundAddress missing instance_id"))?,
            kind,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("InboundAddress missing created_at"))?
                as u64,
        })
    }
}

impl TryInto<db::Membership> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Membership, Self::Error> {
        let role_str = self
            .string_field("role")?
            .ok_or_else(|| anyhow!("Membership missing role"))?;
        let role = db::MembershipRole::parse(&role_str)
            .ok_or_else(|| anyhow!("Membership has unrecognized role: {role_str}"))?;
        let defaults = db::NotificationSettings::default();
        Ok(db::Membership {
            id: self.id()?,
            user_id: self
                .string_field("user_id")?
                .ok_or_else(|| anyhow!("Membership missing user_id"))?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Membership missing instance_id"))?,
            role,
            // Each attribute is absent unless it was ever explicitly written
            // (`updateNotificationSettings`) — absent means "use the
            // default", per `db::NotificationSettings`'s doc comment. Once
            // written it holds an explicit `true` or `false`; `Bool`
            // hydration errors (not silently defaults) on the wrong type,
            // same as every other bool field here.
            notification_settings: db::NotificationSettings {
                new_ticket: self
                    .bool_field("notify_new_ticket")?
                    .unwrap_or(defaults.new_ticket),
                assigned_to_me: self
                    .bool_field("notify_assigned_to_me")?
                    .unwrap_or(defaults.assigned_to_me),
                assigned_to_me_updated: self
                    .bool_field("notify_assigned_to_me_updated")?
                    .unwrap_or(defaults.assigned_to_me_updated),
                unassigned_updated: self
                    .bool_field("notify_unassigned_updated")?
                    .unwrap_or(defaults.unassigned_updated),
                assigned_to_others_updated: self
                    .bool_field("notify_assigned_to_others_updated")?
                    .unwrap_or(defaults.assigned_to_others_updated),
            },
        })
    }
}

impl TryInto<db::Project> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Project, Self::Error> {
        Ok(db::Project {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Project missing instance_id"))?,
            client_id: self
                .string_field("client_id")?
                .ok_or_else(|| anyhow!("Project missing client_id"))?,
            name: self
                .string_field("name")?
                .ok_or_else(|| anyhow!("Project missing name"))?,
            reference: self.string_field("reference")?,
            default_unit_price_cents: self.i64_field("default_unit_price_cents")?,
            brand_id: self.string_field("brand_id")?,
            archived: self.bool_field("archived")?.unwrap_or(false),
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Project missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Project missing updated_at"))?
                as u64,
        })
    }
}

impl TryInto<db::BillableItem> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::BillableItem, Self::Error> {
        Ok(db::BillableItem {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("BillableItem missing instance_id"))?,
            project_id: self
                .string_field("project_id")?
                .ok_or_else(|| anyhow!("BillableItem missing project_id"))?,
            date: self
                .string_field("date")?
                .ok_or_else(|| anyhow!("BillableItem missing date"))?,
            description: self
                .string_field("description")?
                .ok_or_else(|| anyhow!("BillableItem missing description"))?,
            quantity_hundredths: self
                .i64_field("quantity_hundredths")?
                .ok_or_else(|| anyhow!("BillableItem missing quantity_hundredths"))?,
            unit_price_cents: self
                .i64_field("unit_price_cents")?
                .ok_or_else(|| anyhow!("BillableItem missing unit_price_cents"))?,
            unit: self.string_field("unit")?,
            discount: match self.string_field("kind")?.as_deref() {
                None => false,
                Some("discount") => true,
                Some(other) => {
                    return Err(anyhow!("BillableItem has unknown kind {other:?}").into());
                }
            },
            invoice_id: self.string_field("invoice_id")?,
            gst_free: self.bool_field("gst_free")?.unwrap_or(false),
            source_expense_id: self.string_field("source_expense_id")?,
            created_by_user_id: self
                .string_field("created_by_user_id")?
                .ok_or_else(|| anyhow!("BillableItem missing created_by_user_id"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("BillableItem missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("BillableItem missing updated_at"))?
                as u64,
        })
    }
}

impl TryInto<db::Expense> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Expense, Self::Error> {
        let raw_category = self
            .string_field("category")?
            .ok_or_else(|| anyhow!("Expense missing category"))?;
        let category = db::ExpenseCategory::parse(&raw_category)
            .ok_or_else(|| anyhow!("Expense has unknown category {raw_category:?}"))?;
        let detail = if category == db::ExpenseCategory::VehicleKm {
            db::ExpenseDetail::VehicleKm {
                distance_tenths_km: self
                    .i64_field("distance_tenths_km")?
                    .ok_or_else(|| anyhow!("Expense missing distance_tenths_km"))?,
                rate_cents_per_km: self
                    .i64_field("rate_cents_per_km")?
                    .ok_or_else(|| anyhow!("Expense missing rate_cents_per_km"))?,
            }
        } else {
            db::ExpenseDetail::Purchase {
                supplier: self
                    .string_field("supplier")?
                    .ok_or_else(|| anyhow!("Expense missing supplier"))?,
                total_cents: self
                    .i64_field("total_cents")?
                    .ok_or_else(|| anyhow!("Expense missing total_cents"))?,
                gst_cents: self.i64_field("gst_cents")?,
                business_use_percent: self.i64_field("business_use_percent")?.map(|p| p as u32),
                gst_not_claimable: self.bool_field("gst_not_claimable")?.unwrap_or(false),
                asset: self.bool_field("asset")?.unwrap_or(false),
            }
        };
        Ok(db::Expense {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Expense missing instance_id"))?,
            fields: db::ExpenseFields {
                project_id: self.string_field("project_id")?,
                date: self
                    .string_field("date")?
                    .ok_or_else(|| anyhow!("Expense missing date"))?,
                category,
                description: self.string_field("description")?,
                detail,
                brand_id: self.string_field("brand_id")?,
            },
            billable_item_id: self.string_field("billable_item_id")?,
            receipts: match self.string_field("receipts")? {
                None => Vec::new(),
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow!("Expense has corrupt receipts: {e}"))?,
            },
            created_by_user_id: self
                .string_field("created_by_user_id")?
                .ok_or_else(|| anyhow!("Expense missing created_by_user_id"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Expense missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Expense missing updated_at"))?
                as u64,
        })
    }
}

/// Every editable `expense` attribute, `Some` to write and `None` to leave
/// absent (`create_expense`) or `REMOVE` (`update_expense`) — the
/// omit-optional-attributes house rule, in one place for both writes.
fn expense_attributes(fields: &db::ExpenseFields) -> Vec<(&'static str, Option<AttributeValue>)> {
    let s = |v: &str| Some(AttributeValue::S(v.to_string()));
    let n = |v: i64| Some(AttributeValue::N(v.to_string()));
    let mut purchase = (None, None, None, None, None, None);
    let mut trip = (None, None);
    match &fields.detail {
        db::ExpenseDetail::Purchase {
            supplier,
            total_cents,
            gst_cents,
            business_use_percent,
            gst_not_claimable,
            asset,
        } => {
            purchase = (
                s(supplier),
                n(*total_cents),
                gst_cents.and_then(n),
                business_use_percent.and_then(|p| n(i64::from(p))),
                gst_not_claimable.then_some(AttributeValue::Bool(true)),
                asset.then_some(AttributeValue::Bool(true)),
            );
        }
        db::ExpenseDetail::VehicleKm {
            distance_tenths_km,
            rate_cents_per_km,
        } => trip = (n(*distance_tenths_km), n(*rate_cents_per_km)),
    }
    let (supplier, total, gst, business_use, not_claimable, asset) = purchase;
    let (distance, rate) = trip;
    vec![
        ("project_id", fields.project_id.as_deref().and_then(s)),
        ("date", s(&fields.date)),
        ("category", s(fields.category.as_str())),
        ("description", fields.description.as_deref().and_then(s)),
        ("supplier", supplier),
        ("total_cents", total),
        ("gst_cents", gst),
        ("business_use_percent", business_use),
        ("gst_not_claimable", not_claimable),
        ("asset", asset),
        ("distance_tenths_km", distance),
        ("rate_cents_per_km", rate),
        ("brand_id", fields.brand_id.as_deref().and_then(s)),
    ]
}

impl TryInto<db::Invoice> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Invoice, Self::Error> {
        let status_str = self
            .string_field("status")?
            .ok_or_else(|| anyhow!("Invoice missing status"))?;
        let status = db::InvoiceStatus::parse(&status_str)
            .ok_or_else(|| anyhow!("Invoice has unrecognized status: {status_str}"))?;
        Ok(db::Invoice {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Invoice missing instance_id"))?,
            project_id: self
                .string_field("project_id")?
                .ok_or_else(|| anyhow!("Invoice missing project_id"))?,
            status,
            version: self
                .i64_field("version")?
                .ok_or_else(|| anyhow!("Invoice missing version"))? as u64,
            item_ids: self.string_set_field("item_ids")?,
            created_by_user_id: self
                .string_field("created_by_user_id")?
                .ok_or_else(|| anyhow!("Invoice missing created_by_user_id"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Invoice missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Invoice missing updated_at"))?
                as u64,
            list_key: self
                .string_field("list_key")?
                .ok_or_else(|| anyhow!("Invoice missing list_key"))?,
            reference: self.string_field("reference")?,
            notes: self.string_field("notes")?,
            number: self.i64_field("number")?.map(|n| n as u32),
            display_number: self.string_field("display_number")?,
            issue_date: self.string_field("issue_date")?,
            snapshot: self.string_field("snapshot")?,
            total_cents: self.i64_field("total_cents")?,
            finalized_at: self.i64_field("finalized_at")?.map(|t| t as u64),
            finalized_by_user_id: self.string_field("finalized_by_user_id")?,
            settled_date: self.string_field("settled_date")?,
            pdf_s3_key: self.string_field("pdf_s3_key")?,
            due_date: self.string_field("due_date")?,
            gst_cents: self.i64_field("gst_cents")?,
            payments: match self.string_field("payments")? {
                None => Vec::new(),
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow!("Invoice has corrupt payments: {e}"))?,
            },
            credited_cents: self.i64_field("credited_cents")?.unwrap_or(0),
            credited_gst_cents: self.i64_field("credited_gst_cents")?.unwrap_or(0),
            sent_at: self.i64_field("sent_at")?.map(|t| t as u64),
            sent_to: self.string_set_field("sent_to")?,
            brand_id: self.string_field("brand_id")?,
        })
    }
}

impl TryInto<db::CreditNote> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::CreditNote, Self::Error> {
        let req_s = |field: &str| -> Result<String, HydrationError> {
            Ok(self
                .string_field(field)?
                .ok_or_else(|| anyhow!("CreditNote missing {field}"))?)
        };
        let req_n = |field: &str| -> Result<i64, HydrationError> {
            Ok(self
                .i64_field(field)?
                .ok_or_else(|| anyhow!("CreditNote missing {field}"))?)
        };
        Ok(db::CreditNote {
            id: self.id()?,
            instance_id: req_s("instance_id")?,
            invoice_id: req_s("invoice_id")?,
            project_id: req_s("project_id")?,
            number: req_n("number")? as u32,
            display_number: req_s("display_number")?,
            issue_date: req_s("issue_date")?,
            list_key: req_s("list_key")?,
            reason: req_s("reason")?,
            snapshot: req_s("snapshot")?,
            subtotal_cents: req_n("subtotal_cents")?,
            gst_cents: req_n("gst_cents")?,
            total_cents: req_n("total_cents")?,
            created_by_user_id: req_s("created_by_user_id")?,
            created_at: req_n("created_at")? as u64,
            pdf_s3_key: self.string_field("pdf_s3_key")?,
            sent_at: self.i64_field("sent_at")?.map(|t| t as u64),
            sent_to: self.string_set_field("sent_to")?,
            brand_id: self.string_field("brand_id")?,
        })
    }
}

/// One `broadcast.recipients` entry as a DynamoDB map — every `None`
/// omitted, per the omit-optional-attributes house rule.
fn broadcast_recipient_to_av(r: &db::BroadcastRecipient) -> AttributeValue {
    let mut m = HashMap::from([
        ("email".to_string(), AttributeValue::S(r.email.clone())),
        (
            "send_status".to_string(),
            AttributeValue::S(r.send_status.as_str().to_string()),
        ),
    ]);
    if let Some(v) = &r.provider_message_id {
        m.insert("provider_message_id".into(), AttributeValue::S(v.clone()));
    }
    if let Some(v) = &r.error {
        m.insert("error".into(), AttributeValue::S(v.clone()));
    }
    if let Some(v) = r.delivery_status {
        m.insert(
            "delivery_status".into(),
            AttributeValue::S(v.as_str().to_string()),
        );
        m.insert(
            "delivery_rank".into(),
            AttributeValue::N(v.rank().to_string()),
        );
    }
    if let Some(v) = &r.delivery_detail {
        m.insert("delivery_detail".into(), AttributeValue::S(v.clone()));
    }
    if let Some(v) = r.delivery_updated_at {
        m.insert(
            "delivery_updated_at".into(),
            AttributeValue::N(v.to_string()),
        );
    }
    if let Some(v) = r.first_opened_at {
        m.insert("first_opened_at".into(), AttributeValue::N(v.to_string()));
    }
    if let Some(v) = r.first_clicked_at {
        m.insert("first_clicked_at".into(), AttributeValue::N(v.to_string()));
    }
    AttributeValue::M(m)
}

/// `broadcast.status` for a draft — the attribute is absent otherwise.
const BROADCAST_DRAFT: &str = "draft";

/// A whole `broadcast` row as a DynamoDB item, every `None`/empty optional
/// omitted — what `create_broadcast` and `update_broadcast_draft` `Put`.
fn broadcast_item(b: &db::Broadcast) -> HashMap<String, AttributeValue> {
    let s = |v: &str| AttributeValue::S(v.to_string());
    let mut item: HashMap<String, AttributeValue> = HashMap::from([
        ("id".to_string(), s(&b.id)),
        ("instance_id".to_string(), s(&b.instance_id)),
        ("created_by_user_id".to_string(), s(&b.created_by_user_id)),
        (
            "created_at".to_string(),
            AttributeValue::N(b.created_at.to_string()),
        ),
        ("from_address".to_string(), s(&b.from_address)),
        ("reply_to".to_string(), s(&b.reply_to)),
        ("subject".to_string(), s(&b.subject)),
        (
            "recipients".to_string(),
            AttributeValue::L(b.recipients.iter().map(broadcast_recipient_to_av).collect()),
        ),
        (
            "send_seq".to_string(),
            AttributeValue::N(b.send_seq.to_string()),
        ),
    ]);
    if !b.from_name.is_empty() {
        item.insert("from_name".to_string(), s(&b.from_name));
    }
    if !b.body_text.is_empty() {
        item.insert("body_text".to_string(), s(&b.body_text));
    }
    if let Some(html) = &b.body_html {
        item.insert("body_html".to_string(), s(html));
    }
    if b.draft {
        item.insert("status".to_string(), s(BROADCAST_DRAFT));
    }
    if let Some(at) = b.last_test_sent_at {
        item.insert(
            "last_test_sent_at".to_string(),
            AttributeValue::N(at.to_string()),
        );
    }
    if let Some(at) = b.next_batch_at {
        item.insert(
            "next_batch_at".to_string(),
            AttributeValue::N(at.to_string()),
        );
    }
    item
}

impl TryInto<db::Broadcast> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Broadcast, Self::Error> {
        let req_s = |field: &str| -> Result<String, HydrationError> {
            Ok(self
                .string_field(field)?
                .ok_or_else(|| anyhow!("Broadcast missing {field}"))?)
        };
        let recipients = match self.0.get("recipients") {
            None => Vec::new(),
            Some(v) => v
                .as_l()
                .map_err(|_| anyhow!("Broadcast recipients is not a list"))?
                .iter()
                .map(|entry| -> anyhow::Result<db::BroadcastRecipient> {
                    let m = entry
                        .as_m()
                        .map_err(|_| anyhow!("Broadcast recipient is not a map"))?;
                    let item = Item(m.clone());
                    let send_status = item
                        .string_field("send_status")?
                        .ok_or_else(|| anyhow!("Broadcast recipient missing send_status"))?;
                    Ok(db::BroadcastRecipient {
                        email: item
                            .string_field("email")?
                            .ok_or_else(|| anyhow!("Broadcast recipient missing email"))?,
                        send_status: db::BroadcastSendStatus::parse(&send_status).ok_or_else(
                            || {
                                anyhow!(
                                    "Broadcast recipient has unknown send_status {send_status:?}"
                                )
                            },
                        )?,
                        provider_message_id: item.string_field("provider_message_id")?,
                        error: item.string_field("error")?,
                        delivery_status: match item.string_field("delivery_status")? {
                            None => None,
                            Some(s) => Some(db::DeliveryStatus::parse(&s).ok_or_else(|| {
                                anyhow!("Broadcast recipient has unknown delivery_status {s:?}")
                            })?),
                        },
                        delivery_detail: item.string_field("delivery_detail")?,
                        delivery_updated_at: item
                            .i64_field("delivery_updated_at")?
                            .map(|t| t as u64),
                        first_opened_at: item.i64_field("first_opened_at")?.map(|t| t as u64),
                        first_clicked_at: item.i64_field("first_clicked_at")?.map(|t| t as u64),
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?,
        };
        Ok(db::Broadcast {
            id: self.id()?,
            instance_id: req_s("instance_id")?,
            created_by_user_id: req_s("created_by_user_id")?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Broadcast missing created_at"))?
                as u64,
            from_address: req_s("from_address")?,
            from_name: self.string_field("from_name")?.unwrap_or_default(),
            reply_to: req_s("reply_to")?,
            subject: req_s("subject")?,
            // Absent on an HTML broadcast whose owner wrote no plain-text
            // alternative.
            body_text: self.string_field("body_text")?.unwrap_or_default(),
            body_html: self.string_field("body_html")?,
            draft: self.string_field("status")?.as_deref() == Some(BROADCAST_DRAFT),
            last_test_sent_at: self.i64_field("last_test_sent_at")?.map(|t| t as u64),
            recipients,
            send_seq: self.i64_field("send_seq")?.unwrap_or(0) as u64,
            next_batch_at: self.i64_field("next_batch_at")?.map(|t| t as u64),
        })
    }
}

/// A `message_delivery` row is a per-recipient delivery row when it has an
/// `email`, else the message's engagement row (`id = {ses_message_id}`).
impl TryInto<db::MessageDeliveryRow> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::MessageDeliveryRow, Self::Error> {
        let req_s = |field: &str| -> Result<String, HydrationError> {
            Ok(self
                .string_field(field)?
                .ok_or_else(|| anyhow!("MessageDelivery missing {field}"))?)
        };
        if self.string_field("email")?.is_none() {
            return Ok(db::MessageDeliveryRow::Engagement(db::MessageEngagement {
                ticket_id: req_s("ticket_id")?,
                ses_message_id: req_s("ses_message_id")?,
                first_opened_at: self.i64_field("first_opened_at")?.map(|t| t as u64),
                first_clicked_at: self.i64_field("first_clicked_at")?.map(|t| t as u64),
            }));
        }
        let status = req_s("delivery_status")?;
        Ok(db::MessageDeliveryRow::Recipient(db::MessageDelivery {
            ticket_id: req_s("ticket_id")?,
            ses_message_id: req_s("ses_message_id")?,
            email: req_s("email")?,
            status: db::DeliveryStatus::parse(&status)
                .ok_or_else(|| anyhow!("MessageDelivery has unknown delivery_status {status:?}"))?,
            detail: self.string_field("delivery_detail")?,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("MessageDelivery missing updated_at"))?
                as u64,
        }))
    }
}

/// Build a `SET a = :a, … REMOVE b, …` expression from `(name, placeholder,
/// value)` triples: `Some` values are `SET`, `None` ones `REMOVE`d — the
/// omit-optional-attributes house rule for a full-replace update. `name` may
/// be an `#alias` the caller registers itself. Returns the expression and
/// the placeholder values to register.
fn set_remove_expression(
    fields: Vec<(&str, &str, Option<AttributeValue>)>,
    extra_sets: &[&str],
) -> (String, Vec<(String, AttributeValue)>) {
    let mut sets: Vec<String> = extra_sets.iter().map(|s| s.to_string()).collect();
    let mut removes: Vec<&str> = Vec::new();
    let mut values = Vec::new();
    for (name, placeholder, value) in fields {
        match value {
            Some(v) => {
                sets.push(format!("{name} = {placeholder}"));
                values.push((placeholder.to_string(), v));
            }
            None => removes.push(name),
        }
    }
    let mut expr = String::new();
    if !sets.is_empty() {
        expr.push_str("SET ");
        expr.push_str(&sets.join(", "));
    }
    if !removes.is_empty() {
        if !expr.is_empty() {
            expr.push(' ');
        }
        expr.push_str("REMOVE ");
        expr.push_str(&removes.join(", "));
    }
    (expr, values)
}

/// Map a conditional `UpdateItem`'s outcome to the `Ok(true)` (written) /
/// `Ok(false)` (condition failed) / `Err` (anything else) contract most
/// conditional writes here share.
fn conditional_write_result(
    op: &'static str,
    resp: Result<
        aws_sdk_dynamodb::operation::update_item::UpdateItemOutput,
        SdkError<aws_sdk_dynamodb::operation::update_item::UpdateItemError>,
    >,
) -> db::Result<bool> {
    match resp {
        Ok(r) => {
            record_capacity(op, r.consumed_capacity(), CapKind::Write);
            Ok(true)
        }
        Err(SdkError::ServiceError(ref se)) if se.err().is_conditional_check_failed_exception() => {
            Ok(false)
        }
        Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
    }
}

/// The GSI, its hash attribute, and the hash value a credit-note listing
/// reads.
fn credit_note_index(scope: db::CreditNoteScope<'_>) -> (&'static str, &'static str, &str) {
    match scope {
        db::CreditNoteScope::Instance(id) => ("instance_id-list_key-index", "instance_id", id),
        db::CreditNoteScope::Invoice(id) => ("invoice_id-list_key-index", "invoice_id", id),
    }
}

/// `billable_item.kind` for a discount line; absent for an ordinary charge.
const BILLABLE_ITEM_KIND_DISCOUNT: &str = "discount";

/// A new `billable_item` row and the record it hydrates to — shared by
/// `create_billable_item` and `rebill_expense`.
/// `Put`s for lines entered directly on a draft invoice
/// (`create_invoice`/`add_invoice_items`): each row is written with
/// `invoice_id` already set, conditioned on `attribute_not_exists(id)` like
/// every other `create_*`. Returns the transaction items and the records.
fn new_invoice_item_puts(
    table_name: &str,
    invoice_id: &str,
    items: &[db::NewBillableItem<'_>],
) -> db::Result<(Vec<TransactWriteItem>, Vec<db::BillableItem>)> {
    let mut puts = Vec::with_capacity(items.len());
    let mut records = Vec::with_capacity(items.len());
    for item in items {
        let (row, record) = billable_item_row(item, None, Some(invoice_id));
        let put = Put::builder()
            .table_name(table_name)
            .set_item(Some(row))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        puts.push(TransactWriteItem::builder().put(put).build());
        records.push(record);
    }
    Ok((puts, records))
}

fn billable_item_row(
    item: &db::NewBillableItem<'_>,
    source_expense_id: Option<&str>,
    invoice_id: Option<&str>,
) -> (HashMap<String, AttributeValue>, db::BillableItem) {
    let id = new_id();
    let now = crate::clock::now_sec();
    let mut row: HashMap<String, AttributeValue> = HashMap::from([
        ("id".to_string(), AttributeValue::S(id.clone())),
        (
            "instance_id".to_string(),
            AttributeValue::S(item.instance_id.to_string()),
        ),
        (
            "project_id".to_string(),
            AttributeValue::S(item.project_id.to_string()),
        ),
        ("date".to_string(), AttributeValue::S(item.date.to_string())),
        (
            "description".to_string(),
            AttributeValue::S(item.description.to_string()),
        ),
        (
            "quantity_hundredths".to_string(),
            AttributeValue::N(item.quantity_hundredths.to_string()),
        ),
        (
            "unit_price_cents".to_string(),
            AttributeValue::N(item.unit_price_cents.to_string()),
        ),
        (
            "created_by_user_id".to_string(),
            AttributeValue::S(item.created_by_user_id.to_string()),
        ),
        ("created_at".to_string(), AttributeValue::N(now.to_string())),
        ("updated_at".to_string(), AttributeValue::N(now.to_string())),
    ]);
    if item.gst_free {
        row.insert("gst_free".to_string(), AttributeValue::Bool(true));
    }
    if let Some(unit) = item.unit {
        row.insert("unit".to_string(), AttributeValue::S(unit.to_string()));
    }
    if item.discount {
        row.insert(
            "kind".to_string(),
            AttributeValue::S(BILLABLE_ITEM_KIND_DISCOUNT.to_string()),
        );
    }
    if let Some(expense_id) = source_expense_id {
        row.insert(
            "source_expense_id".to_string(),
            AttributeValue::S(expense_id.to_string()),
        );
    }
    if let Some(invoice_id) = invoice_id {
        row.insert(
            "invoice_id".to_string(),
            AttributeValue::S(invoice_id.to_string()),
        );
    }
    let record = db::BillableItem {
        id,
        instance_id: item.instance_id.to_string(),
        project_id: item.project_id.to_string(),
        date: item.date.to_string(),
        description: item.description.to_string(),
        quantity_hundredths: item.quantity_hundredths,
        unit_price_cents: item.unit_price_cents,
        unit: item.unit.map(str::to_string),
        discount: item.discount,
        invoice_id: invoice_id.map(str::to_string),
        gst_free: item.gst_free,
        source_expense_id: source_expense_id.map(str::to_string),
        created_by_user_id: item.created_by_user_id.to_string(),
        created_at: now,
        updated_at: now,
    };
    (row, record)
}

/// Every editable `project` attribute as `(name, placeholder, value)` —
/// shared by `create_project` (absent ones are simply not written) and
/// `update_project` (absent ones are `REMOVE`d). `reference` is a reserved
/// word, so it goes by `#ref`.
fn project_attributes(
    f: &db::ProjectFields,
) -> Vec<(&'static str, &'static str, Option<AttributeValue>)> {
    let s = |v: &Option<String>| v.as_ref().map(|v| AttributeValue::S(v.clone()));
    vec![
        ("#n", ":name", Some(AttributeValue::S(f.name.clone()))),
        (
            "client_id",
            ":client_id",
            Some(AttributeValue::S(f.client_id.clone())),
        ),
        ("#ref", ":reference", s(&f.reference)),
        (
            "default_unit_price_cents",
            ":rate",
            f.default_unit_price_cents
                .map(|c| AttributeValue::N(c.to_string())),
        ),
        ("brand_id", ":brand_id", s(&f.brand_id)),
    ]
}

/// Every editable `household_person` attribute as `(name, placeholder,
/// value)` — the [`client_attributes`] shape. `name` and `kind` are aliased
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

/// The attribute name an `(alias, placeholder, value)` entry stands for —
/// what a `PutItem` (which takes no aliases) writes it as.
fn unaliased(name: &str) -> &str {
    match name {
        "#n" => "name",
        "#k" => "kind",
        "#st" => "status",
        "#text" => "text",
        other => other,
    }
}

/// Every editable `client` attribute as `(name, placeholder, value)` — the
/// [`project_attributes`] shape, shared by `create_client` and
/// `update_client`.
fn client_attributes(
    f: &db::ClientFields,
) -> Vec<(&'static str, &'static str, Option<AttributeValue>)> {
    let s = |v: &Option<String>| v.as_ref().map(|v| AttributeValue::S(v.clone()));
    vec![
        ("#n", ":name", Some(AttributeValue::S(f.name.clone()))),
        ("abn", ":abn", s(&f.abn)),
        ("address", ":address", s(&f.address)),
        ("email", ":email", s(&f.email)),
        (
            "payment_terms_days",
            ":terms",
            f.payment_terms_days
                .map(|d| AttributeValue::N(d.to_string())),
        ),
    ]
}

/// The `FilterExpression` clause (and its `:brand_id` value, if any) that
/// narrows a listing to one brand — `attribute_not_exists` for the default
/// brand, whose rows carry no `brand_id`.
fn brand_filter_clause(brand: db::BrandFilter<'_>) -> (&'static str, Option<AttributeValue>) {
    match brand {
        db::BrandFilter::Default => ("attribute_not_exists(brand_id)", None),
        db::BrandFilter::Brand(id) => (
            "brand_id = :brand_id",
            Some(AttributeValue::S(id.to_string())),
        ),
    }
}

/// `existing` (if any) and the brand clause (if any), `AND`ed.
fn and_brand_filter(
    existing: Option<&str>,
    brand: Option<db::BrandFilter<'_>>,
) -> (Option<String>, Option<AttributeValue>) {
    let (clause, value) = match brand {
        Some(b) => {
            let (c, v) = brand_filter_clause(b);
            (Some(c), v)
        }
        None => (None, None),
    };
    let expr = match (existing, clause) {
        (Some(e), Some(c)) => Some(format!("({e}) AND {c}")),
        (Some(e), None) => Some(e.to_string()),
        (None, Some(c)) => Some(c.to_string()),
        (None, None) => None,
    };
    (expr, value)
}

impl TryInto<db::EphemeralState> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::EphemeralState, Self::Error> {
        Ok(db::EphemeralState {
            id: self.id()?,
            kind: self
                .string_field("kind")?
                .ok_or_else(|| anyhow!("EphemeralState missing kind"))?,
            payload: self
                .string_field("payload")?
                .ok_or_else(|| anyhow!("EphemeralState missing payload"))?,
            expires_at: self
                .i64_field("expires_at")?
                .ok_or_else(|| anyhow!("EphemeralState missing expires_at"))?
                as u64,
        })
    }
}

impl TryInto<db::Ticket> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::Ticket, Self::Error> {
        let status_str = self
            .string_field("status")?
            .ok_or_else(|| anyhow!("Ticket missing status"))?;
        let status = db::TicketStatus::parse(&status_str)
            .ok_or_else(|| anyhow!("Ticket has unrecognized status: {status_str}"))?;
        Ok(db::Ticket {
            id: self.id()?,
            instance_id: self
                .string_field("instance_id")?
                .ok_or_else(|| anyhow!("Ticket missing instance_id"))?,
            number: self
                .i64_field("number")?
                .ok_or_else(|| anyhow!("Ticket missing number"))? as u64,
            subject: self
                .string_field("subject")?
                .ok_or_else(|| anyhow!("Ticket missing subject"))?,
            status,
            requester_emails: self.string_set_field("requester_emails")?,
            cc_emails: self.string_set_field("cc_emails")?,
            assignee_user_id: self.string_field("assignee_user_id")?,
            reply_token: self
                .string_field("reply_token")?
                .ok_or_else(|| anyhow!("Ticket missing reply_token"))?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("Ticket missing created_at"))?
                as u64,
            updated_at: self
                .i64_field("updated_at")?
                .ok_or_else(|| anyhow!("Ticket missing updated_at"))?
                as u64,
            last_activity_at: self
                .i64_field("last_activity_at")?
                .ok_or_else(|| anyhow!("Ticket missing last_activity_at"))?
                as u64,
            has_attachments: self.bool_field("has_attachments")?.unwrap_or(false),
        })
    }
}

impl TryInto<db::TicketMessage> for Item {
    type Error = HydrationError;
    fn try_into(self) -> Result<db::TicketMessage, Self::Error> {
        let kind_str = self
            .string_field("kind")?
            .ok_or_else(|| anyhow!("TicketMessage missing kind"))?;
        let kind = db::TicketMessageKind::parse(&kind_str)
            .ok_or_else(|| anyhow!("TicketMessage has unrecognized kind: {kind_str}"))?;
        Ok(db::TicketMessage {
            id: self.id()?,
            ticket_id: self
                .string_field("ticket_id")?
                .ok_or_else(|| anyhow!("TicketMessage missing ticket_id"))?,
            kind,
            author_user_id: self.string_field("author_user_id")?,
            from_email: self.string_field("from_email")?,
            to_emails: self.string_set_field("to_emails")?,
            cc_emails: self.string_set_field("cc_emails")?,
            body_text: self.string_field("body_text")?,
            body_html: self.string_field("body_html")?,
            rfc_message_id: self.string_field("rfc_message_id")?,
            in_reply_to: self.string_field("in_reply_to")?,
            references: self.string_field("references")?,
            attachments: self.attachment_list_field("attachments")?,
            raw_s3_key: self.string_field("raw_s3_key")?,
            created_at: self
                .i64_field("created_at")?
                .ok_or_else(|| anyhow!("TicketMessage missing created_at"))?
                as u64,
        })
    }
}

/// A row that could not be turned into its typed record.
///
/// Carries the offending row's `id` where one could be read, because the whole
/// point of the error is to send someone to look at that row. Without it a failed
/// listing says only which table was being read — which, for a table with tens of
/// thousands of rows, is not an actionable report.
#[derive(Debug)]
pub struct HydrationError {
    source: anyhow::Error,
    record_id: Option<String>,
}

impl HydrationError {
    /// Attach the row's `id`, if it is not already known.
    ///
    /// An inner conversion may already have identified a more specific record, so
    /// an existing id is never overwritten.
    fn with_record_id(mut self, record_id: Option<String>) -> Self {
        if self.record_id.is_none() {
            self.record_id = record_id;
        }
        self
    }

    /// The offending row's `id`, where it was readable. `None` means the row's own
    /// `id` attribute is what is broken.
    pub fn record_id(&self) -> Option<&str> {
        self.record_id.as_deref()
    }
}

impl std::fmt::Display for HydrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.record_id {
            Some(id) => write!(f, "record {id}: {}", self.source),
            None => write!(f, "{}", self.source),
        }
    }
}

impl std::error::Error for HydrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Lets `TryInto` impls keep using `?` on `anyhow` errors. The id is filled in
/// afterwards by [`hydrate_item`], which is the only place that still has the raw
/// row.
impl From<anyhow::Error> for HydrationError {
    fn from(source: anyhow::Error) -> Self {
        Self {
            source,
            record_id: None,
        }
    }
}

pub type HydrationResult<T> = Result<T, HydrationError>;

/// Automatically convert hydration failures to `db::Error::Hydration`.
impl From<HydrationError> for db::Error {
    fn from(value: HydrationError) -> Self {
        db::Error::Hydration(value.to_string())
    }
}

// `Clone` is cheap: `aws_sdk_dynamodb::Client` is `Arc`-backed internally
// (cloning it does not open a new connection), and the two remaining fields
// are a `String`/`bool`. Used by integration tests that need one `Handler`
// to build an `App` (which takes it by value) while keeping another handle
// around for direct assertions afterward.
#[derive(Debug, Clone)]
pub struct Handler {
    table_prefix: String,
    client: Client,
    read_only: bool,
}

impl Handler {
    pub fn table_name(&self, name: &str) -> String {
        format!("{}_{}", self.table_prefix, name)
    }

    pub async fn new(table_prefix: &str, read_only: bool) -> Self {
        let region_provider = RegionProviderChain::default_provider().or_else("ap-southeast-2");
        let config = crate::aws_config_loader()
            .region(region_provider)
            .load()
            .await;
        let client = Client::new(&config);
        Self {
            client,
            table_prefix: table_prefix.to_string(),
            read_only,
        }
    }

    /// Guard every write method calls first: this server was started without
    /// `--enable-mutations` (or the Lambda's `READ_ONLY` env var is set), so writes
    /// are refused rather than silently mutating whatever `DB_PREFIX` this points
    /// at.
    pub fn ensure_writable(&self) -> db::Result<()> {
        if self.read_only {
            Err(db::Error::MutationDisabled)
        } else {
            Ok(())
        }
    }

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

    /// A new instance-scoped row's item: `id`, `instance_id`, `created_at`,
    /// `updated_at`, plus every present attribute of `attrs` under its
    /// unaliased name — the omit-optional-attributes house rule.
    fn new_row_item(
        &self,
        id: &str,
        instance_id: &str,
        now: u64,
        attrs: Vec<(&'static str, &'static str, Option<AttributeValue>)>,
    ) -> HashMap<String, AttributeValue> {
        let mut item: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), AttributeValue::S(id.to_string())),
            (
                "instance_id".to_string(),
                AttributeValue::S(instance_id.to_string()),
            ),
            ("created_at".to_string(), AttributeValue::N(now.to_string())),
            ("updated_at".to_string(), AttributeValue::N(now.to_string())),
        ]);
        for (name, _, value) in attrs {
            if let Some(v) = value {
                item.insert(unaliased(name).to_string(), v);
            }
        }
        item
    }

    /// `PutItem` a brand-new row, conditioned on `attribute_not_exists(id)`.
    async fn put_new_row(
        &self,
        table: &str,
        op: &'static str,
        item: HashMap<String, AttributeValue>,
    ) -> db::Result<()> {
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name(table))
            .set_item(Some(item))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(op, resp.consumed_capacity(), CapKind::Write);
        Ok(())
    }

    /// End this caller's claim on an inbound message with `update` (which sees
    /// `:now`), if it is still this caller's; `false` if it isn't.
    async fn end_inbound_claim(
        &self,
        op: &'static str,
        ses_message_id: &str,
        claimed_until: u64,
        now: u64,
        update: &str,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("processed_message"))
            .key(
                "ses_message_id",
                AttributeValue::S(ses_message_id.to_string()),
            )
            .update_expression(update)
            .condition_expression("claimed_until = :mine")
            .expression_attribute_values(":mine", AttributeValue::N(claimed_until.to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(op, r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    /// `BatchWriteItem` puts of `items` into `table`, 25 per request (the
    /// API's limit). Unprocessed items (throttling) are retried with a short
    /// bounded backoff; anything still unprocessed after that fails the call —
    /// items already written stay written, so a caller simply re-runs an
    /// idempotent import. Items must have distinct keys (a batch rejects
    /// duplicates).
    async fn batch_put_items(
        &self,
        table: &str,
        op: &'static str,
        items: Vec<HashMap<String, AttributeValue>>,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        let table_name = self.table_name(table);
        for chunk in items.chunks(BATCH_WRITE_MAX_ITEMS) {
            let mut pending: Vec<WriteRequest> = Vec::with_capacity(chunk.len());
            for item in chunk {
                let put = PutRequest::builder()
                    .set_item(Some(item.clone()))
                    .build()
                    .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
                pending.push(WriteRequest::builder().put_request(put).build());
            }
            let mut attempt = 0u32;
            while !pending.is_empty() {
                let resp = self
                    .client
                    .batch_write_item()
                    .request_items(table_name.clone(), pending)
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
                batch_record_capacity(op, resp.consumed_capacity(), CapKind::Write);
                pending = resp
                    .unprocessed_items
                    .and_then(|mut t| t.remove(&table_name))
                    .unwrap_or_default();
                if pending.is_empty() {
                    break;
                }
                attempt += 1;
                if attempt > BATCH_WRITE_MAX_RETRIES {
                    return Err(db::Error::Infrastructure(format!(
                        "{op}: {} items still unprocessed after {BATCH_WRITE_MAX_RETRIES} retries",
                        pending.len()
                    )));
                }
                tokio::time::sleep(std::time::Duration::from_millis(
                    BATCH_WRITE_BACKOFF_MS << (attempt - 1),
                ))
                .await;
            }
        }
        Ok(())
    }

    /// Every row of `table` for one instance, via its `instance_id-index`.
    async fn list_by_instance<R>(
        &self,
        table: &str,
        op: &'static str,
        instance_id: &str,
    ) -> db::Result<Vec<R>>
    where
        Item: TryInto<R, Error = HydrationError>,
    {
        query_all(op, || {
            self.client
                .query()
                .table_name(self.table_name(table))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    /// Full-replace update of an existing row: `SET` every present attribute
    /// of `attrs`, `REMOVE` every absent one, bump `updated_at`, conditioned
    /// on `attribute_exists(id)` (`NotFound` naming `what` otherwise).
    async fn replace_row_attributes(
        &self,
        table: &str,
        op: &'static str,
        id: &str,
        what: &str,
        attrs: Vec<(&'static str, &'static str, Option<AttributeValue>)>,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let aliases: Vec<&'static str> = attrs
            .iter()
            .map(|(name, _, _)| *name)
            .filter(|name| name.starts_with('#'))
            .collect();
        let (expr, values) = set_remove_expression(attrs, &["updated_at = :updated_at"]);
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name(table))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id)")
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()))
            .update_expression(expr);
        for alias in aliases {
            req = req.expression_attribute_names(alias, unaliased(alias));
        }
        for (placeholder, value) in values {
            req = req.expression_attribute_values(placeholder, value);
        }
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| map_update_err(e, format!("{what} {id}")))?;
        record_capacity(op, resp.consumed_capacity(), CapKind::Write);
        Ok(())
    }

    /// One page of a base-table scan, hydrated leniently so a corrupt row is
    /// reported rather than failing the page. See [`db::ScanPage`] for why an empty
    /// page does not mean the walk is over.
    pub async fn scan_page<R>(
        &self,
        op: &'static str,
        name: &str,
        cursor: Option<db::ScanCursor>,
        limit: i32,
    ) -> db::Result<db::ScanPage<R>>
    where
        Item: TryInto<R, Error = HydrationError>,
    {
        let mut builder = self
            .client
            .scan()
            .table_name(self.table_name(name))
            .limit(limit)
            .return_consumed_capacity(ReturnConsumedCapacity::Total);
        if let Some(cursor) = cursor {
            builder = builder.set_exclusive_start_key(Some(HashMap::from([(
                "id".to_string(),
                AttributeValue::S(cursor.last_id),
            )])));
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(op, resp.consumed_capacity(), CapKind::Read);

        Ok(db::ScanPage {
            rows: hydrate_items_lenient(resp.items)
                .into_iter()
                .map(|row| row.map_err(db::Error::from))
                .collect(),
            next: scan_cursor_from_key(resp.last_evaluated_key),
        })
    }

    /// Batch-fetch rows by id, positionally aligned with `ids` (a `None` names
    /// exactly which requested id is missing).
    ///
    /// Chunks into groups of 100 (DynamoDB's `BatchGetItem` limit) and retries
    /// `UnprocessedKeys` with backoff — DynamoDB is allowed to return fewer items
    /// than requested (under throttling, or when a response would exceed 16MB) and
    /// defers the rest there; skipping the retry would make an existing row look
    /// like it doesn't exist.
    pub async fn get_records<R, T>(&self, name: &str, ids: &[T]) -> db::Result<Vec<Option<R>>>
    where
        T: AsRef<str> + Sync,
        R: HasID + 'static,
        Item: TryInto<R, Error = HydrationError>,
    {
        let ids = ids.iter().map(|id| id.as_ref()).collect::<Vec<&str>>();
        let table_name = self.table_name(name);
        let mut results: HashMap<String, R> = HashMap::new();

        for chunk in ids.chunks(100) {
            let mut pending: Vec<HashMap<String, AttributeValue>> = chunk
                .iter()
                .map(|id| HashMap::from([("id".to_string(), AttributeValue::S(id.to_string()))]))
                .collect();

            for attempt in 1..=BATCH_GET_MAX_ATTEMPTS {
                if attempt > 1 {
                    tokio::time::sleep(batch_get_backoff(attempt - 1)).await;
                }

                let resp = self
                    .client
                    .batch_get_item()
                    .request_items(
                        table_name.clone(),
                        KeysAndAttributes::builder()
                            .set_keys(Some(pending.clone()))
                            .build()
                            .map_err(|e| db::Error::Infrastructure(e.to_string()))?,
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;

                batch_record_capacity(
                    &format!("batch_get {name}"),
                    resp.consumed_capacity(),
                    CapKind::Read,
                );
                if let Some(mut responses) = resp.responses
                    && let Some(items) = responses.remove(&table_name)
                {
                    for item in items {
                        let rec: R = hydrate_item(item)?;
                        results.insert(rec.id().to_string(), rec);
                    }
                }

                pending = unprocessed_keys_for(&table_name, resp.unprocessed_keys);
                if pending.is_empty() {
                    break;
                }
                tracing::warn!(
                    table = %table_name,
                    unprocessed = pending.len(),
                    attempt,
                    "batch_get returned unprocessed keys; retrying"
                );
            }

            if !pending.is_empty() {
                // Returning `None` for these would be indistinguishable from the
                // rows not existing, so fail loudly instead.
                return Err(db::Error::Infrastructure(format!(
                    "batch_get {table_name}: {} key(s) still unprocessed after {BATCH_GET_MAX_ATTEMPTS} attempts",
                    pending.len(),
                )));
            }
        }

        Ok(ids
            .clone()
            .into_iter()
            .map(|id| results.remove(id))
            .collect())
    }

    /// [`Self::get_records`], with `ConsistentRead` set on every
    /// `BatchGetItem` chunk — the "Consistent BatchGetItem variant" invoices
    /// need (see `db::Handler::get_billable_items_consistent`'s doc
    /// comment). Same chunking/retry behaviour, just not eventually
    /// consistent.
    pub async fn get_records_consistent<R, T>(
        &self,
        name: &str,
        ids: &[T],
    ) -> db::Result<Vec<Option<R>>>
    where
        T: AsRef<str> + Sync,
        R: HasID + 'static,
        Item: TryInto<R, Error = HydrationError>,
    {
        let ids = ids.iter().map(|id| id.as_ref()).collect::<Vec<&str>>();
        let table_name = self.table_name(name);
        let mut results: HashMap<String, R> = HashMap::new();

        for chunk in ids.chunks(100) {
            let mut pending: Vec<HashMap<String, AttributeValue>> = chunk
                .iter()
                .map(|id| HashMap::from([("id".to_string(), AttributeValue::S(id.to_string()))]))
                .collect();

            for attempt in 1..=BATCH_GET_MAX_ATTEMPTS {
                if attempt > 1 {
                    tokio::time::sleep(batch_get_backoff(attempt - 1)).await;
                }

                let resp = self
                    .client
                    .batch_get_item()
                    .request_items(
                        table_name.clone(),
                        KeysAndAttributes::builder()
                            .set_keys(Some(pending.clone()))
                            .consistent_read(true)
                            .build()
                            .map_err(|e| db::Error::Infrastructure(e.to_string()))?,
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;

                batch_record_capacity(
                    &format!("batch_get_consistent {name}"),
                    resp.consumed_capacity(),
                    CapKind::Read,
                );
                if let Some(mut responses) = resp.responses
                    && let Some(items) = responses.remove(&table_name)
                {
                    for item in items {
                        let rec: R = hydrate_item(item)?;
                        results.insert(rec.id().to_string(), rec);
                    }
                }

                pending = unprocessed_keys_for(&table_name, resp.unprocessed_keys);
                if pending.is_empty() {
                    break;
                }
                tracing::warn!(
                    table = %table_name,
                    unprocessed = pending.len(),
                    attempt,
                    "consistent batch_get returned unprocessed keys; retrying"
                );
            }

            if !pending.is_empty() {
                return Err(db::Error::Infrastructure(format!(
                    "batch_get_consistent {table_name}: {} key(s) still unprocessed after {BATCH_GET_MAX_ATTEMPTS} attempts",
                    pending.len(),
                )));
            }
        }

        Ok(ids
            .clone()
            .into_iter()
            .map(|id| results.remove(id))
            .collect())
    }

    /// A strongly consistent `GetItem` by id, generic over the hydrated
    /// type — the single-record counterpart of
    /// [`Self::get_records_consistent`], used for invoice mutations' own
    /// authorization/precondition fetch (see `db::Handler::
    /// get_invoice_consistent`'s doc comment). Mirrors `get_api_token`'s
    /// shape exactly.
    pub async fn get_record_consistent<R>(
        &self,
        op: &'static str,
        name: &str,
        id: &str,
    ) -> db::Result<Option<R>>
    where
        Item: TryInto<R, Error = HydrationError>,
    {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name(name))
            .key("id", AttributeValue::S(id.to_string()))
            .consistent_read(true)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(op, resp.consumed_capacity(), CapKind::Read);
        match resp.item {
            Some(item) => Ok(Some(hydrate_item(item)?)),
            None => Ok(None),
        }
    }

    /// Run a `TransactWriteItems` call — Update/Put/Delete items only (no
    /// `ConditionCheck`, so no extra `dynamodb:ConditionCheckItem` IAM
    /// permission is needed; see CLAUDE.md's "Finance" house rule and the
    /// doc comment on `infra/iam.tf`'s `dynamodb:TransactWriteItems` grant).
    /// This is the first use of DynamoDB transactions in this codebase, so
    /// every invoice mutation that needs one goes through this one helper.
    ///
    /// Returns `Ok(true)` on success, `Ok(false)` when DynamoDB cancelled
    /// the transaction because one or more items' own `condition_expression`
    /// failed — the "someone changed this between read and write" case
    /// every caller maps to a `CONFLICT` — and `Err` for anything else (a
    /// genuine infrastructure failure). A `TransactionCanceledException` can
    /// also be raised by a size/throughput/in-progress-transaction problem;
    /// those are indistinguishable from a condition failure without parsing
    /// `CancellationReasons` per item, which no caller here needs to do
    /// (every condition failure is already the caller's own "reload and
    /// try again" story, and the rarer non-condition cancellations are
    /// safe to surface the same way — the transaction did not commit).
    async fn transact_write(
        &self,
        op: &'static str,
        items: Vec<TransactWriteItem>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .transact_write_items()
            .set_transact_items(Some(items))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                batch_record_capacity(op, r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se)) if se.err().is_transaction_canceled_exception() => {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    // ── document-number counters ──────────────────────────────────────────
    //
    // `attr` names one of the instance counter row's `last_*_number`
    // attributes: the last number handed out, allocated by atomic `ADD` and
    // only ever moved forward otherwise (see `SCHEMA.md`'s "Known issues").

    /// `ADD attr 1` on the instance's counter row; the new value.
    async fn increment_counter(&self, instance_id: &str, attr: &str) -> db::Result<u64> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(instance_id.to_string()))
            .update_expression(format!("ADD {attr} :one"))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .return_values(ReturnValue::UpdatedNew)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "increment_counter",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        resp.attributes
            .as_ref()
            .and_then(|a| a.get(attr))
            .and_then(|v| v.as_n().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| db::Error::Infrastructure(format!("counter update missing {attr}")))
    }

    /// The counter's current value, `0` when unset.
    async fn get_counter(&self, instance_id: &str, attr: &str) -> db::Result<u64> {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(instance_id.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("get_counter", resp.consumed_capacity(), CapKind::Read);
        Ok(resp
            .item
            .as_ref()
            .and_then(|item| item.get(attr))
            .and_then(|v| v.as_n().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0))
    }

    /// Set the counter to `new_value`, conditioned on that not moving it
    /// backward. `Ok(false)` when it would.
    async fn raise_counter(
        &self,
        instance_id: &str,
        attr: &str,
        new_value: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(instance_id.to_string()))
            .update_expression(format!("SET {attr} = :new_value"))
            .condition_expression(format!(
                "attribute_not_exists({attr}) OR {attr} <= :new_value"
            ))
            .expression_attribute_values(":new_value", AttributeValue::N(new_value.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("raise_counter", resp)
    }

    /// Whether a `counter` row (a number reservation) exists — a consistent
    /// read, so a reservation made a moment ago is seen.
    async fn counter_row_exists(&self, id: &str) -> db::Result<bool> {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(id.to_string()))
            .consistent_read(true)
            .projection_expression("id")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "counter_row_exists",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        Ok(resp.item.is_some())
    }
}

/// Read a scan's continuation key back into a cursor.
///
/// A base-table scan's `LastEvaluatedKey` is just the primary key, and every
/// scannable table is hash-keyed on a string `id`. A key of any other shape means
/// the assumption no longer holds, so treat it as the end of the walk rather than
/// guessing.
fn scan_cursor_from_key(key: Option<HashMap<String, AttributeValue>>) -> Option<db::ScanCursor> {
    key?.get("id")
        .and_then(|v| v.as_s().ok())
        .map(|id| db::ScanCursor {
            last_id: id.to_string(),
        })
}

/// How many times a single `BatchGetItem` chunk is sent before giving up. Four
/// retries after the first attempt, which at the backoff below spans roughly
/// 750ms — long enough to ride out an ordinary throttle, short enough not to stall
/// a request.
const BATCH_GET_MAX_ATTEMPTS: usize = 5;

/// Delay before retry number `retry` (1-based): 50ms doubling to a 1s ceiling.
fn batch_get_backoff(retry: usize) -> std::time::Duration {
    let ms = 50u64
        .saturating_mul(1u64 << retry.min(8).saturating_sub(1))
        .min(1000);
    std::time::Duration::from_millis(ms)
}

/// The keys DynamoDB deferred for our table, if any.
///
/// `UnprocessedKeys` is keyed by table name and is absent — not empty — when
/// everything was processed, so both shapes have to mean "nothing left to do".
fn unprocessed_keys_for(
    table_name: &str,
    unprocessed: Option<HashMap<String, KeysAndAttributes>>,
) -> Vec<HashMap<String, AttributeValue>> {
    unprocessed
        .and_then(|mut tables| tables.remove(table_name))
        .map(|ka| ka.keys)
        .unwrap_or_default()
}

/// `BatchWriteItem`'s per-request item limit.
const BATCH_WRITE_MAX_ITEMS: usize = 25;
/// Retries of a batch's unprocessed items, doubling from
/// [`BATCH_WRITE_BACKOFF_MS`] (50 ms … 1.6 s).
const BATCH_WRITE_MAX_RETRIES: u32 = 6;
const BATCH_WRITE_BACKOFF_MS: u64 = 50;

enum CapKind {
    Read,
    Write,
}

fn record_capacity(desc: &str, cap: Option<&ConsumedCapacity>, kind: CapKind) {
    let rcu = cap.and_then(|c| c.read_capacity_units());
    let wcu = cap.and_then(|c| c.write_capacity_units());
    let (rcu, wcu) = if rcu.is_some() || wcu.is_some() {
        (rcu.unwrap_or(0.0), wcu.unwrap_or(0.0))
    } else {
        let total = cap.and_then(|c| c.capacity_units()).unwrap_or(0.0);
        match kind {
            CapKind::Read => (total, 0.0),
            CapKind::Write => (0.0, total),
        }
    };
    let _ = METRICS.try_with(|m| m.record(desc, rcu, wcu));
}

fn batch_record_capacity(desc: &str, caps: &[ConsumedCapacity], kind: CapKind) {
    let rcu_sum: f64 = caps.iter().filter_map(|c| c.read_capacity_units()).sum();
    let wcu_sum: f64 = caps.iter().filter_map(|c| c.write_capacity_units()).sum();
    let (rcu, wcu) = if rcu_sum > 0.0 || wcu_sum > 0.0 {
        (rcu_sum, wcu_sum)
    } else {
        let total: f64 = caps.iter().filter_map(|c| c.capacity_units()).sum();
        match kind {
            CapKind::Read => (total, 0.0),
            CapKind::Write => (0.0, total),
        }
    };
    let _ = METRICS.try_with(|m| m.record(desc, rcu, wcu));
}

/// Hydrate one raw row, tagging any failure with that row's `id`.
///
/// The id is read before the conversion consumes the item, so a row that fails on
/// some *other* attribute can still be named. A row whose `id` is itself unreadable
/// reports no id — the error message then describes the `id` problem directly.
fn hydrate_item<T>(raw: HashMap<String, AttributeValue>) -> HydrationResult<T>
where
    Item: TryInto<T, Error = HydrationError>,
{
    let item = Item(raw);
    let record_id = item.id().ok();
    item.try_into().map_err(|e| e.with_record_id(record_id))
}

/// Hydrate a page of rows, stopping at the first bad one.
///
/// This is the default because production read paths should fail loudly rather
/// than quietly serve a short list. Callers that need to survey every bad row in
/// one pass want [`hydrate_items_lenient`] instead.
fn hydrate_items<T>(items: Option<Vec<HashMap<String, AttributeValue>>>) -> HydrationResult<Vec<T>>
where
    Item: TryInto<T, Error = HydrationError>,
{
    items
        .unwrap_or_default()
        .into_iter()
        .map(hydrate_item)
        .collect()
}

/// Hydrate a page of rows, reporting each row's outcome independently.
///
/// One corrupt row hides every row after it under [`hydrate_items`]. Here the
/// caller sees every failure at once, each already tagged with its record id.
pub fn hydrate_items_lenient<T>(
    items: Option<Vec<HashMap<String, AttributeValue>>>,
) -> Vec<HydrationResult<T>>
where
    Item: TryInto<T, Error = HydrationError>,
{
    items
        .unwrap_or_default()
        .into_iter()
        .map(hydrate_item)
        .collect()
}

/// Run a query to exhaustion, following DynamoDB's 1MB-per-page continuation key.
///
/// `build` is invoked once per page because the SDK's fluent builders are not
/// `Clone`; it must produce an identically-configured request every time.
/// `ExclusiveStartKey` and `ReturnConsumedCapacity` are applied by this helper, and
/// capacity is recorded per page so the metrics reflect the real cost of the full
/// walk.
///
/// The loop breaks only when DynamoDB reports no continuation key. With a
/// `FilterExpression` a page can come back with zero items and still have more to
/// read, so breaking on an empty item list would silently truncate.
pub async fn query_all_items(
    op: &'static str,
    build: impl Fn() -> QueryFluentBuilder,
) -> db::Result<Vec<HashMap<String, AttributeValue>>> {
    let mut items: Vec<HashMap<String, AttributeValue>> = Vec::new();
    let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> = None;

    loop {
        let mut builder = build().return_consumed_capacity(ReturnConsumedCapacity::Total);
        if let Some(esk) = exclusive_start_key.take() {
            builder = builder.set_exclusive_start_key(Some(esk));
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(op, resp.consumed_capacity(), CapKind::Read);

        items.extend(resp.items.unwrap_or_default());
        exclusive_start_key = resp.last_evaluated_key;
        if exclusive_start_key.is_none() {
            return Ok(items);
        }
    }
}

/// [`query_all_items`], hydrated into typed records.
pub async fn query_all<T>(
    op: &'static str,
    build: impl Fn() -> QueryFluentBuilder,
) -> db::Result<Vec<T>>
where
    Item: TryInto<T, Error = HydrationError>,
{
    Ok(hydrate_items(Some(query_all_items(op, build).await?))?)
}

/// Scan equivalent of [`query_all_items`]. Same 1MB paging rules apply.
pub async fn scan_all_items(
    op: &'static str,
    build: impl Fn() -> ScanFluentBuilder,
) -> db::Result<Vec<HashMap<String, AttributeValue>>> {
    let mut items: Vec<HashMap<String, AttributeValue>> = Vec::new();
    let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> = None;

    loop {
        let mut builder = build().return_consumed_capacity(ReturnConsumedCapacity::Total);
        if let Some(esk) = exclusive_start_key.take() {
            builder = builder.set_exclusive_start_key(Some(esk));
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(op, resp.consumed_capacity(), CapKind::Read);

        items.extend(resp.items.unwrap_or_default());
        exclusive_start_key = resp.last_evaluated_key;
        if exclusive_start_key.is_none() {
            return Ok(items);
        }
    }
}

/// [`scan_all_items`], hydrated into typed records.
pub async fn scan_all<T>(
    op: &'static str,
    build: impl Fn() -> ScanFluentBuilder,
) -> db::Result<Vec<T>>
where
    Item: TryInto<T, Error = HydrationError>,
{
    Ok(hydrate_items(Some(scan_all_items(op, build).await?))?)
}

/// Which direction to scan a keyset-paginated GSI query, and whether the
/// fetched page needs reversing before it is returned. Ported from seslogin's
/// `dynamodb.rs` (same name, same signature) — see that file's periods
/// listing for the reference implementation this mirrors.
///
/// `descending` is the list's natural order (newest-activity-first for
/// tickets). `has_after`/`has_before` name which cursor the caller supplied
/// (at most one — `pagination_args` rejects both `first`/`after` combined
/// with `last`/`before` before this is ever called with both true).
fn page_scan_direction(has_after: bool, has_before: bool, descending: bool) -> (bool, bool) {
    let scan_forward = match (has_after, has_before) {
        (true, _) => !descending,
        (false, true) => descending,
        (false, false) => !descending,
    };
    (scan_forward, has_before && !has_after)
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

impl db::Handler for Handler {
    // ── instance ──────────────────────────────────────────────────────────

    async fn get_instances<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Instance>>> {
        self.get_records("instance", ids).await
    }

    async fn get_instance_id_by_slug(&self, slug: &str) -> db::Result<Option<String>> {
        let resp = self
            .client
            .query()
            .table_name(self.table_name("instance"))
            .index_name("slug-index")
            .key_condition_expression("slug = :slug")
            .expression_attribute_values(":slug", AttributeValue::S(slug.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "get_instance_id_by_slug",
            resp.consumed_capacity(),
            CapKind::Read,
        );

        let ids = resp
            .items
            .unwrap_or_default()
            .into_iter()
            .map(|item| Item(item).id())
            .collect::<HydrationResult<Vec<String>>>()?;
        db::at_most_one(ids, || format!("Multiple instances share slug {slug}"))
    }

    async fn create_instance(
        &self,
        name: &str,
        slug: &str,
        from_name: &str,
        signature: &str,
        public_submission_enabled: bool,
        kind: db::InstanceKind,
    ) -> db::Result<db::Instance> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();

        let mut req = self
            .client
            .put_item()
            .table_name(self.table_name("instance"))
            .item("id", AttributeValue::S(id.clone()))
            .item("name", AttributeValue::S(name.to_string()))
            .item("slug", AttributeValue::S(slug.to_string()))
            .item("from_name", AttributeValue::S(from_name.to_string()))
            .item("signature", AttributeValue::S(signature.to_string()))
            .item("created_at", AttributeValue::N(now.to_string()))
            // slug is not itself the primary key, so this cannot enforce
            // uniqueness — it only guards against generating a colliding
            // nanoid, which is astronomically unlikely. See the doc comment on
            // `db::Handler::create_instance`.
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total);
        // Omit-optional-attributes house rule: only written when true/non-Support.
        if public_submission_enabled {
            req = req.item("public_submission_enabled", AttributeValue::Bool(true));
        }
        if kind != db::InstanceKind::Support {
            req = req.item("kind", AttributeValue::S(kind.as_str().to_string()));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_instance", resp.consumed_capacity(), CapKind::Write);

        Ok(db::Instance {
            id,
            name: name.to_string(),
            slug: slug.to_string(),
            kind,
            public_submission_enabled,
            from_name: from_name.to_string(),
            signature: signature.to_string(),
            created_at: now,
            deleted: false,
            business_name: None,
            business_abn: None,
            business_address: None,
            business_phone: None,
            business_email: None,
            payment_details: None,
            gst_registered: false,
            currency: None,
            payment_terms_days: None,
            broadcast_senders: Vec::new(),
            brands: Vec::new(),
            household_events: Vec::new(),
            number_format: db::NumberFormat::default(),
        })
    }

    async fn update_instance(
        &self,
        id: &str,
        change: db::InstanceUpdateShape<'_>,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::InstanceUpdateShape::Fields {
                name,
                from_name,
                signature,
                public_submission_enabled,
            } => {
                let mut update_expr =
                    "SET #n = :name, from_name = :from_name, signature = :signature".to_string();
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("instance"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .expression_attribute_names("#n", "name")
                    .expression_attribute_values(":name", AttributeValue::S(name.to_string()))
                    .expression_attribute_values(
                        ":from_name",
                        AttributeValue::S(from_name.to_string()),
                    )
                    .expression_attribute_values(
                        ":signature",
                        AttributeValue::S(signature.to_string()),
                    );
                if public_submission_enabled {
                    update_expr.push_str(", public_submission_enabled = :pse");
                    req = req.expression_attribute_values(":pse", AttributeValue::Bool(true));
                } else {
                    update_expr.push_str(" REMOVE public_submission_enabled");
                }
                let resp = req
                    .update_expression(update_expr)
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Instance {id}")))?;
                record_capacity("update_instance", resp.consumed_capacity(), CapKind::Write);
            }
            db::InstanceUpdateShape::SetDeleted(deleted) => {
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("instance"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)");
                if deleted {
                    req = req
                        .update_expression("SET deleted = :deleted")
                        .expression_attribute_values(":deleted", AttributeValue::Bool(true));
                } else {
                    req = req.update_expression("REMOVE deleted");
                }
                let resp = req
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Instance {id}")))?;
                record_capacity(
                    "update_instance_deleted",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::InstanceUpdateShape::SetFinanceSettings {
                business_name,
                business_abn,
                business_address,
                business_phone,
                business_email,
                payment_details,
                gst_registered,
                currency,
                payment_terms_days,
            } => {
                let mut sets: Vec<String> = Vec::new();
                let mut removes: Vec<&str> = Vec::new();
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("instance"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)");

                let string_fields: [(&str, &str, Option<&str>); 6] = [
                    (":bn", "business_name", business_name),
                    (":ba", "business_abn", business_abn),
                    (":bad", "business_address", business_address),
                    (":bp", "business_phone", business_phone),
                    (":be", "business_email", business_email),
                    (":pd", "payment_details", payment_details),
                    // currency handled separately below (own placeholder).
                ];
                for (placeholder, attr, value) in string_fields {
                    match value {
                        Some(v) => {
                            sets.push(format!("{attr} = {placeholder}"));
                            req = req.expression_attribute_values(
                                placeholder,
                                AttributeValue::S(v.to_string()),
                            );
                        }
                        None => removes.push(attr),
                    }
                }
                match currency {
                    Some(c) => {
                        sets.push("currency = :cur".to_string());
                        req = req
                            .expression_attribute_values(":cur", AttributeValue::S(c.to_string()));
                    }
                    None => removes.push("currency"),
                }
                match payment_terms_days {
                    Some(d) => {
                        sets.push("payment_terms_days = :terms".to_string());
                        req = req.expression_attribute_values(
                            ":terms",
                            AttributeValue::N(d.to_string()),
                        );
                    }
                    None => removes.push("payment_terms_days"),
                }
                // Omit-optional-attributes house rule: only ever written `true`.
                if gst_registered {
                    sets.push("gst_registered = :gst".to_string());
                    req = req.expression_attribute_values(":gst", AttributeValue::Bool(true));
                } else {
                    removes.push("gst_registered");
                }

                let mut update_expr = String::new();
                if !sets.is_empty() {
                    update_expr.push_str("SET ");
                    update_expr.push_str(&sets.join(", "));
                }
                if !removes.is_empty() {
                    if !update_expr.is_empty() {
                        update_expr.push(' ');
                    }
                    update_expr.push_str("REMOVE ");
                    update_expr.push_str(&removes.join(", "));
                }
                let resp = req
                    .update_expression(update_expr)
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Instance {id}")))?;
                record_capacity(
                    "update_instance_finance_settings",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::InstanceUpdateShape::SetNumberFormat(format) => {
                let (expr, values) = set_remove_expression(
                    vec![
                        (
                            "invoice_number_prefix",
                            ":ip",
                            format.invoice_prefix.clone().map(AttributeValue::S),
                        ),
                        (
                            "credit_note_number_prefix",
                            ":cp",
                            format.credit_note_prefix.clone().map(AttributeValue::S),
                        ),
                        (
                            "number_padding",
                            ":np",
                            format.padding.map(|p| AttributeValue::N(p.to_string())),
                        ),
                    ],
                    &[],
                );
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("instance"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression(expr);
                for (placeholder, value) in values {
                    req = req.expression_attribute_values(placeholder, value);
                }
                let resp = req
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Instance {id}")))?;
                record_capacity(
                    "update_instance_number_format",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
        }
        Ok(())
    }

    async fn list_instances(&self) -> db::Result<Vec<db::Instance>> {
        scan_all("list_instances", || {
            self.client.scan().table_name(self.table_name("instance"))
        })
        .await
    }

    // ── inbound_address ──────────────────────────────────────────────────────

    async fn create_inbound_address(
        &self,
        address: &str,
        instance_id: &str,
        kind: db::AddressKind,
    ) -> db::Result<db::InboundAddress> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("inbound_address"))
            .item("address", AttributeValue::S(address.to_string()))
            .item("instance_id", AttributeValue::S(instance_id.to_string()))
            .item("kind", AttributeValue::S(kind.as_str().to_string()))
            .item("created_at", AttributeValue::N(now.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "create_inbound_address",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(db::InboundAddress {
            address: address.to_string(),
            instance_id: instance_id.to_string(),
            kind,
            created_at: now,
        })
    }

    async fn get_inbound_address(&self, address: &str) -> db::Result<Option<db::InboundAddress>> {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("inbound_address"))
            .key("address", AttributeValue::S(address.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "get_inbound_address",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        match resp.item {
            Some(item) => Ok(Some(hydrate_item(item)?)),
            None => Ok(None),
        }
    }

    async fn delete_inbound_address(&self, address: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("inbound_address"))
            .key("address", AttributeValue::S(address.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    async fn list_inbound_addresses_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::InboundAddress>> {
        query_all("list_inbound_addresses_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("inbound_address"))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    // ── membership ────────────────────────────────────────────────────────

    async fn create_membership(
        &self,
        user_id: &str,
        instance_id: &str,
        role: db::MembershipRole,
    ) -> db::Result<db::Membership> {
        self.ensure_writable()?;
        let id = new_id();
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("membership"))
            .item("id", AttributeValue::S(id.clone()))
            .item("user_id", AttributeValue::S(user_id.to_string()))
            .item("instance_id", AttributeValue::S(instance_id.to_string()))
            .item("role", AttributeValue::S(role.as_str().to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "create_membership",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(db::Membership {
            id,
            user_id: user_id.to_string(),
            instance_id: instance_id.to_string(),
            role,
            // No `notify_*` attributes are written here — per the
            // omit-optional-attributes house rule, a brand-new membership
            // (and one re-added after removal) starts at
            // `NotificationSettings::default()` by simple absence.
            notification_settings: db::NotificationSettings::default(),
        })
    }

    async fn delete_membership(&self, id: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("membership"))
            .key("id", AttributeValue::S(id.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    async fn update_membership_role(&self, id: &str, role: db::MembershipRole) -> db::Result<()> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("membership"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id)")
            .update_expression("SET #r = :role")
            .expression_attribute_names("#r", "role")
            .expression_attribute_values(":role", AttributeValue::S(role.as_str().to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| map_update_err(e, format!("Membership {id}")))?;
        record_capacity(
            "update_membership_role",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(())
    }

    async fn update_membership_notification_settings(
        &self,
        id: &str,
        patch: &db::NotificationSettingsPatch,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        if patch.is_empty() {
            // No fields set — nothing to write. An `UpdateItem` with an
            // empty `SET` clause is a request error, not a no-op, so this
            // has to be caught here rather than left to DynamoDB.
            return Ok(());
        }

        let fields: [(&str, &str, Option<bool>); 5] = [
            (":nt", "notify_new_ticket", patch.new_ticket),
            (":am", "notify_assigned_to_me", patch.assigned_to_me),
            (
                ":amu",
                "notify_assigned_to_me_updated",
                patch.assigned_to_me_updated,
            ),
            (":uu", "notify_unassigned_updated", patch.unassigned_updated),
            (
                ":aou",
                "notify_assigned_to_others_updated",
                patch.assigned_to_others_updated,
            ),
        ];

        let mut sets = Vec::new();
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("membership"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id)");
        for (placeholder, attr, value) in fields {
            if let Some(v) = value {
                sets.push(format!("{attr} = {placeholder}"));
                req = req.expression_attribute_values(placeholder, AttributeValue::Bool(v));
            }
        }

        let resp = req
            .update_expression(format!("SET {}", sets.join(", ")))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| map_update_err(e, format!("Membership {id}")))?;
        record_capacity(
            "update_membership_notification_settings",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(())
    }

    async fn list_memberships_by_user(&self, user_id: &str) -> db::Result<Vec<db::Membership>> {
        query_all("list_memberships_by_user", || {
            self.client
                .query()
                .table_name(self.table_name("membership"))
                .index_name("user_id-index")
                .key_condition_expression("user_id = :user_id")
                .expression_attribute_values(":user_id", AttributeValue::S(user_id.to_string()))
        })
        .await
    }

    async fn list_memberships_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::Membership>> {
        query_all("list_memberships_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("membership"))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    // ── user ──────────────────────────────────────────────────────────────

    async fn get_users<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::User>>> {
        self.get_records("user", ids).await
    }

    async fn get_user_id_by_email(&self, email: &str) -> db::Result<Option<String>> {
        let resp = self
            .client
            .query()
            .table_name(self.table_name("user"))
            .index_name("email-index")
            .key_condition_expression("email = :email")
            .expression_attribute_values(":email", AttributeValue::S(email.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "get_user_id_by_email",
            resp.consumed_capacity(),
            CapKind::Read,
        );

        let ids = resp
            .items
            .unwrap_or_default()
            .into_iter()
            .map(|item| Item(item).id())
            .collect::<HydrationResult<Vec<String>>>()?;
        db::at_most_one(ids, || format!("Multiple users share email {email}"))
    }

    async fn create_user(&self, email: &str, name: &str) -> db::Result<db::User> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();

        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("user"))
            .item("id", AttributeValue::S(id.clone()))
            .item("email", AttributeValue::S(email.to_string()))
            .item("name", AttributeValue::S(name.to_string()))
            .item("enabled", AttributeValue::Bool(true))
            .item("created_at", AttributeValue::N(now.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_user", resp.consumed_capacity(), CapKind::Write);

        Ok(db::User {
            id,
            email: email.to_string(),
            name: name.to_string(),
            enabled: true,
            created_at: now,
            access_time: None,
            superuser: false,
        })
    }

    async fn list_users(&self) -> db::Result<Vec<db::User>> {
        scan_all("list_users", || {
            self.client.scan().table_name(self.table_name("user"))
        })
        .await
    }

    async fn update_user(&self, id: &str, change: db::UserUpdateShape<'_>) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::UserUpdateShape::Fields { name, enabled } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("user"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET #n = :name, enabled = :enabled")
                    .expression_attribute_names("#n", "name")
                    .expression_attribute_values(":name", AttributeValue::S(name.to_string()))
                    .expression_attribute_values(":enabled", AttributeValue::Bool(enabled))
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("User {id}")))?;
                record_capacity("update_user", resp.consumed_capacity(), CapKind::Write);
            }
            db::UserUpdateShape::AccessTime => {
                let now = crate::clock::now_sec();
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("user"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET access_time = :access_time")
                    .expression_attribute_values(":access_time", AttributeValue::N(now.to_string()))
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("User {id}")))?;
                record_capacity(
                    "update_user_access_time",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::UserUpdateShape::SetSuperuser(superuser) => {
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("user"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)");
                if superuser {
                    req = req
                        .update_expression("SET superuser = :superuser")
                        .expression_attribute_values(":superuser", AttributeValue::Bool(true));
                } else {
                    req = req.update_expression("REMOVE superuser");
                }
                let resp = req
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("User {id}")))?;
                record_capacity(
                    "update_user_superuser",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::UserUpdateShape::SetEmail { email } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("user"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET email = :email")
                    .expression_attribute_values(":email", AttributeValue::S(email.to_string()))
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("User {id}")))?;
                record_capacity(
                    "update_user_email",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
        }
        Ok(())
    }

    // ── login_code ────────────────────────────────────────────────────────

    async fn put_login_code(
        &self,
        email: &str,
        code_hash: &str,
        expires_at: u64,
        now: u64,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("login_code"))
            .item("email", AttributeValue::S(email.to_string()))
            .item("code_hash", AttributeValue::S(code_hash.to_string()))
            .item("expires_at", AttributeValue::N(expires_at.to_string()))
            .item("attempts", AttributeValue::N("0".to_string()))
            .item("last_sent_at", AttributeValue::N(now.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("put_login_code", resp.consumed_capacity(), CapKind::Write);
        Ok(())
    }

    async fn get_login_code(&self, email: &str) -> db::Result<Option<db::LoginCode>> {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("login_code"))
            .key("email", AttributeValue::S(email.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("get_login_code", resp.consumed_capacity(), CapKind::Read);
        match resp.item {
            Some(item) => Ok(Some(hydrate_item(item)?)),
            None => Ok(None),
        }
    }

    async fn delete_login_code(&self, email: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("login_code"))
            .key("email", AttributeValue::S(email.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    async fn increment_login_code_attempts(&self, email: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .update_item()
            .table_name(self.table_name("login_code"))
            .key("email", AttributeValue::S(email.to_string()))
            .update_expression("ADD attempts :one")
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    // ── user_token ────────────────────────────────────────────────────────

    async fn create_user_token(
        &self,
        id: &str,
        token_hash: &str,
        user_id: &str,
        expires_at: u64,
    ) -> db::Result<db::UserToken> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("user_token"))
            .item("id", AttributeValue::S(id.to_string()))
            .item("token_hash", AttributeValue::S(token_hash.to_string()))
            .item("user_id", AttributeValue::S(user_id.to_string()))
            .item("created_at", AttributeValue::N(now.to_string()))
            .item("expires_at", AttributeValue::N(expires_at.to_string()))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "create_user_token",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(db::UserToken {
            id: id.to_string(),
            token_hash: token_hash.to_string(),
            user_id: user_id.to_string(),
            created_at: now,
            expires_at,
            last_used_at: None,
        })
    }

    async fn get_user_token(&self, id: &str) -> db::Result<Option<db::UserToken>> {
        // Strongly consistent GetItem by the id embedded in the token, same
        // reasoning as get_api_token: a just-issued session must authenticate
        // on its very first request.
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("user_token"))
            .key("id", AttributeValue::S(id.to_string()))
            .consistent_read(true)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("get_user_token", resp.consumed_capacity(), CapKind::Read);
        match resp.item {
            Some(item) => Ok(Some(hydrate_item(item)?)),
            None => Ok(None),
        }
    }

    async fn update_user_token(
        &self,
        id: &str,
        change: db::UserTokenUpdateShape,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::UserTokenUpdateShape::TouchLastUsed => {
                let now = crate::clock::now_sec();
                let new_expires_at = crate::expire::ExpirePolicy::UserToken.expires_at(now);
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("user_token"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET last_used_at = :last_used_at, expires_at = :expires_at")
                    .expression_attribute_values(
                        ":last_used_at",
                        AttributeValue::N(now.to_string()),
                    )
                    .expression_attribute_values(
                        ":expires_at",
                        AttributeValue::N(new_expires_at.to_string()),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("UserToken {id}")))?;
                record_capacity(
                    "update_user_token",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
        }
        Ok(())
    }

    async fn delete_user_token(&self, id: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("user_token"))
            .key("id", AttributeValue::S(id.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    // ── oauth_grant ───────────────────────────────────────────────────────

    async fn create_oauth_grant(&self, grant: &db::OAuthGrant) -> db::Result<()> {
        self.ensure_writable()?;
        let mut req = self
            .client
            .put_item()
            .table_name(self.table_name("oauth_grant"))
            .item("id", AttributeValue::S(grant.id.clone()))
            .item("user_id", AttributeValue::S(grant.user_id.clone()))
            .item("client_id", AttributeValue::S(grant.client_id.clone()))
            .item("client_name", AttributeValue::S(grant.client_name.clone()))
            .item(
                "redirect_uri",
                AttributeValue::S(grant.redirect_uri.clone()),
            )
            .item("resource", AttributeValue::S(grant.resource.clone()))
            .item("scope", AttributeValue::S(grant.scope.clone()))
            .item(
                "access_token_hash",
                AttributeValue::S(grant.access_token_hash.clone()),
            )
            .item(
                "access_expires_at",
                AttributeValue::N(grant.access_expires_at.to_string()),
            )
            .item(
                "refresh_token_hash",
                AttributeValue::S(grant.refresh_token_hash.clone()),
            )
            .item(
                "refresh_expires_at",
                AttributeValue::N(grant.refresh_expires_at.to_string()),
            )
            .item(
                "expires_at",
                AttributeValue::N(grant.expires_at.to_string()),
            )
            .item(
                "created_at",
                AttributeValue::N(grant.created_at.to_string()),
            )
            .condition_expression("attribute_not_exists(id)");
        // Optional attribute: omit rather than write Null (see CLAUDE.md).
        if let Some(last_used_at) = grant.last_used_at {
            req = req.item("last_used_at", AttributeValue::N(last_used_at.to_string()));
        }
        if let Some(instance_ids) = grant.instance_ids.as_ref().filter(|ids| !ids.is_empty()) {
            req = req.item("instance_ids", AttributeValue::Ss(instance_ids.clone()));
        }
        if grant.read_only {
            req = req.item("read_only", AttributeValue::Bool(true));
        }
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "create_oauth_grant",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(())
    }

    async fn get_oauth_grant(&self, id: &str) -> db::Result<Option<db::OAuthGrant>> {
        // Strongly consistent, same reasoning as get_api_token.
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("oauth_grant"))
            .key("id", AttributeValue::S(id.to_string()))
            .consistent_read(true)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("get_oauth_grant", resp.consumed_capacity(), CapKind::Read);
        match resp.item {
            Some(item) => Ok(Some(hydrate_item(item)?)),
            None => Ok(None),
        }
    }

    async fn update_oauth_grant(
        &self,
        id: &str,
        change: db::OAuthGrantUpdateShape,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::OAuthGrantUpdateShape::Rotate {
                expected_refresh_token_hash,
                access_token_hash,
                access_expires_at,
                refresh_token_hash,
                refresh_expires_at,
            } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("oauth_grant"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression(
                        "attribute_exists(id) AND refresh_token_hash = :expected_refresh_token_hash",
                    )
                    .update_expression(
                        "SET access_token_hash = :access_token_hash, \
                         access_expires_at = :access_expires_at, \
                         refresh_token_hash = :refresh_token_hash, \
                         refresh_expires_at = :refresh_expires_at",
                    )
                    .expression_attribute_values(
                        ":expected_refresh_token_hash",
                        AttributeValue::S(expected_refresh_token_hash),
                    )
                    .expression_attribute_values(
                        ":access_token_hash",
                        AttributeValue::S(access_token_hash),
                    )
                    .expression_attribute_values(
                        ":access_expires_at",
                        AttributeValue::N(access_expires_at.to_string()),
                    )
                    .expression_attribute_values(
                        ":refresh_token_hash",
                        AttributeValue::S(refresh_token_hash),
                    )
                    .expression_attribute_values(
                        ":refresh_expires_at",
                        AttributeValue::N(refresh_expires_at.to_string()),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("OAuthGrant {id}")))?;
                record_capacity(
                    "update_oauth_grant",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::OAuthGrantUpdateShape::SetLimits {
                instance_ids,
                read_only,
            } => {
                let mut sets: Vec<&str> = Vec::new();
                let mut removes: Vec<&str> = Vec::new();
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("oauth_grant"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)");
                match instance_ids.filter(|ids| !ids.is_empty()) {
                    Some(ids) => {
                        sets.push("instance_ids = :instance_ids");
                        req = req
                            .expression_attribute_values(":instance_ids", AttributeValue::Ss(ids));
                    }
                    None => removes.push("instance_ids"),
                }
                if read_only {
                    sets.push("read_only = :read_only");
                    req = req.expression_attribute_values(":read_only", AttributeValue::Bool(true));
                } else {
                    removes.push("read_only");
                }
                let mut expr = String::new();
                if !sets.is_empty() {
                    expr.push_str(&format!("SET {}", sets.join(", ")));
                }
                if !removes.is_empty() {
                    if !expr.is_empty() {
                        expr.push(' ');
                    }
                    expr.push_str(&format!("REMOVE {}", removes.join(", ")));
                }
                let resp = req
                    .update_expression(expr)
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("OAuthGrant {id}")))?;
                record_capacity(
                    "update_oauth_grant",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::OAuthGrantUpdateShape::TouchLastUsed => {
                let now = crate::clock::now_sec();
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("oauth_grant"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET last_used_at = :last_used_at")
                    .expression_attribute_values(
                        ":last_used_at",
                        AttributeValue::N(now.to_string()),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("OAuthGrant {id}")))?;
                record_capacity(
                    "update_oauth_grant",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
        }
        Ok(())
    }

    async fn delete_oauth_grant(&self, id: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("oauth_grant"))
            .key("id", AttributeValue::S(id.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    async fn list_oauth_grants_by_user(&self, user_id: &str) -> db::Result<Vec<db::OAuthGrant>> {
        query_all("list_oauth_grants_by_user", || {
            self.client
                .query()
                .table_name(self.table_name("oauth_grant"))
                .index_name("user_id-index")
                .key_condition_expression("user_id = :user_id")
                .expression_attribute_values(":user_id", AttributeValue::S(user_id.to_string()))
        })
        .await
    }

    // ── api_token ─────────────────────────────────────────────────────────

    async fn create_api_token(
        &self,
        id: &str,
        instance_id: &str,
        name: &str,
        token_hash: &str,
        created_by_user_id: &str,
    ) -> db::Result<db::ApiToken> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("api_token"))
            .item("id", AttributeValue::S(id.to_string()))
            .item("instance_id", AttributeValue::S(instance_id.to_string()))
            .item("name", AttributeValue::S(name.to_string()))
            .item("token_hash", AttributeValue::S(token_hash.to_string()))
            .item("enabled", AttributeValue::Bool(true))
            .item("created_at", AttributeValue::N(now.to_string()))
            .item(
                "created_by_user_id",
                AttributeValue::S(created_by_user_id.to_string()),
            )
            // Same astronomically-unlikely-collision guard as
            // create_instance's identically-shaped condition — `id` here is
            // caller-supplied (see db::Handler::create_api_token's doc
            // comment), not generated by this method, but the invariant it
            // protects is the same.
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_api_token", resp.consumed_capacity(), CapKind::Write);
        Ok(db::ApiToken {
            id: id.to_string(),
            instance_id: instance_id.to_string(),
            name: name.to_string(),
            token_hash: token_hash.to_string(),
            enabled: true,
            created_at: now,
            created_by_user_id: created_by_user_id.to_string(),
            last_used_at: None,
        })
    }

    async fn get_api_token(&self, id: &str) -> db::Result<Option<db::ApiToken>> {
        // Strongly consistent GetItem by id — see db::ApiToken's doc comment
        // for why this table has no token_hash GSI to look up by instead.
        // Not `get_records`: its BatchGetItem is eventually consistent, which
        // would reopen exactly the window the id-in-token design closes — a
        // just-minted token failing its first use, or a just-disabled one
        // still being accepted.
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("api_token"))
            .key("id", AttributeValue::S(id.to_string()))
            .consistent_read(true)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("get_api_token", resp.consumed_capacity(), CapKind::Read);
        match resp.item {
            Some(item) => Ok(Some(hydrate_item(item)?)),
            None => Ok(None),
        }
    }

    async fn list_api_tokens_by_instance(
        &self,
        instance_id: &str,
    ) -> db::Result<Vec<db::ApiToken>> {
        query_all("list_api_tokens_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("api_token"))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    async fn update_api_token(
        &self,
        id: &str,
        change: db::ApiTokenUpdateShape<'_>,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::ApiTokenUpdateShape::Fields { name, enabled } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("api_token"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET #n = :name, enabled = :enabled")
                    .expression_attribute_names("#n", "name")
                    .expression_attribute_values(":name", AttributeValue::S(name.to_string()))
                    .expression_attribute_values(":enabled", AttributeValue::Bool(enabled))
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("ApiToken {id}")))?;
                record_capacity(
                    "update_api_token_fields",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::ApiTokenUpdateShape::TouchLastUsed => {
                let now = crate::clock::now_sec();
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("api_token"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET last_used_at = :last_used_at")
                    .expression_attribute_values(
                        ":last_used_at",
                        AttributeValue::N(now.to_string()),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("ApiToken {id}")))?;
                record_capacity(
                    "update_api_token_touch_last_used",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
        }
        Ok(())
    }

    async fn delete_api_token(&self, id: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("api_token"))
            .key("id", AttributeValue::S(id.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    // ── client ────────────────────────────────────────────────────────────

    async fn create_client(
        &self,
        instance_id: &str,
        fields: &db::ClientFields,
    ) -> db::Result<db::Client> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let mut item: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), AttributeValue::S(id.clone())),
            (
                "instance_id".to_string(),
                AttributeValue::S(instance_id.to_string()),
            ),
            ("created_at".to_string(), AttributeValue::N(now.to_string())),
            ("updated_at".to_string(), AttributeValue::N(now.to_string())),
        ]);
        for (name, _, value) in client_attributes(fields) {
            let name = if name == "#n" { "name" } else { name };
            if let Some(v) = value {
                item.insert(name.to_string(), v);
            }
        }
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("client"))
            .set_item(Some(item))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_client", resp.consumed_capacity(), CapKind::Write);
        Ok(db::Client {
            id,
            instance_id: instance_id.to_string(),
            fields: fields.clone(),
            archived: false,
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_clients<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Client>>> {
        self.get_records("client", ids).await
    }

    async fn list_clients_by_instance(&self, instance_id: &str) -> db::Result<Vec<db::Client>> {
        query_all("list_clients_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("client"))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    async fn update_client(
        &self,
        id: &str,
        fields: &db::ClientFields,
        archived: bool,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let mut attrs = client_attributes(fields);
        // Omit-optional-attributes house rule: only ever written `true`.
        attrs.push((
            "archived",
            ":archived",
            archived.then_some(AttributeValue::Bool(true)),
        ));
        let (expr, values) = set_remove_expression(attrs, &["updated_at = :updated_at"]);
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("client"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id)")
            .expression_attribute_names("#n", "name")
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()))
            .update_expression(expr);
        for (placeholder, value) in values {
            req = req.expression_attribute_values(placeholder, value);
        }
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| map_update_err(e, format!("Client {id}")))?;
        record_capacity("update_client", resp.consumed_capacity(), CapKind::Write);
        Ok(())
    }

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

    async fn set_household_receipt_items(
        &self,
        receipt: &db::HouseholdReceipt,
        items: &[db::HouseholdReceiptItem],
        total_cents: i64,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        self.batch_put_items(
            "household_receipt_item",
            "set_household_receipt_items",
            items.iter().map(household_receipt_item_item).collect(),
        )
        .await?;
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

    // ── project ───────────────────────────────────────────────────────────

    async fn create_project(
        &self,
        instance_id: &str,
        fields: &db::ProjectFields,
    ) -> db::Result<db::Project> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let mut item: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), AttributeValue::S(id.clone())),
            (
                "instance_id".to_string(),
                AttributeValue::S(instance_id.to_string()),
            ),
            ("created_at".to_string(), AttributeValue::N(now.to_string())),
            ("updated_at".to_string(), AttributeValue::N(now.to_string())),
        ]);
        for (name, _, value) in project_attributes(fields) {
            let name = match name {
                "#n" => "name",
                "#ref" => "reference",
                other => other,
            };
            if let Some(v) = value {
                item.insert(name.to_string(), v);
            }
        }
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("project"))
            .set_item(Some(item))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_project", resp.consumed_capacity(), CapKind::Write);
        Ok(db::Project {
            id,
            instance_id: instance_id.to_string(),
            client_id: fields.client_id.clone(),
            name: fields.name.clone(),
            reference: fields.reference.clone(),
            default_unit_price_cents: fields.default_unit_price_cents,
            brand_id: fields.brand_id.clone(),
            archived: false,
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_projects<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Project>>> {
        self.get_records("project", ids).await
    }

    async fn list_projects_by_instance(&self, instance_id: &str) -> db::Result<Vec<db::Project>> {
        query_all("list_projects_by_instance", || {
            self.client
                .query()
                .table_name(self.table_name("project"))
                .index_name("instance_id-index")
                .key_condition_expression("instance_id = :instance_id")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
        })
        .await
    }

    async fn update_project(&self, id: &str, change: db::ProjectUpdateShape<'_>) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::ProjectUpdateShape::Fields { fields, archived } => {
                let now = crate::clock::now_sec();
                let mut attrs = project_attributes(fields);
                // Omit-optional-attributes house rule: only ever written `true`.
                attrs.push((
                    "archived",
                    ":archived",
                    archived.then_some(AttributeValue::Bool(true)),
                ));
                let (expr, values) = set_remove_expression(attrs, &["updated_at = :updated_at"]);
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("project"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .expression_attribute_names("#n", "name")
                    // "reference" is a DynamoDB reserved keyword and cannot
                    // appear literally in an update/condition/projection
                    // expression — aliased via #ref like #n above.
                    .expression_attribute_names("#ref", "reference")
                    .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()))
                    .update_expression(expr);
                for (placeholder, value) in values {
                    req = req.expression_attribute_values(placeholder, value);
                }
                let resp = req
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Project {id}")))?;
                record_capacity("update_project", resp.consumed_capacity(), CapKind::Write);
            }
        }
        Ok(())
    }

    // ── billable_item ─────────────────────────────────────────────────────
    //
    // `date` is a DynamoDB reserved word: every expression that names it
    // aliases it as `#d`. (Raw attribute names in an `Item`/`Key`/
    // `ExclusiveStartKey` map are not expressions and need no alias.)

    async fn create_billable_item(
        &self,
        item: &db::NewBillableItem<'_>,
    ) -> db::Result<db::BillableItem> {
        self.ensure_writable()?;
        let (row, record) = billable_item_row(item, None, None);
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("billable_item"))
            .set_item(Some(row))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "create_billable_item",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(record)
    }

    async fn rebill_expense(
        &self,
        expense_id: &str,
        item: &db::NewBillableItem<'_>,
    ) -> db::Result<Option<db::BillableItem>> {
        self.ensure_writable()?;
        let (row, record) = billable_item_row(item, Some(expense_id), None);
        let put_item = Put::builder()
            .table_name(self.table_name("billable_item"))
            .set_item(Some(row))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let update_expense = Update::builder()
            .table_name(self.table_name("expense"))
            .key("id", AttributeValue::S(expense_id.to_string()))
            .update_expression("SET billable_item_id = :item_id")
            .condition_expression("attribute_exists(id) AND attribute_not_exists(billable_item_id)")
            .expression_attribute_values(":item_id", AttributeValue::S(record.id.clone()))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let committed = self
            .transact_write(
                "rebill_expense",
                vec![
                    TransactWriteItem::builder().put(put_item).build(),
                    TransactWriteItem::builder().update(update_expense).build(),
                ],
            )
            .await?;
        Ok(committed.then_some(record))
    }

    async fn get_billable_items<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::BillableItem>>> {
        self.get_records("billable_item", ids).await
    }

    async fn get_billable_items_consistent<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::BillableItem>>> {
        self.get_records_consistent("billable_item", ids).await
    }

    async fn update_billable_item(
        &self,
        id: &str,
        invoice_id: Option<&str>,
        change: db::BillableItemUpdateShape<'_>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let db::BillableItemUpdateShape::Fields {
            date,
            description,
            quantity_hundredths,
            unit_price_cents,
            unit,
            discount,
            gst_free,
        } = change;
        let now = crate::clock::now_sec();
        // Omit-optional-attributes house rule: `gst_free` is only ever
        // written `true`, `kind` only `discount`, and an absent `unit` is
        // `REMOVE`d. `unit` is a reserved word, aliased `#unit`.
        let optional: [(&str, &str, Option<AttributeValue>); 3] = [
            (
                "gst_free",
                ":gst_free",
                gst_free.then_some(AttributeValue::Bool(true)),
            ),
            (
                "#unit",
                ":unit",
                unit.map(|u| AttributeValue::S(u.to_string())),
            ),
            (
                "kind",
                ":kind",
                discount.then(|| AttributeValue::S(BILLABLE_ITEM_KIND_DISCOUNT.to_string())),
            ),
        ];
        let mut update_expr = "SET #d = :date, description = :description, \
             quantity_hundredths = :qty, unit_price_cents = :price, \
             updated_at = :updated_at"
            .to_string();
        let mut removes: Vec<&str> = Vec::new();
        let mut optional_values: Vec<(&str, AttributeValue)> = Vec::new();
        for (attr, placeholder, value) in optional {
            match value {
                Some(v) => {
                    update_expr.push_str(&format!(", {attr} = {placeholder}"));
                    optional_values.push((placeholder, v));
                }
                None => removes.push(attr),
            }
        }
        if !removes.is_empty() {
            update_expr.push_str(" REMOVE ");
            update_expr.push_str(&removes.join(", "));
        }

        let Some(invoice_id) = invoice_id else {
            // Unbilled item: unchanged from before invoices existed — a
            // plain conditional UpdateItem.
            let resp = self
                .client
                .update_item()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(id.to_string()))
                .update_expression(update_expr.clone())
                .condition_expression("attribute_exists(id) AND attribute_not_exists(invoice_id)")
                .expression_attribute_names("#d", "date")
                .expression_attribute_names("#unit", "unit")
                .expression_attribute_values(":date", AttributeValue::S(date.to_string()))
                .expression_attribute_values(
                    ":description",
                    AttributeValue::S(description.to_string()),
                )
                .expression_attribute_values(
                    ":qty",
                    AttributeValue::N(quantity_hundredths.to_string()),
                )
                .expression_attribute_values(
                    ":price",
                    AttributeValue::N(unit_price_cents.to_string()),
                )
                .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()));
            let resp = optional_values
                .iter()
                .fold(resp, |req, (p, v)| {
                    req.expression_attribute_values(*p, v.clone())
                })
                .return_consumed_capacity(ReturnConsumedCapacity::Total)
                .send()
                .await;
            return match resp {
                Ok(r) => {
                    record_capacity(
                        "update_billable_item",
                        r.consumed_capacity(),
                        CapKind::Write,
                    );
                    Ok(true)
                }
                Err(SdkError::ServiceError(ref se))
                    if se.err().is_conditional_check_failed_exception() =>
                {
                    Ok(false)
                }
                Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
            };
        };

        // The item is on a draft invoice (the caller has already rejected a
        // finalized one) — a TransactWriteItems that also bumps the
        // invoice's `version`, conditioned on it still being a draft. See
        // `db::Handler::update_billable_item`'s doc comment.
        let update_item = Update::builder()
            .table_name(self.table_name("billable_item"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression(update_expr)
            .condition_expression("attribute_exists(id) AND invoice_id = :invoice_id")
            .expression_attribute_names("#d", "date")
            .expression_attribute_names("#unit", "unit")
            .expression_attribute_values(":date", AttributeValue::S(date.to_string()))
            .expression_attribute_values(":description", AttributeValue::S(description.to_string()))
            .expression_attribute_values(":qty", AttributeValue::N(quantity_hundredths.to_string()))
            .expression_attribute_values(":price", AttributeValue::N(unit_price_cents.to_string()))
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":invoice_id", AttributeValue::S(invoice_id.to_string()));
        let update_item = optional_values
            .into_iter()
            .fold(update_item, |req, (p, v)| {
                req.expression_attribute_values(p, v)
            })
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET updated_at = :now ADD #v :one")
            .condition_expression("attribute_exists(id) AND #status = :draft")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        self.transact_write(
            "update_billable_item_on_draft_invoice",
            vec![
                TransactWriteItem::builder().update(update_item).build(),
                TransactWriteItem::builder().update(update_invoice).build(),
            ],
        )
        .await
    }

    async fn delete_billable_item(
        &self,
        id: &str,
        source_expense_id: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        if let Some(expense_id) = source_expense_id {
            // A re-billed expense: free the expense up again in the same
            // transaction, so it can never point at an item that's gone.
            let delete_item = Delete::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(id.to_string()))
                .condition_expression(
                    "attribute_exists(id) AND attribute_not_exists(invoice_id) \
                     AND source_expense_id = :expense_id",
                )
                .expression_attribute_values(
                    ":expense_id",
                    AttributeValue::S(expense_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            let update_expense = Update::builder()
                .table_name(self.table_name("expense"))
                .key("id", AttributeValue::S(expense_id.to_string()))
                .update_expression("REMOVE billable_item_id")
                .condition_expression("billable_item_id = :item_id")
                .expression_attribute_values(":item_id", AttributeValue::S(id.to_string()))
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            return self
                .transact_write(
                    "delete_rebilled_item",
                    vec![
                        TransactWriteItem::builder().delete(delete_item).build(),
                        TransactWriteItem::builder().update(update_expense).build(),
                    ],
                )
                .await;
        }
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("billable_item"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression(
                "attribute_exists(id) AND attribute_not_exists(invoice_id) \
                 AND attribute_not_exists(source_expense_id)",
            )
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(
                    "delete_billable_item",
                    r.consumed_capacity(),
                    CapKind::Write,
                );
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn list_billable_items(
        &self,
        scope: db::BillableItemScope<'_>,
        filter: db::BillableItemFilter,
        page: db::ListBillableItemsPage,
    ) -> db::Result<Vec<db::BillableItem>> {
        let fetch_limit = usize::try_from(page.limit).unwrap_or(0);
        if fetch_limit == 0 {
            return Ok(Vec::new());
        }
        let (index_name, key_attr, key_value) = match scope {
            db::BillableItemScope::Instance(id) => ("instance_id-date-index", "instance_id", id),
            db::BillableItemScope::Project(id) => ("project_id-date-index", "project_id", id),
        };
        let filter_expression = match filter {
            db::BillableItemFilter::All => None,
            db::BillableItemFilter::Unbilled => Some("attribute_not_exists(invoice_id)"),
            db::BillableItemFilter::Billed => Some("attribute_exists(invoice_id)"),
        };

        // ExclusiveStartKey on a GSI must carry the table key (`id`) *and*
        // both index keys (the scope's hash attribute + `date`) — the same
        // rule `list_tickets` documents; the scope supplies the hash value,
        // the cursor supplies the rest.
        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> =
            page.after.map(|c| {
                HashMap::from([
                    ("id".to_string(), AttributeValue::S(c.id)),
                    (
                        key_attr.to_string(),
                        AttributeValue::S(key_value.to_string()),
                    ),
                    ("date".to_string(), AttributeValue::S(c.date)),
                ])
            });

        // `Limit` bounds the rows DynamoDB *examines*, and the filter runs
        // after it — a filtered page can come back short (even empty) while
        // matching rows remain further down the index. Keep going until the
        // page is full or the index is exhausted.
        let mut items: Vec<db::BillableItem> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("billable_item"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .scan_index_forward(false)
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            // Unfiltered, `Limit` is exact. Filtered, a small `Limit` would
            // make a sparse filter walk the partition a page-size at a time,
            // so leave it off and let DynamoDB's 1 MB per-query cap bound
            // each round instead.
            match filter_expression {
                Some(f) => builder = builder.filter_expression(f),
                None => builder = builder.limit(page.limit),
            }
            if let Some(esk) = exclusive_start_key.take() {
                builder = builder.set_exclusive_start_key(Some(esk));
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity(
                "list_billable_items",
                resp.consumed_capacity(),
                CapKind::Read,
            );
            items.extend(hydrate_items::<db::BillableItem>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;
            if items.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }
        // A later round can overshoot; the caller's next cursor is built from
        // the last row actually returned, so dropping the surplus loses
        // nothing.
        items.truncate(fetch_limit);
        Ok(items)
    }

    // ── expense ───────────────────────────────────────────────────────────
    //
    // `date` is a DynamoDB reserved word, aliased `#d` as for `billable_item`.

    async fn create_expense(
        &self,
        instance_id: &str,
        fields: &db::ExpenseFields,
        created_by_user_id: &str,
    ) -> db::Result<db::Expense> {
        self.ensure_writable()?;
        let id = new_id();
        let now = crate::clock::now_sec();
        let mut req = self
            .client
            .put_item()
            .table_name(self.table_name("expense"))
            .item("id", AttributeValue::S(id.clone()))
            .item("instance_id", AttributeValue::S(instance_id.to_string()))
            .item(
                "created_by_user_id",
                AttributeValue::S(created_by_user_id.to_string()),
            )
            .item("created_at", AttributeValue::N(now.to_string()))
            .item("updated_at", AttributeValue::N(now.to_string()));
        for (attr, value) in expense_attributes(fields) {
            if let Some(value) = value {
                req = req.item(attr, value);
            }
        }
        let resp = req
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_expense", resp.consumed_capacity(), CapKind::Write);
        Ok(db::Expense {
            id,
            instance_id: instance_id.to_string(),
            fields: fields.clone(),
            billable_item_id: None,
            receipts: Vec::new(),
            created_by_user_id: created_by_user_id.to_string(),
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_expenses<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Expense>>> {
        self.get_records("expense", ids).await
    }

    async fn update_expense(&self, id: &str, fields: &db::ExpenseFields) -> db::Result<bool> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let mut sets = vec!["updated_at = :updated_at".to_string()];
        let mut removes: Vec<&str> = Vec::new();
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("expense"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id)")
            .expression_attribute_names("#d", "date")
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()));
        for (attr, value) in expense_attributes(fields) {
            let name = if attr == "date" { "#d" } else { attr };
            match value {
                Some(value) => {
                    sets.push(format!("{name} = :{attr}"));
                    req = req.expression_attribute_values(format!(":{attr}"), value);
                }
                None => removes.push(name),
            }
        }
        let mut update_expr = format!("SET {}", sets.join(", "));
        if !removes.is_empty() {
            update_expr.push_str(" REMOVE ");
            update_expr.push_str(&removes.join(", "));
        }
        let resp = req
            .update_expression(update_expr)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity("update_expense", r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn delete_expense(&self, id: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("expense"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("attribute_exists(id) AND attribute_not_exists(billable_item_id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity("delete_expense", r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn set_expense_receipts(
        &self,
        id: &str,
        expected: &[db::ExpenseReceipt],
        receipts: &[db::ExpenseReceipt],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let to_json = |list: &[db::ExpenseReceipt]| -> db::Result<Option<String>> {
            if list.is_empty() {
                return Ok(None);
            }
            serde_json::to_string(list)
                .map(Some)
                .map_err(|e| db::Error::Infrastructure(format!("serializing receipts: {e}")))
        };
        let now = crate::clock::now_sec();
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("expense"))
            .key("id", AttributeValue::S(id.to_string()))
            .expression_attribute_values(":updated_at", AttributeValue::N(now.to_string()));
        // Compared as strings, as in `set_brands`.
        req = match to_json(expected)? {
            Some(old) => req
                .condition_expression("attribute_exists(id) AND receipts = :old")
                .expression_attribute_values(":old", AttributeValue::S(old)),
            None => {
                req.condition_expression("attribute_exists(id) AND attribute_not_exists(receipts)")
            }
        };
        req = match to_json(receipts)? {
            Some(new) => req
                .update_expression("SET receipts = :new, updated_at = :updated_at")
                .expression_attribute_values(":new", AttributeValue::S(new)),
            None => req.update_expression("SET updated_at = :updated_at REMOVE receipts"),
        };
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_expense_receipts", resp)
    }

    async fn list_expenses_in_range(
        &self,
        instance_id: &str,
        from: &str,
        to: &str,
    ) -> db::Result<Vec<db::Expense>> {
        query_all("list_expenses_in_range", || {
            self.client
                .query()
                .table_name(self.table_name("expense"))
                .index_name("instance_id-date-index")
                .key_condition_expression("instance_id = :instance_id AND #d BETWEEN :from AND :to")
                .expression_attribute_names("#d", "date")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
                .expression_attribute_values(":from", AttributeValue::S(from.to_string()))
                .expression_attribute_values(":to", AttributeValue::S(to.to_string()))
        })
        .await
    }

    async fn list_all_expenses_by_project(&self, project_id: &str) -> db::Result<Vec<db::Expense>> {
        query_all("list_all_expenses_by_project", || {
            self.client
                .query()
                .table_name(self.table_name("expense"))
                .index_name("project_id-date-index")
                .key_condition_expression("project_id = :project_id")
                .expression_attribute_values(
                    ":project_id",
                    AttributeValue::S(project_id.to_string()),
                )
        })
        .await
    }

    async fn list_expenses(
        &self,
        scope: db::ExpenseScope<'_>,
        category: Option<db::ExpenseCategory>,
        brand: Option<db::BrandFilter<'_>>,
        page: db::ListExpensesPage,
    ) -> db::Result<Vec<db::Expense>> {
        let fetch_limit = usize::try_from(page.limit).unwrap_or(0);
        if fetch_limit == 0 {
            return Ok(Vec::new());
        }
        let (index_name, key_attr, key_value) = match scope {
            db::ExpenseScope::Instance(id) => ("instance_id-date-index", "instance_id", id),
            db::ExpenseScope::Project(id) => ("project_id-date-index", "project_id", id),
        };
        // Same ExclusiveStartKey shape as `list_billable_items`: table key,
        // GSI hash key (from the scope), GSI sort key (from the cursor).
        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> =
            page.after.map(|c| {
                HashMap::from([
                    ("id".to_string(), AttributeValue::S(c.id)),
                    (
                        key_attr.to_string(),
                        AttributeValue::S(key_value.to_string()),
                    ),
                    ("date".to_string(), AttributeValue::S(c.date)),
                ])
            });

        // `Limit` runs before the filter — keep going until the page is full
        // or the index is exhausted, exactly as `list_billable_items` does.
        let mut expenses: Vec<db::Expense> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("expense"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .scan_index_forward(false)
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            let (filter, brand_value) =
                and_brand_filter(category.map(|_| "category = :category"), brand);
            if let Some(c) = category {
                builder = builder.expression_attribute_values(
                    ":category",
                    AttributeValue::S(c.as_str().to_string()),
                );
            }
            if let Some(v) = brand_value {
                builder = builder.expression_attribute_values(":brand_id", v);
            }
            match filter {
                Some(f) => builder = builder.filter_expression(f),
                None => builder = builder.limit(page.limit),
            }
            if let Some(esk) = exclusive_start_key.take() {
                builder = builder.set_exclusive_start_key(Some(esk));
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity("list_expenses", resp.consumed_capacity(), CapKind::Read);
            expenses.extend(hydrate_items::<db::Expense>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;
            if expenses.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }
        expenses.truncate(fetch_limit);
        Ok(expenses)
    }

    async fn sum_vehicle_km_tenths(
        &self,
        instance_id: &str,
        user_id: &str,
        from: &str,
        to: &str,
    ) -> db::Result<i64> {
        let mut total: i64 = 0;
        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> = None;
        loop {
            let resp = self
                .client
                .query()
                .table_name(self.table_name("expense"))
                .index_name("instance_id-date-index")
                .key_condition_expression("instance_id = :instance_id AND #d BETWEEN :from AND :to")
                .filter_expression("category = :category AND created_by_user_id = :user_id")
                .expression_attribute_names("#d", "date")
                .expression_attribute_values(
                    ":instance_id",
                    AttributeValue::S(instance_id.to_string()),
                )
                .expression_attribute_values(":from", AttributeValue::S(from.to_string()))
                .expression_attribute_values(":to", AttributeValue::S(to.to_string()))
                .expression_attribute_values(
                    ":category",
                    AttributeValue::S(db::ExpenseCategory::VehicleKm.as_str().to_string()),
                )
                .expression_attribute_values(":user_id", AttributeValue::S(user_id.to_string()))
                .projection_expression("distance_tenths_km")
                .set_exclusive_start_key(exclusive_start_key.take())
                .return_consumed_capacity(ReturnConsumedCapacity::Total)
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity(
                "sum_vehicle_km_tenths",
                resp.consumed_capacity(),
                CapKind::Read,
            );
            for raw in resp.items.unwrap_or_default() {
                let tenths = Item(raw)
                    .i64_field("distance_tenths_km")
                    .map_err(|e| db::Error::Hydration(e.to_string()))?
                    .unwrap_or(0);
                total = total.saturating_add(tenths);
            }
            exclusive_start_key = resp.last_evaluated_key;
            if exclusive_start_key.is_none() {
                break;
            }
        }
        Ok(total)
    }

    // ── invoice ───────────────────────────────────────────────────────────
    //
    // `status`, `number`, `version`, and `snapshot` are DynamoDB reserved words: every
    // expression that names one aliases it (`#status`, `#num`, `#v`, `#snap`).

    async fn get_invoices<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Invoice>>> {
        self.get_records("invoice", ids).await
    }

    async fn get_invoice_consistent(&self, id: &str) -> db::Result<Option<db::Invoice>> {
        self.get_record_consistent("get_invoice_consistent", "invoice", id)
            .await
    }

    async fn create_invoice(
        &self,
        invoice: &db::NewInvoice<'_>,
    ) -> db::Result<Option<db::Invoice>> {
        self.ensure_writable()?;
        let db::NewInvoice {
            instance_id,
            project_id,
            item_ids,
            new_items,
            created_by_user_id,
            brand_id,
            reference,
            notes,
        } = *invoice;
        let id = new_id();
        let now = crate::clock::now_sec();
        let list_key = db::draft_list_key(now);
        let (new_item_puts, new_records) =
            new_invoice_item_puts(&self.table_name("billable_item"), &id, new_items)?;
        let all_item_ids: Vec<String> = item_ids
            .iter()
            .cloned()
            .chain(new_records.iter().map(|r| r.id.clone()))
            .collect();

        let mut invoice_item: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), AttributeValue::S(id.clone())),
            (
                "instance_id".to_string(),
                AttributeValue::S(instance_id.to_string()),
            ),
            (
                "project_id".to_string(),
                AttributeValue::S(project_id.to_string()),
            ),
            ("status".to_string(), AttributeValue::S("draft".to_string())),
            ("version".to_string(), AttributeValue::N("1".to_string())),
            (
                "created_by_user_id".to_string(),
                AttributeValue::S(created_by_user_id.to_string()),
            ),
            ("created_at".to_string(), AttributeValue::N(now.to_string())),
            ("updated_at".to_string(), AttributeValue::N(now.to_string())),
            ("list_key".to_string(), AttributeValue::S(list_key.clone())),
        ]);
        if !all_item_ids.is_empty() {
            invoice_item.insert(
                "item_ids".to_string(),
                AttributeValue::Ss(all_item_ids.clone()),
            );
        }
        for (attr, value) in [
            ("brand_id", brand_id),
            ("reference", reference),
            ("notes", notes),
        ] {
            if let Some(v) = value {
                invoice_item.insert(attr.to_string(), AttributeValue::S(v.to_string()));
            }
        }
        let put_invoice = Put::builder()
            .table_name(self.table_name("invoice"))
            .set_item(Some(invoice_item))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let mut transact_items = vec![TransactWriteItem::builder().put(put_invoice).build()];
        for item_id in item_ids {
            let update = Update::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(item_id.clone()))
                .update_expression("SET invoice_id = :invoice_id")
                .condition_expression(
                    "attribute_exists(id) AND attribute_not_exists(invoice_id) AND project_id = :project_id",
                )
                .expression_attribute_values(":invoice_id", AttributeValue::S(id.clone()))
                .expression_attribute_values(
                    ":project_id",
                    AttributeValue::S(project_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            transact_items.push(TransactWriteItem::builder().update(update).build());
        }
        transact_items.extend(new_item_puts);

        let committed = self
            .transact_write("create_invoice", transact_items)
            .await?;
        if !committed {
            return Ok(None);
        }
        Ok(Some(db::Invoice {
            id,
            instance_id: instance_id.to_string(),
            project_id: project_id.to_string(),
            status: db::InvoiceStatus::Draft,
            version: 1,
            item_ids: all_item_ids,
            created_by_user_id: created_by_user_id.to_string(),
            created_at: now,
            updated_at: now,
            list_key,
            reference: reference.map(str::to_string),
            notes: notes.map(str::to_string),
            number: None,
            display_number: None,
            issue_date: None,
            snapshot: None,
            total_cents: None,
            finalized_at: None,
            finalized_by_user_id: None,
            settled_date: None,
            pdf_s3_key: None,
            due_date: None,
            gst_cents: None,
            payments: Vec::new(),
            credited_cents: 0,
            credited_gst_cents: 0,
            sent_at: None,
            sent_to: Vec::new(),
            brand_id: brand_id.map(str::to_string),
        }))
    }

    async fn update_invoice_details(
        &self,
        invoice_id: &str,
        expected_version: u64,
        reference: Option<&str>,
        notes: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let (expr, values) = set_remove_expression(
            vec![
                (
                    "#ref",
                    ":reference",
                    reference.map(|v| AttributeValue::S(v.to_string())),
                ),
                (
                    "notes",
                    ":notes",
                    notes.map(|v| AttributeValue::S(v.to_string())),
                ),
            ],
            &["updated_at = :now"],
        );
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression(format!("{expr} ADD #v :one"))
            .condition_expression(
                "attribute_exists(id) AND #status = :draft AND #v = :expected_version",
            )
            .expression_attribute_names("#ref", "reference")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            );
        for (placeholder, value) in values {
            req = req.expression_attribute_values(placeholder, value);
        }
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("update_invoice_details", resp)
    }

    async fn add_invoice_items(
        &self,
        invoice_id: &str,
        project_id: &str,
        item_ids: &[String],
        new_items: &[db::NewBillableItem<'_>],
        expected_version: u64,
    ) -> db::Result<Option<Vec<db::BillableItem>>> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let (new_item_puts, new_records) =
            new_invoice_item_puts(&self.table_name("billable_item"), invoice_id, new_items)?;
        let all_item_ids: Vec<String> = item_ids
            .iter()
            .cloned()
            .chain(new_records.iter().map(|r| r.id.clone()))
            .collect();
        let update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET updated_at = :now ADD item_ids :ids, #v :one")
            .condition_expression("#status = :draft AND #v = :expected_version")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":ids", AttributeValue::Ss(all_item_ids))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let mut transact_items = vec![TransactWriteItem::builder().update(update_invoice).build()];
        for item_id in item_ids {
            let update = Update::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(item_id.clone()))
                .update_expression("SET invoice_id = :invoice_id")
                .condition_expression(
                    "attribute_exists(id) AND attribute_not_exists(invoice_id) AND project_id = :project_id",
                )
                .expression_attribute_values(
                    ":invoice_id",
                    AttributeValue::S(invoice_id.to_string()),
                )
                .expression_attribute_values(
                    ":project_id",
                    AttributeValue::S(project_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            transact_items.push(TransactWriteItem::builder().update(update).build());
        }
        transact_items.extend(new_item_puts);
        let committed = self
            .transact_write("add_invoice_items", transact_items)
            .await?;
        Ok(committed.then_some(new_records))
    }

    async fn remove_invoice_items(
        &self,
        invoice_id: &str,
        item_ids: &[String],
        expected_version: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET updated_at = :now ADD #v :one DELETE item_ids :ids")
            .condition_expression("#status = :draft AND #v = :expected_version")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":ids", AttributeValue::Ss(item_ids.to_vec()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let mut transact_items = vec![TransactWriteItem::builder().update(update_invoice).build()];
        for item_id in item_ids {
            let update = Update::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(item_id.clone()))
                .update_expression("REMOVE invoice_id")
                .condition_expression("attribute_exists(id) AND invoice_id = :invoice_id")
                .expression_attribute_values(
                    ":invoice_id",
                    AttributeValue::S(invoice_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            transact_items.push(TransactWriteItem::builder().update(update).build());
        }
        self.transact_write("remove_invoice_items", transact_items)
            .await
    }

    async fn delete_invoice(
        &self,
        invoice_id: &str,
        item_ids: &[String],
        expected_version: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let delete_invoice = Delete::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .condition_expression("#status = :draft AND #v = :expected_version")
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        let mut transact_items = vec![TransactWriteItem::builder().delete(delete_invoice).build()];
        for item_id in item_ids {
            let update = Update::builder()
                .table_name(self.table_name("billable_item"))
                .key("id", AttributeValue::S(item_id.clone()))
                .update_expression("REMOVE invoice_id")
                .condition_expression("attribute_exists(id) AND invoice_id = :invoice_id")
                .expression_attribute_values(
                    ":invoice_id",
                    AttributeValue::S(invoice_id.to_string()),
                )
                .build()
                .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
            transact_items.push(TransactWriteItem::builder().update(update).build());
        }
        self.transact_write("delete_invoice", transact_items).await
    }

    async fn finalize_invoice(
        &self,
        instance_id: &str,
        invoice_id: &str,
        expected_version: u64,
        f: &db::FinalizeInvoice<'_>,
    ) -> db::Result<bool> {
        let now = crate::clock::now_sec();
        // The brand is stamped again here, from the project as it stands at
        // finalization, so a finalized invoice's brand matches its snapshot.
        let (brand_set, brand_remove) = match f.brand_id {
            Some(_) => (", brand_id = :brand_id", ""),
            None => ("", " REMOVE brand_id"),
        };
        let mut update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression(format!(
                "SET #status = :finalized, #num = :number, display_number = :display_number, \
                 list_key = :list_key, issue_date = :issue_date, \
                 due_date = :due_date, #snap = :snapshot, total_cents = :total_cents, \
                 gst_cents = :gst_cents, finalized_at = :now, \
                 finalized_by_user_id = :finalized_by, updated_at = :now{brand_set} \
                 ADD #v :one{brand_remove}",
            ))
            .condition_expression(
                "attribute_exists(id) AND #status = :draft AND #v = :expected_version",
            )
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#num", "number")
            .expression_attribute_names("#v", "version")
            // `snapshot` is a DynamoDB reserved word too.
            .expression_attribute_names("#snap", "snapshot")
            .expression_attribute_values(":finalized", AttributeValue::S("finalized".to_string()))
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .expression_attribute_values(":number", AttributeValue::N(f.number.to_string()))
            .expression_attribute_values(
                ":display_number",
                AttributeValue::S(f.display_number.to_string()),
            )
            .expression_attribute_values(
                ":list_key",
                AttributeValue::S(db::issued_list_key(f.issue_date, f.number)),
            )
            .expression_attribute_values(":issue_date", AttributeValue::S(f.issue_date.to_string()))
            .expression_attribute_values(":due_date", AttributeValue::S(f.due_date.to_string()))
            .expression_attribute_values(
                ":snapshot",
                AttributeValue::S(f.snapshot_json.to_string()),
            )
            .expression_attribute_values(
                ":total_cents",
                AttributeValue::N(f.total_cents.to_string()),
            )
            .expression_attribute_values(":gst_cents", AttributeValue::N(f.gst_cents.to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(
                ":finalized_by",
                AttributeValue::S(f.finalized_by_user_id.to_string()),
            );
        if let Some(b) = f.brand_id {
            update_invoice = update_invoice
                .expression_attribute_values(":brand_id", AttributeValue::S(b.to_string()));
        }
        let update_invoice = update_invoice
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        // An `Update`, not a `Put`, creating the row: the counter table's IAM
        // grant is `UpdateItem`, and a transaction authorises each item by its
        // own single-item action.
        let reserve_number = Update::builder()
            .table_name(self.table_name("counter"))
            .key(
                "id",
                AttributeValue::S(db::invoice_number_reservation_id(instance_id, f.number)),
            )
            .update_expression("SET invoice_id = :invoice_id, created_at = :now")
            .condition_expression("attribute_not_exists(id)")
            .expression_attribute_values(":invoice_id", AttributeValue::S(invoice_id.to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;

        self.transact_write(
            "finalize_invoice",
            vec![
                TransactWriteItem::builder().update(update_invoice).build(),
                TransactWriteItem::builder().update(reserve_number).build(),
            ],
        )
        .await
    }

    async fn set_invoice_payments(
        &self,
        invoice_id: &str,
        expected_version: u64,
        payments: &[db::InvoicePayment],
        settled_date: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let payments_json = if payments.is_empty() {
            None
        } else {
            Some(
                serde_json::to_string(payments)
                    .map_err(|e| db::Error::Infrastructure(format!("serializing payments: {e}")))?,
            )
        };
        let (expr, values) = set_remove_expression(
            vec![
                (
                    "payments",
                    ":payments",
                    payments_json.map(AttributeValue::S),
                ),
                (
                    "settled_date",
                    ":settled_date",
                    settled_date.map(|d| AttributeValue::S(d.to_string())),
                ),
            ],
            &["updated_at = :now"],
        );
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression(format!("{expr} ADD #v :one"))
            .condition_expression(
                "attribute_exists(id) AND #status = :finalized AND #v = :expected_version",
            )
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":finalized", AttributeValue::S("finalized".to_string()))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(expected_version.to_string()),
            )
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()));
        for (placeholder, value) in values {
            req = req.expression_attribute_values(placeholder, value);
        }
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_invoice_payments", resp)
    }

    async fn set_invoice_sent(
        &self,
        invoice_id: &str,
        sent_at: u64,
        to: &[String],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET sent_at = :sent_at, sent_to = :sent_to")
            .condition_expression("attribute_exists(id) AND #status = :finalized")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":finalized", AttributeValue::S("finalized".to_string()))
            .expression_attribute_values(":sent_at", AttributeValue::N(sent_at.to_string()))
            .expression_attribute_values(":sent_to", AttributeValue::Ss(to.to_vec()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_invoice_sent", resp)
    }

    async fn list_all_finalized_invoices(
        &self,
        scope: db::InvoiceScope<'_>,
    ) -> db::Result<Vec<db::Invoice>> {
        let (index_name, key_attr, key_value) = match scope {
            db::InvoiceScope::Instance(id) => ("instance_id-list_key-index", "instance_id", id),
            db::InvoiceScope::Project(id) => ("project_id-list_key-index", "project_id", id),
        };
        query_all("list_all_finalized_invoices", || {
            self.client
                .query()
                .table_name(self.table_name("invoice"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .filter_expression("#status = :finalized")
                .expression_attribute_names("#status", "status")
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .expression_attribute_values(
                    ":finalized",
                    AttributeValue::S("finalized".to_string()),
                )
        })
        .await
    }

    async fn set_invoice_pdf_key(&self, invoice_id: &str, key: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .update_expression("SET pdf_s3_key = :key")
            .condition_expression("attribute_exists(id) AND #status = :finalized")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":key", AttributeValue::S(key.to_string()))
            .expression_attribute_values(":finalized", AttributeValue::S("finalized".to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity("set_invoice_pdf_key", r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn set_draft_invoice_brand(
        &self,
        invoice_id: &str,
        brand_id: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let mut builder = self
            .client
            .update_item()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(invoice_id.to_string()))
            .condition_expression("attribute_exists(id) AND #status = :draft")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":draft", AttributeValue::S("draft".to_string()))
            .expression_attribute_values(
                ":now",
                AttributeValue::N(crate::clock::now_sec().to_string()),
            );
        builder = match brand_id {
            Some(b) => builder
                .update_expression("SET brand_id = :brand_id, updated_at = :now")
                .expression_attribute_values(":brand_id", AttributeValue::S(b.to_string())),
            None => builder.update_expression("SET updated_at = :now REMOVE brand_id"),
        };
        let resp = builder
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(
                    "set_draft_invoice_brand",
                    r.consumed_capacity(),
                    CapKind::Write,
                );
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn increment_invoice_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.increment_counter(instance_id, "last_invoice_number")
            .await
    }

    async fn get_invoice_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.get_counter(instance_id, "last_invoice_number").await
    }

    async fn set_last_invoice_number(&self, instance_id: &str, new_value: u64) -> db::Result<bool> {
        self.raise_counter(instance_id, "last_invoice_number", new_value)
            .await
    }

    async fn invoice_number_used(&self, instance_id: &str, number: u32) -> db::Result<bool> {
        self.counter_row_exists(&db::invoice_number_reservation_id(instance_id, number))
            .await
    }

    async fn list_invoices(
        &self,
        scope: db::InvoiceScope<'_>,
        filter: db::InvoiceListFilter,
        brand: Option<db::BrandFilter<'_>>,
        page: db::ListInvoicesPage,
    ) -> db::Result<Vec<db::Invoice>> {
        let fetch_limit = usize::try_from(page.limit).unwrap_or(0);
        if fetch_limit == 0 {
            return Ok(Vec::new());
        }
        let (index_name, key_attr, key_value) = match scope {
            db::InvoiceScope::Instance(id) => ("instance_id-list_key-index", "instance_id", id),
            db::InvoiceScope::Project(id) => ("project_id-list_key-index", "project_id", id),
        };
        let filter_expression = match filter {
            db::InvoiceListFilter::All => None,
            db::InvoiceListFilter::Draft => Some("#status = :status_value"),
            db::InvoiceListFilter::Unpaid => {
                Some("#status = :status_value AND attribute_not_exists(settled_date)")
            }
            db::InvoiceListFilter::Paid => {
                Some("#status = :status_value AND attribute_exists(settled_date)")
            }
            db::InvoiceListFilter::Overdue { .. } => Some(
                "#status = :status_value AND attribute_not_exists(settled_date) \
                 AND due_date < :today",
            ),
        };
        let status_value = match filter {
            db::InvoiceListFilter::All => None,
            db::InvoiceListFilter::Draft => Some("draft"),
            db::InvoiceListFilter::Unpaid
            | db::InvoiceListFilter::Paid
            | db::InvoiceListFilter::Overdue { .. } => Some("finalized"),
        };
        let today = match &filter {
            db::InvoiceListFilter::Overdue { today } => Some(today.clone()),
            _ => None,
        };

        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> =
            page.after.map(|c| {
                HashMap::from([
                    ("id".to_string(), AttributeValue::S(c.id)),
                    (
                        key_attr.to_string(),
                        AttributeValue::S(key_value.to_string()),
                    ),
                    ("list_key".to_string(), AttributeValue::S(c.list_key)),
                ])
            });

        let mut items: Vec<db::Invoice> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("invoice"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .scan_index_forward(false)
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            let (filter, brand_value) = and_brand_filter(filter_expression, brand);
            if let Some(v) = brand_value {
                builder = builder.expression_attribute_values(":brand_id", v);
            }
            match filter {
                Some(f) => {
                    builder = builder.filter_expression(f);
                    if filter_expression.is_some() {
                        builder = builder.expression_attribute_names("#status", "status");
                    }
                    if let Some(v) = status_value {
                        builder = builder.expression_attribute_values(
                            ":status_value",
                            AttributeValue::S(v.to_string()),
                        );
                    }
                    if let Some(today) = &today {
                        builder = builder.expression_attribute_values(
                            ":today",
                            AttributeValue::S(today.clone()),
                        );
                    }
                }
                None => builder = builder.limit(page.limit),
            }
            if let Some(esk) = exclusive_start_key.take() {
                builder = builder.set_exclusive_start_key(Some(esk));
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity("list_invoices", resp.consumed_capacity(), CapKind::Read);
            items.extend(hydrate_items::<db::Invoice>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;
            if items.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }
        items.truncate(fetch_limit);
        Ok(items)
    }

    // ── credit_note ───────────────────────────────────────────────────────

    async fn create_credit_note(
        &self,
        note: &db::CreditNote,
        invoice_expected_version: u64,
        settled_date: Option<&str>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let s = |v: &str| AttributeValue::S(v.to_string());
        let n = |v: i64| AttributeValue::N(v.to_string());
        let mut row: HashMap<String, AttributeValue> = HashMap::from([
            ("id".to_string(), s(&note.id)),
            ("instance_id".to_string(), s(&note.instance_id)),
            ("invoice_id".to_string(), s(&note.invoice_id)),
            ("project_id".to_string(), s(&note.project_id)),
            ("number".to_string(), n(i64::from(note.number))),
            ("display_number".to_string(), s(&note.display_number)),
            ("issue_date".to_string(), s(&note.issue_date)),
            ("list_key".to_string(), s(&note.list_key)),
            ("reason".to_string(), s(&note.reason)),
            ("snapshot".to_string(), s(&note.snapshot)),
            ("subtotal_cents".to_string(), n(note.subtotal_cents)),
            ("gst_cents".to_string(), n(note.gst_cents)),
            ("total_cents".to_string(), n(note.total_cents)),
            (
                "created_by_user_id".to_string(),
                s(&note.created_by_user_id),
            ),
            ("created_at".to_string(), n(note.created_at as i64)),
        ]);
        if let Some(b) = &note.brand_id {
            row.insert("brand_id".to_string(), s(b));
        }
        let put_note = Put::builder()
            .table_name(self.table_name("credit_note"))
            .set_item(Some(row))
            .condition_expression("attribute_not_exists(id)")
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        let mut update_expr = String::from("SET updated_at = :now");
        if settled_date.is_some() {
            update_expr.push_str(", settled_date = :settled_date");
        }
        update_expr.push_str(" ADD credited_cents :total, credited_gst_cents :gst, #v :one");
        let mut update_invoice = Update::builder()
            .table_name(self.table_name("invoice"))
            .key("id", AttributeValue::S(note.invoice_id.clone()))
            .update_expression(update_expr)
            .condition_expression(
                "attribute_exists(id) AND #status = :finalized AND #v = :expected_version",
            )
            .expression_attribute_names("#status", "status")
            .expression_attribute_names("#v", "version")
            .expression_attribute_values(":finalized", s("finalized"))
            .expression_attribute_values(
                ":expected_version",
                AttributeValue::N(invoice_expected_version.to_string()),
            )
            .expression_attribute_values(":now", n(note.created_at as i64))
            .expression_attribute_values(":total", n(note.total_cents))
            .expression_attribute_values(":gst", n(note.gst_cents))
            .expression_attribute_values(":one", n(1));
        if let Some(d) = settled_date {
            update_invoice = update_invoice.expression_attribute_values(":settled_date", s(d));
        }
        let update_invoice = update_invoice
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        // An `Update` creating the row, as `finalize_invoice` reserves its
        // number.
        let reserve_number = Update::builder()
            .table_name(self.table_name("counter"))
            .key(
                "id",
                s(&db::credit_note_number_reservation_id(
                    &note.instance_id,
                    note.number,
                )),
            )
            .update_expression("SET credit_note_id = :credit_note_id, created_at = :now")
            .condition_expression("attribute_not_exists(id)")
            .expression_attribute_values(":credit_note_id", s(&note.id))
            .expression_attribute_values(":now", n(note.created_at as i64))
            .build()
            .map_err(|e| db::Error::Infrastructure(e.to_string()))?;
        self.transact_write(
            "create_credit_note",
            vec![
                TransactWriteItem::builder().put(put_note).build(),
                TransactWriteItem::builder().update(update_invoice).build(),
                TransactWriteItem::builder().update(reserve_number).build(),
            ],
        )
        .await
    }

    async fn get_credit_notes<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::CreditNote>>> {
        self.get_records("credit_note", ids).await
    }

    async fn get_credit_note_consistent(&self, id: &str) -> db::Result<Option<db::CreditNote>> {
        self.get_record_consistent("get_credit_note_consistent", "credit_note", id)
            .await
    }

    async fn list_credit_notes(
        &self,
        scope: db::CreditNoteScope<'_>,
        brand: Option<db::BrandFilter<'_>>,
        page: db::ListCreditNotesPage,
    ) -> db::Result<Vec<db::CreditNote>> {
        let fetch_limit = usize::try_from(page.limit).unwrap_or(0);
        if fetch_limit == 0 {
            return Ok(Vec::new());
        }
        let (index_name, key_attr, key_value) = credit_note_index(scope);
        let mut exclusive_start_key = page.after.map(|c| {
            HashMap::from([
                ("id".to_string(), AttributeValue::S(c.id)),
                (
                    key_attr.to_string(),
                    AttributeValue::S(key_value.to_string()),
                ),
                ("list_key".to_string(), AttributeValue::S(c.list_key)),
            ])
        });
        // With a brand filter, `Limit` runs before it — keep going until the
        // page is full or the index is exhausted, as `list_invoices` does.
        let mut notes: Vec<db::CreditNote> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("credit_note"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
                .scan_index_forward(false)
                .set_exclusive_start_key(exclusive_start_key.take())
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            match brand {
                Some(b) => {
                    let (clause, value) = brand_filter_clause(b);
                    builder = builder.filter_expression(clause);
                    if let Some(v) = value {
                        builder = builder.expression_attribute_values(":brand_id", v);
                    }
                }
                None => builder = builder.limit(page.limit),
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity("list_credit_notes", resp.consumed_capacity(), CapKind::Read);
            notes.extend(hydrate_items::<db::CreditNote>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;
            if notes.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }
        notes.truncate(fetch_limit);
        Ok(notes)
    }

    async fn list_all_credit_notes(
        &self,
        scope: db::CreditNoteScope<'_>,
    ) -> db::Result<Vec<db::CreditNote>> {
        let (index_name, key_attr, key_value) = credit_note_index(scope);
        query_all("list_all_credit_notes", || {
            self.client
                .query()
                .table_name(self.table_name("credit_note"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.to_string()))
        })
        .await
    }

    async fn increment_credit_note_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.increment_counter(instance_id, "last_credit_note_number")
            .await
    }

    async fn get_credit_note_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.get_counter(instance_id, "last_credit_note_number")
            .await
    }

    async fn set_last_credit_note_number(
        &self,
        instance_id: &str,
        new_value: u64,
    ) -> db::Result<bool> {
        self.raise_counter(instance_id, "last_credit_note_number", new_value)
            .await
    }

    async fn credit_note_number_used(&self, instance_id: &str, number: u32) -> db::Result<bool> {
        self.counter_row_exists(&db::credit_note_number_reservation_id(instance_id, number))
            .await
    }

    async fn set_credit_note_pdf_key(&self, id: &str, key: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("credit_note"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression("SET pdf_s3_key = :key")
            .condition_expression("attribute_exists(id)")
            .expression_attribute_values(":key", AttributeValue::S(key.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_credit_note_pdf_key", resp)
    }

    async fn set_credit_note_sent(
        &self,
        id: &str,
        sent_at: u64,
        to: &[String],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("credit_note"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression("SET sent_at = :sent_at, sent_to = :sent_to")
            .condition_expression("attribute_exists(id)")
            .expression_attribute_values(":sent_at", AttributeValue::N(sent_at.to_string()))
            .expression_attribute_values(":sent_to", AttributeValue::Ss(to.to_vec()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_credit_note_sent", resp)
    }

    // ── broadcast ─────────────────────────────────────────────────────────

    async fn create_broadcast(&self, b: &db::Broadcast) -> db::Result<()> {
        self.ensure_writable()?;
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("broadcast"))
            .set_item(Some(broadcast_item(b)))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("create_broadcast", resp.consumed_capacity(), CapKind::Write);
        Ok(())
    }

    async fn update_broadcast_draft(&self, b: &db::Broadcast) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("broadcast"))
            .set_item(Some(broadcast_item(b)))
            .condition_expression("#status = :draft")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":draft", AttributeValue::S(BROADCAST_DRAFT.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(
                    "update_broadcast_draft",
                    r.consumed_capacity(),
                    CapKind::Write,
                );
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn set_broadcast_test_sent(&self, id: &str, at: u64) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("broadcast"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression("SET last_test_sent_at = :at")
            .condition_expression("#status = :draft")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":draft", AttributeValue::S(BROADCAST_DRAFT.to_string()))
            .expression_attribute_values(":at", AttributeValue::N(at.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_broadcast_test_sent", resp)
    }

    async fn start_broadcast_draft(
        &self,
        id: &str,
        recipients: &[db::BroadcastRecipient],
        now: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("broadcast"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression(
                "SET recipients = :r, created_at = :now, next_batch_at = :now, send_seq = :zero \
                 REMOVE #status",
            )
            .condition_expression("#status = :draft")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":draft", AttributeValue::S(BROADCAST_DRAFT.to_string()))
            .expression_attribute_values(
                ":r",
                AttributeValue::L(recipients.iter().map(broadcast_recipient_to_av).collect()),
            )
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":zero", AttributeValue::N("0".to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("start_broadcast_draft", resp)
    }

    async fn delete_broadcast_draft(&self, id: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("broadcast"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("#status = :draft")
            .expression_attribute_names("#status", "status")
            .expression_attribute_values(":draft", AttributeValue::S(BROADCAST_DRAFT.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(
                    "delete_broadcast_draft",
                    r.consumed_capacity(),
                    CapKind::Write,
                );
                Ok(true)
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn claim_broadcast_recipient(&self, id: &str, index: usize) -> db::Result<bool> {
        self.ensure_writable()?;
        let path = format!("recipients[{index}]");
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("broadcast"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression(format!("SET {path}.send_status = :sending"))
            .condition_expression(format!("{path}.send_status = :pending"))
            .expression_attribute_values(
                ":sending",
                AttributeValue::S(db::BroadcastSendStatus::Sending.as_str().to_string()),
            )
            .expression_attribute_values(
                ":pending",
                AttributeValue::S(db::BroadcastSendStatus::Pending.as_str().to_string()),
            )
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("claim_broadcast_recipient", resp)
    }

    async fn set_broadcast_progress(
        &self,
        id: &str,
        seq: u64,
        next_batch_at: Option<u64>,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("broadcast"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression(
                "attribute_exists(id) AND (attribute_not_exists(send_seq) OR send_seq <= :seq)",
            )
            .expression_attribute_values(":seq", AttributeValue::N(seq.to_string()))
            .expression_attribute_values(":next", AttributeValue::N((seq + 1).to_string()));
        let expr = match next_batch_at {
            Some(at) => {
                req = req.expression_attribute_values(":at", AttributeValue::N(at.to_string()));
                "SET send_seq = :next, next_batch_at = :at"
            }
            None => "SET send_seq = :next REMOVE next_batch_at",
        };
        let resp = req
            .update_expression(expr)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_broadcast_progress", resp)
    }

    async fn set_broadcast_send_result(
        &self,
        id: &str,
        index: usize,
        result: &db::BroadcastSendResult,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let path = format!("recipients[{index}]");
        let mut sets = vec![format!("{path}.send_status = :status")];
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("broadcast"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression(format!("attribute_exists({path})"))
            .expression_attribute_values(
                ":status",
                AttributeValue::S(result.status.as_str().to_string()),
            );
        if let Some(mid) = &result.provider_message_id {
            sets.push(format!("{path}.provider_message_id = :mid"));
            req = req.expression_attribute_values(":mid", AttributeValue::S(mid.clone()));
        }
        if let Some(err) = &result.error {
            sets.push(format!("{path}.#err = :err"));
            req = req
                .expression_attribute_names("#err", "error")
                .expression_attribute_values(":err", AttributeValue::S(err.clone()));
        }
        let resp = req
            .update_expression(format!("SET {}", sets.join(", ")))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_broadcast_send_result", resp)
    }

    async fn set_broadcast_delivery(
        &self,
        id: &str,
        index: usize,
        update: &db::DeliveryUpdate,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let path = format!("recipients[{index}]");
        let mut sets = vec![
            format!("{path}.delivery_status = :status"),
            format!("{path}.delivery_rank = :rank"),
            format!("{path}.delivery_updated_at = :at"),
        ];
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("broadcast"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression(format!(
                "attribute_exists({path}) AND \
                 (attribute_not_exists({path}.delivery_rank) OR {path}.delivery_rank <= :rank)"
            ))
            .expression_attribute_values(
                ":status",
                AttributeValue::S(update.status.as_str().to_string()),
            )
            .expression_attribute_values(
                ":rank",
                AttributeValue::N(update.status.rank().to_string()),
            )
            .expression_attribute_values(":at", AttributeValue::N(update.at.to_string()));
        let mut removes = Vec::new();
        match &update.detail {
            Some(detail) => {
                sets.push(format!("{path}.delivery_detail = :detail"));
                req = req.expression_attribute_values(":detail", AttributeValue::S(detail.clone()));
            }
            None => removes.push(format!("{path}.delivery_detail")),
        }
        let mut expr = format!("SET {}", sets.join(", "));
        if !removes.is_empty() {
            expr.push_str(&format!(" REMOVE {}", removes.join(", ")));
        }
        let resp = req
            .update_expression(expr)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_broadcast_delivery", resp)
    }

    async fn set_broadcast_engagement(
        &self,
        id: &str,
        index: usize,
        engagement: db::Engagement,
        at: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let attr = format!("recipients[{index}].{}", engagement.first_at_attribute());
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("broadcast"))
            .key("id", AttributeValue::S(id.to_string()))
            .update_expression(format!("SET {attr} = :at"))
            .condition_expression(format!(
                "attribute_exists(recipients[{index}]) AND \
                 (attribute_not_exists({attr}) OR {attr} > :at)"
            ))
            .expression_attribute_values(":at", AttributeValue::N(at.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_broadcast_engagement", resp)
    }

    async fn get_broadcast_consistent(&self, id: &str) -> db::Result<Option<db::Broadcast>> {
        self.get_record_consistent("get_broadcast_consistent", "broadcast", id)
            .await
    }

    async fn list_broadcasts(
        &self,
        instance_id: &str,
        limit: i32,
    ) -> db::Result<Vec<db::Broadcast>> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let resp = self
            .client
            .query()
            .table_name(self.table_name("broadcast"))
            .index_name("instance_id-created_at-index")
            .key_condition_expression("instance_id = :instance_id")
            .expression_attribute_values(":instance_id", AttributeValue::S(instance_id.to_string()))
            .scan_index_forward(false)
            .limit(limit)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity("list_broadcasts", resp.consumed_capacity(), CapKind::Read);
        Ok(hydrate_items(resp.items)?)
    }

    async fn set_broadcast_senders(
        &self,
        instance_id: &str,
        previous: &[db::BroadcastSender],
        senders: &[db::BroadcastSender],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let to_json = |list: &[db::BroadcastSender]| -> db::Result<Option<String>> {
            if list.is_empty() {
                return Ok(None);
            }
            serde_json::to_string(list)
                .map(Some)
                .map_err(|e| db::Error::Infrastructure(format!("serializing senders: {e}")))
        };
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("instance"))
            .key("id", AttributeValue::S(instance_id.to_string()));
        // The stored string is exactly what serializing `previous` gives
        // back (it was written by this same code from the same type), so
        // comparing strings detects any change in between.
        req = match to_json(previous)? {
            Some(old) => req
                .condition_expression("attribute_exists(id) AND broadcast_senders = :old")
                .expression_attribute_values(":old", AttributeValue::S(old)),
            None => req.condition_expression(
                "attribute_exists(id) AND attribute_not_exists(broadcast_senders)",
            ),
        };
        req = match to_json(senders)? {
            Some(new) => req
                .update_expression("SET broadcast_senders = :new")
                .expression_attribute_values(":new", AttributeValue::S(new)),
            None => req.update_expression("REMOVE broadcast_senders"),
        };
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_broadcast_senders", resp)
    }

    async fn set_brands(
        &self,
        instance_id: &str,
        previous: &[db::Brand],
        brands: &[db::Brand],
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let to_json = |list: &[db::Brand]| -> db::Result<Option<String>> {
            if list.is_empty() {
                return Ok(None);
            }
            serde_json::to_string(list)
                .map(Some)
                .map_err(|e| db::Error::Infrastructure(format!("serializing brands: {e}")))
        };
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("instance"))
            .key("id", AttributeValue::S(instance_id.to_string()));
        // Compared as strings, as in `set_broadcast_senders`.
        req = match to_json(previous)? {
            Some(old) => req
                .condition_expression("attribute_exists(id) AND brands = :old")
                .expression_attribute_values(":old", AttributeValue::S(old)),
            None => {
                req.condition_expression("attribute_exists(id) AND attribute_not_exists(brands)")
            }
        };
        req = match to_json(brands)? {
            Some(new) => req
                .update_expression("SET brands = :new")
                .expression_attribute_values(":new", AttributeValue::S(new)),
            None => req.update_expression("REMOVE brands"),
        };
        let resp = req
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("set_brands", resp)
    }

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

    // ── message_delivery ──────────────────────────────────────────────────

    async fn record_message_delivery(
        &self,
        ticket_id: &str,
        ses_message_id: &str,
        email: &str,
        update: &db::DeliveryUpdate,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let s = |v: &str| AttributeValue::S(v.to_string());
        let mut sets = vec![
            "ticket_id = :ticket_id",
            "ses_message_id = :mid",
            "email = :email",
            "delivery_status = :status",
            "delivery_rank = :rank",
            "updated_at = :at",
        ];
        let mut req = self
            .client
            .update_item()
            .table_name(self.table_name("message_delivery"))
            .key("id", s(&format!("{ses_message_id}#{email}")))
            .condition_expression("attribute_not_exists(delivery_rank) OR delivery_rank <= :rank")
            .expression_attribute_values(":ticket_id", s(ticket_id))
            .expression_attribute_values(":mid", s(ses_message_id))
            .expression_attribute_values(":email", s(email))
            .expression_attribute_values(":status", s(update.status.as_str()))
            .expression_attribute_values(
                ":rank",
                AttributeValue::N(update.status.rank().to_string()),
            )
            .expression_attribute_values(":at", AttributeValue::N(update.at.to_string()));
        let expr = match &update.detail {
            Some(detail) => {
                sets.push("delivery_detail = :detail");
                req = req.expression_attribute_values(":detail", s(detail));
                format!("SET {}", sets.join(", "))
            }
            None => format!("SET {} REMOVE delivery_detail", sets.join(", ")),
        };
        let resp = req
            .update_expression(expr)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("record_message_delivery", resp)
    }

    async fn record_message_engagement(
        &self,
        ticket_id: &str,
        ses_message_id: &str,
        engagement: db::Engagement,
        at: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let s = |v: &str| AttributeValue::S(v.to_string());
        let attr = engagement.first_at_attribute();
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("message_delivery"))
            .key("id", s(ses_message_id))
            .update_expression(format!(
                "SET ticket_id = :ticket_id, ses_message_id = :mid, {attr} = :at"
            ))
            .condition_expression(format!("attribute_not_exists({attr}) OR {attr} > :at"))
            .expression_attribute_values(":ticket_id", s(ticket_id))
            .expression_attribute_values(":mid", s(ses_message_id))
            .expression_attribute_values(":at", AttributeValue::N(at.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        conditional_write_result("record_message_engagement", resp)
    }

    async fn list_message_deliveries(
        &self,
        ticket_id: &str,
    ) -> db::Result<Vec<db::MessageDeliveryRow>> {
        query_all("list_message_deliveries", || {
            self.client
                .query()
                .table_name(self.table_name("message_delivery"))
                .index_name("ticket_id-index")
                .key_condition_expression("ticket_id = :ticket_id")
                .expression_attribute_values(":ticket_id", AttributeValue::S(ticket_id.to_string()))
        })
        .await
    }

    // ── ticket ────────────────────────────────────────────────────────────

    async fn get_tickets<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Ticket>>> {
        self.get_records("ticket", ids).await
    }

    async fn increment_ticket_counter(&self, instance_id: &str) -> db::Result<u64> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("counter"))
            .key("id", AttributeValue::S(instance_id.to_string()))
            .update_expression("ADD next_ticket_number :one")
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .return_values(ReturnValue::UpdatedNew)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "increment_ticket_counter",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        let attrs = resp.attributes.ok_or_else(|| {
            db::Error::Infrastructure("counter update returned no attributes".into())
        })?;
        let n = attrs
            .get("next_ticket_number")
            .and_then(|v| v.as_n().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| {
                db::Error::Infrastructure("counter update missing next_ticket_number".into())
            })?;
        Ok(n)
    }

    async fn create_ticket(
        &self,
        instance_id: &str,
        number: u64,
        subject: &str,
        requester_emails: &[String],
        cc_emails: &[String],
    ) -> db::Result<db::Ticket> {
        self.create_ticket_with_id(
            &new_id(),
            instance_id,
            number,
            subject,
            requester_emails,
            cc_emails,
        )
        .await?
        // An astronomically unlikely nanoid collision.
        .ok_or_else(|| {
            db::Error::Infrastructure("create_ticket: generated id already exists".into())
        })
    }

    async fn create_ticket_with_id(
        &self,
        id: &str,
        instance_id: &str,
        number: u64,
        subject: &str,
        requester_emails: &[String],
        cc_emails: &[String],
    ) -> db::Result<Option<db::Ticket>> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let reply_token = nanoid!(16, &NANOID_ALPHABET);
        // A freshly created ticket is always Open and unassigned — the only
        // caller of compute_ticket_markers that doesn't come from
        // TicketUpdateShape::SetStatusAndAssignee, since there is no prior
        // marker state to reconcile against yet.
        let markers = db::compute_ticket_markers(instance_id, db::TicketStatus::Open, None);

        let mut req = self
            .client
            .put_item()
            .table_name(self.table_name("ticket"))
            .item("id", AttributeValue::S(id.to_string()))
            .item("instance_id", AttributeValue::S(instance_id.to_string()))
            .item("number", AttributeValue::N(number.to_string()))
            .item("subject", AttributeValue::S(subject.to_string()))
            .item(
                "status",
                AttributeValue::S(db::TicketStatus::Open.as_str().to_string()),
            )
            .item(
                "instance_status",
                AttributeValue::S(markers.instance_status.clone()),
            )
            .item(
                "instance_number",
                AttributeValue::S(format!("{instance_id}#{number}")),
            )
            .item("reply_token", AttributeValue::S(reply_token.clone()))
            .item("created_at", AttributeValue::N(now.to_string()))
            .item("updated_at", AttributeValue::N(now.to_string()))
            .item("last_activity_at", AttributeValue::N(now.to_string()))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total);
        if let Some(v) = &markers.instance_visible {
            req = req.item("instance_visible", AttributeValue::S(v.clone()));
        }
        // instance_assignee is never written at creation — a new ticket is
        // always unassigned, so compute_ticket_markers(.., None) already
        // omits it.
        if !requester_emails.is_empty() {
            req = req.item(
                "requester_emails",
                AttributeValue::Ss(requester_emails.to_vec()),
            );
        }
        if !cc_emails.is_empty() {
            req = req.item("cc_emails", AttributeValue::Ss(cc_emails.to_vec()));
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                return Ok(None);
            }
            Err(e) => return Err(db::Error::Infrastructure(sdk_err_msg(e))),
        };
        record_capacity("create_ticket", resp.consumed_capacity(), CapKind::Write);

        Ok(Some(db::Ticket {
            id: id.to_string(),
            instance_id: instance_id.to_string(),
            number,
            subject: subject.to_string(),
            status: db::TicketStatus::Open,
            requester_emails: requester_emails.to_vec(),
            cc_emails: cc_emails.to_vec(),
            assignee_user_id: None,
            reply_token,
            created_at: now,
            updated_at: now,
            last_activity_at: now,
            has_attachments: false,
        }))
    }

    async fn update_ticket(&self, id: &str, change: db::TicketUpdateShape<'_>) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::TicketUpdateShape::SetStatusAndAssignee {
                instance_id,
                status,
                assignee_user_id,
                now,
            } => {
                let markers = db::compute_ticket_markers(instance_id, status, assignee_user_id);

                let mut sets = vec![
                    "#status = :status".to_string(),
                    "updated_at = :now".to_string(),
                    "last_activity_at = :now".to_string(),
                    "instance_status = :instance_status".to_string(),
                ];
                let mut removes: Vec<&str> = Vec::new();

                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .expression_attribute_names("#status", "status")
                    .expression_attribute_values(
                        ":status",
                        AttributeValue::S(status.as_str().to_string()),
                    )
                    .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
                    .expression_attribute_values(
                        ":instance_status",
                        AttributeValue::S(markers.instance_status),
                    );

                // assignee_user_id (the plain field, not the instance_assignee
                // GSI marker) always reflects the caller's desired assignee,
                // independent of status — a deleted-but-assigned ticket keeps
                // its assignee_user_id so a restore doesn't lose it, even
                // though instance_assignee is dropped below.
                match assignee_user_id {
                    Some(assignee) => {
                        sets.push("assignee_user_id = :assignee".to_string());
                        req = req.expression_attribute_values(
                            ":assignee",
                            AttributeValue::S(assignee.to_string()),
                        );
                    }
                    None => removes.push("assignee_user_id"),
                }

                match markers.instance_visible {
                    Some(v) => {
                        sets.push("instance_visible = :instance_visible".to_string());
                        req = req
                            .expression_attribute_values(":instance_visible", AttributeValue::S(v));
                    }
                    None => removes.push("instance_visible"),
                }
                match markers.instance_assignee {
                    Some(v) => {
                        sets.push("instance_assignee = :instance_assignee".to_string());
                        req = req.expression_attribute_values(
                            ":instance_assignee",
                            AttributeValue::S(v),
                        );
                    }
                    None => removes.push("instance_assignee"),
                }

                let mut update_expr = format!("SET {}", sets.join(", "));
                if !removes.is_empty() {
                    update_expr.push_str(&format!(" REMOVE {}", removes.join(", ")));
                }

                let resp = req
                    .update_expression(update_expr)
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Ticket {id}")))?;
                record_capacity(
                    "update_ticket_status_assignee",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::TicketUpdateShape::AddRequester { email, now } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression(
                        "SET updated_at = :now, last_activity_at = :now ADD requester_emails :emails",
                    )
                    .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
                    .expression_attribute_values(
                        ":emails",
                        AttributeValue::Ss(vec![email.to_string()]),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Ticket {id}")))?;
                record_capacity(
                    "update_ticket_add_requester",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::TicketUpdateShape::RemoveRequester { email, now } => {
                // DynamoDB removes a String Set attribute entirely once its
                // last element is DELETEd — exactly the omit-don't-null
                // behaviour the house rule wants, with no extra code needed
                // here.
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression(
                        "SET updated_at = :now, last_activity_at = :now DELETE requester_emails :emails",
                    )
                    .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
                    .expression_attribute_values(
                        ":emails",
                        AttributeValue::Ss(vec![email.to_string()]),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Ticket {id}")))?;
                record_capacity(
                    "update_ticket_remove_requester",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::TicketUpdateShape::AddCc { email, now } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression(
                        "SET updated_at = :now, last_activity_at = :now ADD cc_emails :emails",
                    )
                    .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
                    .expression_attribute_values(
                        ":emails",
                        AttributeValue::Ss(vec![email.to_string()]),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Ticket {id}")))?;
                record_capacity(
                    "update_ticket_add_cc",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::TicketUpdateShape::RemoveCc { email, now } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression(
                        "SET updated_at = :now, last_activity_at = :now DELETE cc_emails :emails",
                    )
                    .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
                    .expression_attribute_values(
                        ":emails",
                        AttributeValue::Ss(vec![email.to_string()]),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Ticket {id}")))?;
                record_capacity(
                    "update_ticket_remove_cc",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::TicketUpdateShape::MarkHasAttachments => {
                // Written only when true, never as `false` — the project's
                // omit-don't-null rule. A ticket with no attachments simply has
                // no such attribute, and hydration reads that as false.
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET has_attachments = :t")
                    .expression_attribute_values(":t", AttributeValue::Bool(true))
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Ticket {id}")))?;
                record_capacity(
                    "update_ticket_mark_has_attachments",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::TicketUpdateShape::Touch { now } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET updated_at = :now, last_activity_at = :now")
                    .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("Ticket {id}")))?;
                record_capacity(
                    "update_ticket_touch",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
        }
        Ok(())
    }

    async fn list_tickets(
        &self,
        instance_id: &str,
        filter: db::TicketListFilter,
        page: db::ListTicketsPage,
    ) -> db::Result<Vec<db::Ticket>> {
        let fetch_limit = page.limit as usize;
        let (scan_forward, reverse_output) =
            page_scan_direction(page.after.is_some(), page.before.is_some(), page.descending);

        let (index_name, key_attr, key_value, status_filter_value): (
            &str,
            &str,
            String,
            Option<String>,
        ) = match &filter {
            db::TicketListFilter::Status(status) => (
                "instance_status-last_activity_at-index",
                "instance_status",
                format!("{instance_id}#{}", status.as_str()),
                None,
            ),
            db::TicketListFilter::Visible => (
                "instance_visible-last_activity_at-index",
                "instance_visible",
                instance_id.to_string(),
                None,
            ),
            db::TicketListFilter::AssignedTo { user_id, status } => (
                "instance_assignee-last_activity_at-index",
                "instance_assignee",
                format!("{instance_id}#{user_id}"),
                status.as_ref().map(|s| s.as_str().to_string()),
            ),
        };

        // Initial ExclusiveStartKey from the caller's cursor. Must carry the
        // table hash key (id) *and* both GSI keys (the queried GSI's hash
        // attribute + last_activity_at) — see the seslogin periods reference
        // this mirrors; omitting either silently truncates the page instead
        // of erroring.
        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> =
            page.after.as_ref().or(page.before.as_ref()).map(|c| {
                HashMap::from([
                    ("id".to_string(), AttributeValue::S(c.id.clone())),
                    (key_attr.to_string(), AttributeValue::S(key_value.clone())),
                    (
                        "last_activity_at".to_string(),
                        AttributeValue::N(c.last_activity_at.to_string()),
                    ),
                ])
            });

        let mut tickets: Vec<db::Ticket> = Vec::new();
        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("ticket"))
                .index_name(index_name)
                .key_condition_expression(format!("{key_attr} = :key_value"))
                .expression_attribute_values(":key_value", AttributeValue::S(key_value.clone()))
                .limit(page.limit)
                .scan_index_forward(scan_forward)
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            if let Some(status_value) = &status_filter_value {
                builder = builder
                    .filter_expression("#status = :status_value")
                    .expression_attribute_names("#status", "status")
                    .expression_attribute_values(
                        ":status_value",
                        AttributeValue::S(status_value.clone()),
                    );
            }
            if let Some(esk) = exclusive_start_key.take() {
                builder = builder.set_exclusive_start_key(Some(esk));
            }

            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity("list_tickets", resp.consumed_capacity(), CapKind::Read);
            tickets.extend(hydrate_items::<db::Ticket>(resp.items)?);
            exclusive_start_key = resp.last_evaluated_key;

            if tickets.len() >= fetch_limit || exclusive_start_key.is_none() {
                break;
            }
        }

        if reverse_output {
            tickets.reverse();
        }
        Ok(tickets)
    }

    async fn get_ticket_id_by_instance_number(
        &self,
        instance_id: &str,
        number: u64,
    ) -> db::Result<Option<String>> {
        let key_value = format!("{instance_id}#{number}");
        let resp = self
            .client
            .query()
            .table_name(self.table_name("ticket"))
            .index_name("instance_number-index")
            .key_condition_expression("instance_number = :v")
            .expression_attribute_values(":v", AttributeValue::S(key_value.clone()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "get_ticket_id_by_instance_number",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        let ids = resp
            .items
            .unwrap_or_default()
            .into_iter()
            .map(|item| Item(item).id())
            .collect::<HydrationResult<Vec<String>>>()?;
        db::at_most_one(ids, || {
            format!("Multiple tickets share instance_number {key_value}")
        })
    }

    // ── ticket_message ───────────────────────────────────────────────────

    async fn create_ticket_message(
        &self,
        ticket_id: &str,
        kind: db::TicketMessageKind,
        author_user_id: Option<&str>,
        from_email: Option<&str>,
        to_emails: &[String],
        cc_emails: &[String],
        body_text: Option<&str>,
        body_html: Option<&str>,
        in_reply_to: Option<&str>,
        references: Option<&str>,
    ) -> db::Result<db::TicketMessage> {
        self.create_ticket_message_with_id(
            &new_id(),
            ticket_id,
            kind,
            author_user_id,
            from_email,
            to_emails,
            cc_emails,
            body_text,
            body_html,
            in_reply_to,
            references,
        )
        .await?
        // An astronomically unlikely nanoid collision.
        .ok_or_else(|| {
            db::Error::Infrastructure("create_ticket_message: generated id already exists".into())
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_ticket_message_with_id(
        &self,
        id: &str,
        ticket_id: &str,
        kind: db::TicketMessageKind,
        author_user_id: Option<&str>,
        from_email: Option<&str>,
        to_emails: &[String],
        cc_emails: &[String],
        body_text: Option<&str>,
        body_html: Option<&str>,
        in_reply_to: Option<&str>,
        references: Option<&str>,
    ) -> db::Result<Option<db::TicketMessage>> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();

        let mut req = self
            .client
            .put_item()
            .table_name(self.table_name("ticket_message"))
            .item("id", AttributeValue::S(id.to_string()))
            .item("ticket_id", AttributeValue::S(ticket_id.to_string()))
            .item("kind", AttributeValue::S(kind.as_str().to_string()))
            .item("created_at", AttributeValue::N(now.to_string()))
            .condition_expression("attribute_not_exists(id)")
            .return_consumed_capacity(ReturnConsumedCapacity::Total);
        if let Some(uid) = author_user_id {
            req = req.item("author_user_id", AttributeValue::S(uid.to_string()));
        }
        if let Some(email) = from_email {
            req = req.item("from_email", AttributeValue::S(email.to_string()));
        }
        if !to_emails.is_empty() {
            req = req.item("to_emails", AttributeValue::Ss(to_emails.to_vec()));
        }
        if !cc_emails.is_empty() {
            req = req.item("cc_emails", AttributeValue::Ss(cc_emails.to_vec()));
        }
        if let Some(t) = body_text {
            req = req.item("body_text", AttributeValue::S(t.to_string()));
        }
        if let Some(h) = body_html {
            req = req.item("body_html", AttributeValue::S(h.to_string()));
        }
        if let Some(irt) = in_reply_to {
            req = req.item("in_reply_to", AttributeValue::S(irt.to_string()));
        }
        if let Some(refs) = references {
            req = req.item("references", AttributeValue::S(refs.to_string()));
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() =>
            {
                return Ok(None);
            }
            Err(e) => return Err(db::Error::Infrastructure(sdk_err_msg(e))),
        };
        record_capacity(
            "create_ticket_message",
            resp.consumed_capacity(),
            CapKind::Write,
        );

        Ok(Some(db::TicketMessage {
            id: id.to_string(),
            ticket_id: ticket_id.to_string(),
            kind,
            author_user_id: author_user_id.map(String::from),
            from_email: from_email.map(String::from),
            to_emails: to_emails.to_vec(),
            cc_emails: cc_emails.to_vec(),
            body_text: body_text.map(String::from),
            body_html: body_html.map(String::from),
            rfc_message_id: None,
            in_reply_to: in_reply_to.map(String::from),
            references: references.map(String::from),
            attachments: vec![],
            raw_s3_key: None,
            created_at: now,
        }))
    }

    async fn list_ticket_messages(&self, ticket_id: &str) -> db::Result<Vec<db::TicketMessage>> {
        let mut messages: Vec<db::TicketMessage> = query_all("list_ticket_messages", || {
            self.client
                .query()
                .table_name(self.table_name("ticket_message"))
                .index_name("ticket_id-created_at-index")
                .key_condition_expression("ticket_id = :ticket_id")
                .expression_attribute_values(":ticket_id", AttributeValue::S(ticket_id.to_string()))
        })
        .await?;
        // `created_at` is in whole seconds, so the GSI's sort key ties for any
        // two messages written in the same second — an inbound message and the
        // notification it triggers, typically — and DynamoDB is free to return
        // tied rows in any order. That surfaced as a thread whose order changed
        // between reads. Breaking the tie on `id` makes the order *stable*;
        // within one second it is not true insertion order, which is recorded
        // as a known issue in SCHEMA.md along with the fix (a millisecond sort
        // key). Stable-but-arbitrary beats non-deterministic: a reader never
        // sees the same thread reshuffle.
        messages.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(messages)
    }

    async fn update_ticket_message(
        &self,
        id: &str,
        change: db::TicketMessageUpdateShape<'_>,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::TicketMessageUpdateShape::SetRfcMessageId { rfc_message_id } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket_message"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET rfc_message_id = :rfc_message_id")
                    .expression_attribute_values(
                        ":rfc_message_id",
                        AttributeValue::S(rfc_message_id.to_string()),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("TicketMessage {id}")))?;
                record_capacity(
                    "update_ticket_message_set_rfc_message_id",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::TicketMessageUpdateShape::SetRawS3Key { raw_s3_key } => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket_message"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET raw_s3_key = :raw_s3_key")
                    .expression_attribute_values(
                        ":raw_s3_key",
                        AttributeValue::S(raw_s3_key.to_string()),
                    )
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("TicketMessage {id}")))?;
                record_capacity(
                    "update_ticket_message_set_raw_s3_key",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::TicketMessageUpdateShape::SetAttachments { attachments } => {
                let mut req = self
                    .client
                    .update_item()
                    .table_name(self.table_name("ticket_message"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)");
                if attachments.is_empty() {
                    req = req.update_expression("REMOVE attachments");
                } else {
                    let list = AttributeValue::L(
                        attachments
                            .iter()
                            .map(|a| {
                                AttributeValue::M(HashMap::from([
                                    ("s3_key".to_string(), AttributeValue::S(a.s3_key.clone())),
                                    (
                                        "filename".to_string(),
                                        AttributeValue::S(a.filename.clone()),
                                    ),
                                    (
                                        "content_type".to_string(),
                                        AttributeValue::S(a.content_type.clone()),
                                    ),
                                    ("size".to_string(), AttributeValue::N(a.size.to_string())),
                                ]))
                            })
                            .collect(),
                    );
                    req = req
                        .update_expression("SET attachments = :attachments")
                        .expression_attribute_values(":attachments", list);
                }
                let resp = req
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("TicketMessage {id}")))?;
                record_capacity(
                    "update_ticket_message_set_attachments",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
        }
        Ok(())
    }

    async fn get_ticket_id_by_rfc_message_id(
        &self,
        rfc_message_id: &str,
    ) -> db::Result<Option<String>> {
        let resp = self
            .client
            .query()
            .table_name(self.table_name("ticket_message"))
            .index_name("rfc_message_id-index")
            .key_condition_expression("rfc_message_id = :v")
            .expression_attribute_values(":v", AttributeValue::S(rfc_message_id.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "get_ticket_id_by_rfc_message_id",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        let message_ids = resp
            .items
            .unwrap_or_default()
            .into_iter()
            .map(|item| Item(item).id())
            .collect::<HydrationResult<Vec<String>>>()?;
        let Some(message_id) = db::at_most_one(message_ids, || {
            format!("Multiple ticket_messages share rfc_message_id {rfc_message_id}")
        })?
        else {
            return Ok(None);
        };

        // Strongly consistent GetItem on the message itself, to read
        // ticket_id back out — the index only projects the message's own id.
        let messages: Vec<Option<db::TicketMessage>> = self
            .get_records("ticket_message", &[message_id.as_str()])
            .await?;
        Ok(messages.into_iter().next().flatten().map(|m| m.ticket_id))
    }

    // ── processed_message ─────────────────────────────────────────────────

    async fn claim_processed_message(
        &self,
        ses_message_id: &str,
        now: u64,
        claimed_until: u64,
        expires_at: u64,
    ) -> db::Result<db::InboundClaim> {
        self.ensure_writable()?;
        // `claimed_until` is present only while a claim is held, so a finished
        // row (and any row from before claims existed) fails both halves of
        // the condition.
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("processed_message"))
            .key(
                "ses_message_id",
                AttributeValue::S(ses_message_id.to_string()),
            )
            .update_expression(
                "SET claimed_until = :until, expires_at = :expires, \
                 ticket_id = if_not_exists(ticket_id, :ticket_id), \
                 message_id = if_not_exists(message_id, :message_id)",
            )
            .condition_expression("attribute_not_exists(ses_message_id) OR claimed_until <= :now")
            .expression_attribute_values(":until", AttributeValue::N(claimed_until.to_string()))
            .expression_attribute_values(":expires", AttributeValue::N(expires_at.to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":ticket_id", AttributeValue::S(new_id()))
            .expression_attribute_values(":message_id", AttributeValue::S(new_id()))
            .return_values(ReturnValue::AllNew)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(
                    "claim_processed_message",
                    r.consumed_capacity(),
                    CapKind::Write,
                );
                let id = |name: &str| {
                    r.attributes()
                        .and_then(|a| a.get(name))
                        .and_then(|v| v.as_s().ok())
                        .cloned()
                        .ok_or_else(|| {
                            db::Error::Infrastructure(format!("processed_message has no {name}"))
                        })
                };
                return Ok(db::InboundClaim::Claimed {
                    ticket_id: id("ticket_id")?,
                    message_id: id("message_id")?,
                });
            }
            Err(SdkError::ServiceError(ref se))
                if se.err().is_conditional_check_failed_exception() => {}
            Err(e) => return Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }

        // Refused: say whether by a finished message or a claim still held.
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("processed_message"))
            .key(
                "ses_message_id",
                AttributeValue::S(ses_message_id.to_string()),
            )
            .consistent_read(true)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "claim_processed_message",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        Ok(match resp.item {
            Some(item) if !item.contains_key("claimed_until") => db::InboundClaim::Done,
            _ => db::InboundClaim::InFlight,
        })
    }

    async fn complete_processed_message(
        &self,
        ses_message_id: &str,
        claimed_until: u64,
        now: u64,
    ) -> db::Result<bool> {
        self.end_inbound_claim(
            "complete_processed_message",
            ses_message_id,
            claimed_until,
            now,
            "SET processed_at = :now REMOVE claimed_until",
        )
        .await
    }

    async fn release_processed_message(
        &self,
        ses_message_id: &str,
        claimed_until: u64,
        now: u64,
    ) -> db::Result<()> {
        self.end_inbound_claim(
            "release_processed_message",
            ses_message_id,
            claimed_until,
            now,
            "SET claimed_until = :now",
        )
        .await
        .map(|_| ())
    }

    // ── email_suppression ─────────────────────────────────────────────────

    async fn get_email_suppressions<T: AsRef<str> + Sync>(
        &self,
        emails: &[T],
    ) -> db::Result<Vec<Option<db::EmailSuppression>>> {
        if emails.is_empty() {
            return Ok(vec![]);
        }
        self.get_records("email_suppression", emails).await
    }

    async fn record_email_suppression(
        &self,
        email: &str,
        reason: db::SuppressionReason,
        detail: Option<&str>,
        now: u64,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        // `detail` is optional, so it only appears in the expression when
        // there is one — never written as Null (CLAUDE.md house rule).
        let mut set = vec![
            "reason = if_not_exists(reason, :reason)",
            "suppressed_at = if_not_exists(suppressed_at, :now)",
            "last_event_at = :now",
        ];
        let mut builder = self
            .client
            .update_item()
            .table_name(self.table_name("email_suppression"))
            .key("id", AttributeValue::S(email.to_string()))
            .expression_attribute_values(":reason", AttributeValue::S(reason.as_str().to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()));
        if let Some(detail) = detail {
            set.push("detail = if_not_exists(detail, :detail)");
            builder = builder
                .expression_attribute_values(":detail", AttributeValue::S(detail.to_string()));
        }
        let resp = builder
            .update_expression(format!("SET {} ADD event_count :one", set.join(", ")))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "record_email_suppression",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(())
    }

    async fn delete_email_suppression(&self, email: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("email_suppression"))
            .key("id", AttributeValue::S(email.to_string()))
            .return_values(ReturnValue::AllOld)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(resp.attributes().is_some_and(|a| !a.is_empty()))
    }

    async fn scan_email_suppressions(
        &self,
        cursor: Option<db::ScanCursor>,
    ) -> db::Result<db::ScanPage<db::EmailSuppression>> {
        self.scan_page("scan_email_suppressions", "email_suppression", cursor, 100)
            .await
    }

    // ── webauthn_credential ───────────────────────────────────────────────

    async fn create_webauthn_credential(
        &self,
        id: &str,
        user_id: &str,
        name: &str,
        passkey_json: &str,
    ) -> db::Result<db::WebauthnCredential> {
        self.ensure_writable()?;
        let now = crate::clock::now_sec();
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("webauthn_credential"))
            .item("id", AttributeValue::S(id.to_string()))
            .item("user_id", AttributeValue::S(user_id.to_string()))
            .item("name", AttributeValue::S(name.to_string()))
            .item("passkey", AttributeValue::S(passkey_json.to_string()))
            .item("created_at", AttributeValue::N(now.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "create_webauthn_credential",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(db::WebauthnCredential {
            id: id.to_string(),
            user_id: user_id.to_string(),
            name: name.to_string(),
            passkey_json: passkey_json.to_string(),
            created_at: now,
            last_used_at: None,
        })
    }

    async fn get_webauthn_credential(
        &self,
        id: &str,
    ) -> db::Result<Option<db::WebauthnCredential>> {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("webauthn_credential"))
            .key("id", AttributeValue::S(id.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "get_webauthn_credential",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        match resp.item {
            Some(item) => Ok(Some(hydrate_item(item)?)),
            None => Ok(None),
        }
    }

    async fn list_webauthn_credentials_by_user(
        &self,
        user_id: &str,
    ) -> db::Result<Vec<db::WebauthnCredential>> {
        query_all("list_webauthn_credentials_by_user", || {
            self.client
                .query()
                .table_name(self.table_name("webauthn_credential"))
                .index_name("user_id-index")
                .key_condition_expression("user_id = :user_id")
                .expression_attribute_values(":user_id", AttributeValue::S(user_id.to_string()))
        })
        .await
    }

    async fn count_webauthn_credentials_by_user(&self, user_id: &str) -> db::Result<usize> {
        // `Select::Count` still reports a per-page count alongside a continuation
        // key, so sum across pages rather than trusting the first response.
        let mut total: usize = 0;
        let mut exclusive_start_key: Option<HashMap<String, AttributeValue>> = None;

        loop {
            let mut builder = self
                .client
                .query()
                .table_name(self.table_name("webauthn_credential"))
                .index_name("user_id-index")
                .key_condition_expression("user_id = :user_id")
                .expression_attribute_values(":user_id", AttributeValue::S(user_id.to_string()))
                .select(aws_sdk_dynamodb::types::Select::Count)
                .return_consumed_capacity(ReturnConsumedCapacity::Total);
            if let Some(esk) = exclusive_start_key.take() {
                builder = builder.set_exclusive_start_key(Some(esk));
            }

            let resp = builder
                .send()
                .await
                .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
            record_capacity(
                "count_webauthn_credentials_by_user",
                resp.consumed_capacity(),
                CapKind::Read,
            );

            total += resp.count.max(0) as usize;
            exclusive_start_key = resp.last_evaluated_key;
            if exclusive_start_key.is_none() {
                return Ok(total);
            }
        }
    }

    async fn update_webauthn_credential(
        &self,
        id: &str,
        change: db::WebauthnCredentialUpdate,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        match change {
            db::WebauthnCredentialUpdate::Rename(name) => {
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("webauthn_credential"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET #n = :name")
                    .expression_attribute_names("#n", "name")
                    .expression_attribute_values(":name", AttributeValue::S(name))
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("WebauthnCredential {id}")))?;
                record_capacity(
                    "update_webauthn_credential_rename",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
            db::WebauthnCredentialUpdate::TouchLastUsed { passkey_json } => {
                let now = crate::clock::now_sec();
                let resp = self
                    .client
                    .update_item()
                    .table_name(self.table_name("webauthn_credential"))
                    .key("id", AttributeValue::S(id.to_string()))
                    .condition_expression("attribute_exists(id)")
                    .update_expression("SET last_used_at = :last_used_at, passkey = :passkey_json")
                    .expression_attribute_values(
                        ":last_used_at",
                        AttributeValue::N(now.to_string()),
                    )
                    .expression_attribute_values(":passkey_json", AttributeValue::S(passkey_json))
                    .return_consumed_capacity(ReturnConsumedCapacity::Total)
                    .send()
                    .await
                    .map_err(|e| map_update_err(e, format!("WebauthnCredential {id}")))?;
                record_capacity(
                    "update_webauthn_credential_touch",
                    resp.consumed_capacity(),
                    CapKind::Write,
                );
            }
        }
        Ok(())
    }

    async fn delete_webauthn_credential(&self, id: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("webauthn_credential"))
            .key("id", AttributeValue::S(id.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    // ── ephemeral_state (generic) ────────────────────────────────────────────

    async fn put_ephemeral_state(
        &self,
        id: &str,
        kind: &str,
        payload: &str,
        expires_at: u64,
    ) -> db::Result<()> {
        self.ensure_writable()?;
        let resp = self
            .client
            .put_item()
            .table_name(self.table_name("ephemeral_state"))
            .item("id", AttributeValue::S(id.to_string()))
            .item("kind", AttributeValue::S(kind.to_string()))
            .item("payload", AttributeValue::S(payload.to_string()))
            .item("expires_at", AttributeValue::N(expires_at.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "put_ephemeral_state",
            resp.consumed_capacity(),
            CapKind::Write,
        );
        Ok(())
    }

    async fn get_ephemeral_state(&self, id: &str) -> db::Result<Option<db::EphemeralState>> {
        let resp = self
            .client
            .get_item()
            .table_name(self.table_name("ephemeral_state"))
            .key("id", AttributeValue::S(id.to_string()))
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        record_capacity(
            "get_ephemeral_state",
            resp.consumed_capacity(),
            CapKind::Read,
        );
        match resp.item {
            Some(item) => Ok(Some(hydrate_item(item)?)),
            None => Ok(None),
        }
    }

    async fn delete_ephemeral_state(&self, id: &str) -> db::Result<()> {
        self.ensure_writable()?;
        self.client
            .delete_item()
            .table_name(self.table_name("ephemeral_state"))
            .key("id", AttributeValue::S(id.to_string()))
            .send()
            .await
            .map_err(|e| db::Error::Infrastructure(sdk_err_msg(e)))?;
        Ok(())
    }

    // ── WebAuthn challenge state — a thin view over ephemeral_state ─────────

    async fn put_webauthn_state(
        &self,
        id: &str,
        kind: &str,
        user_id: Option<&str>,
        state_json: &str,
        expires_at: u64,
    ) -> db::Result<()> {
        let payload = serde_json::json!({
            "user_id": user_id,
            "state_json": state_json,
        })
        .to_string();
        self.put_ephemeral_state(id, kind, &payload, expires_at)
            .await
    }

    async fn get_webauthn_state(&self, id: &str) -> db::Result<Option<db::WebauthnState>> {
        let Some(state) = self.get_ephemeral_state(id).await? else {
            return Ok(None);
        };
        let payload: serde_json::Value = serde_json::from_str(&state.payload)
            .map_err(|e| db::Error::Hydration(format!("WebauthnState payload: {e}")))?;
        let state_json = payload
            .get("state_json")
            .and_then(|v| v.as_str())
            .ok_or_else(|| db::Error::Hydration("WebauthnState payload missing state_json".into()))?
            .to_string();
        let user_id = payload
            .get("user_id")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Ok(Some(db::WebauthnState {
            id: state.id,
            kind: state.kind,
            user_id,
            state_json,
            expires_at: state.expires_at,
        }))
    }

    async fn delete_webauthn_state(&self, id: &str) -> db::Result<()> {
        self.delete_ephemeral_state(id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(fields: Vec<(&str, AttributeValue)>) -> Item {
        Item(
            fields
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    #[test]
    fn new_id_is_a_12_char_nanoid() {
        let id = new_id();
        assert_eq!(id.len(), 12);
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn id_reads_the_id_field() {
        let i = item(vec![("id", AttributeValue::S("abc123".into()))]);
        assert_eq!(i.id().unwrap(), "abc123");
    }

    #[test]
    fn id_errors_when_missing() {
        let i = item(vec![]);
        assert!(i.id().is_err());
    }

    #[test]
    fn id_errors_when_not_a_string() {
        let i = item(vec![("id", AttributeValue::N("1".into()))]);
        assert!(i.id().is_err());
    }

    #[test]
    fn string_field_reads_present_and_missing() {
        let i = item(vec![("name", AttributeValue::S("hi".into()))]);
        assert_eq!(i.string_field("name").unwrap(), Some("hi".to_string()));
        assert_eq!(i.string_field("missing").unwrap(), None);
    }

    #[test]
    fn string_field_errors_on_wrong_type() {
        let i = item(vec![("name", AttributeValue::N("1".into()))]);
        assert!(i.string_field("name").is_err());
    }

    #[test]
    fn i64_field_reads_present_and_missing() {
        let i = item(vec![("n", AttributeValue::N("42".into()))]);
        assert_eq!(i.i64_field("n").unwrap(), Some(42));
        assert_eq!(i.i64_field("missing").unwrap(), None);
    }

    #[test]
    fn bool_field_reads_present_and_missing() {
        let i = item(vec![("b", AttributeValue::Bool(true))]);
        assert_eq!(i.bool_field("b").unwrap(), Some(true));
        assert_eq!(i.bool_field("missing").unwrap(), None);
    }

    #[test]
    fn string_set_field_missing_is_empty() {
        let i = item(vec![]);
        assert_eq!(i.string_set_field("tags").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn string_set_field_reads_the_set() {
        let i = item(vec![(
            "tags",
            AttributeValue::Ss(vec!["a".into(), "b".into()]),
        )]);
        assert_eq!(i.string_set_field("tags").unwrap(), vec!["a", "b"]);
    }

    #[test]
    fn has_field_is_true_regardless_of_type() {
        let i = item(vec![("marker", AttributeValue::N("1".into()))]);
        assert!(i.has_field("marker"));
        assert!(!i.has_field("absent"));
    }

    /// A tiny hydration target, local to the tests, exercising [`hydrate_item`] and
    /// [`hydrate_items_lenient`]'s per-row id tagging.
    #[derive(Debug, PartialEq)]
    struct TestRow {
        id: String,
        name: String,
    }

    impl HasID for TestRow {
        fn id(&self) -> &str {
            &self.id
        }
    }

    impl TryInto<TestRow> for Item {
        type Error = HydrationError;
        fn try_into(self) -> Result<TestRow, Self::Error> {
            Ok(TestRow {
                id: self.id()?,
                name: self
                    .string_field("name")?
                    .ok_or_else(|| anyhow!("TestRow missing name"))?,
            })
        }
    }

    #[test]
    fn hydrate_items_lenient_reports_each_row_independently() {
        let rows = vec![
            HashMap::from([
                ("id".to_string(), AttributeValue::S("r1".into())),
                ("name".to_string(), AttributeValue::S("Row One".into())),
            ]),
            // Missing `name` — should fail, tagged with its id.
            HashMap::from([("id".to_string(), AttributeValue::S("r2".into()))]),
        ];
        let results: Vec<HydrationResult<TestRow>> = hydrate_items_lenient(Some(rows));
        assert_eq!(results.len(), 2);
        assert_eq!(
            results[0].as_ref().unwrap(),
            &TestRow {
                id: "r1".into(),
                name: "Row One".into()
            }
        );
        let err = results[1].as_ref().unwrap_err();
        assert_eq!(err.record_id(), Some("r2"));
    }

    #[test]
    fn hydrate_items_lenient_of_empty_input_is_empty() {
        let results: Vec<HydrationResult<TestRow>> = hydrate_items_lenient(None);
        assert!(results.is_empty());
    }

    #[test]
    fn page_scan_direction_no_cursor_scans_in_the_list_order() {
        // descending=true (the default, newest-first list): no cursor scans
        // backward through the index (scan_forward=false) to get the newest
        // items first, and there's no "previous page" boundary to speak of.
        assert_eq!(page_scan_direction(false, false, true), (false, false));
        assert_eq!(page_scan_direction(false, false, false), (true, false));
    }

    #[test]
    fn page_scan_direction_after_cursor_continues_forward_in_list_order() {
        assert_eq!(page_scan_direction(true, false, true), (false, false));
        assert_eq!(page_scan_direction(true, false, false), (true, false));
    }

    #[test]
    fn page_scan_direction_before_cursor_scans_backward_and_flags_reverse() {
        // `before` means "give me the page ending just before this cursor" —
        // scanned against the list's order, then reversed back for output.
        assert_eq!(page_scan_direction(false, true, true), (true, true));
        assert_eq!(page_scan_direction(false, true, false), (false, true));
    }
}
