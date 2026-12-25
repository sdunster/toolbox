//! [`db::SupportStore`] on DynamoDB: inbound addresses, API tokens, tickets, mail
//! delivery and suppression, and broadcasts.

use super::{
    CapKind, Handler, HydrationError, HydrationResult, Item, NANOID_ALPHABET,
    conditional_write_result, hydrate_item, hydrate_items, map_update_err, new_id,
    page_scan_direction, query_all, record_capacity, sdk_err_msg,
};
use crate::db;
use anyhow::anyhow;
use aws_sdk_dynamodb::error::SdkError;
use aws_sdk_dynamodb::types::{AttributeValue, ReturnConsumedCapacity, ReturnValue};
use nanoid::nanoid;
use std::collections::HashMap;

impl Item {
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

impl Handler {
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
}

impl db::SupportStore for Handler {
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
            // caller-supplied (see db::SupportStore::create_api_token's doc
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
}
