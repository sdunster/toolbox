//! [`db::AccountStore`] on DynamoDB: instances, memberships, users and sign-in.

use super::{
    CapKind, Handler, HydrationError, HydrationResult, Item, hydrate_item, map_update_err, new_id,
    query_all, record_capacity, scan_all, sdk_err_msg, set_remove_expression,
};
use crate::db;
use anyhow::anyhow;
use aws_sdk_dynamodb::error::SdkError;
use aws_sdk_dynamodb::types::{AttributeValue, ReturnConsumedCapacity, ReturnValue};
use std::collections::HashMap;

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

impl db::AccountStore for Handler {
    // ── instance ──────────────────────────────────────────────────────────

    async fn get_instances<T: AsRef<str> + Sync>(
        &self,
        ids: &[T],
    ) -> db::Result<Vec<Option<db::Instance>>> {
        self.get_records("instance", ids).await
    }

    async fn get_instance_id_by_slug(&self, slug: &str) -> db::Result<Option<String>> {
        if slug.is_empty() {
            return Ok(None); // DynamoDB refuses an empty key.
        }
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
            // `db::AccountStore::create_instance`.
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
        min_interval: u64,
    ) -> db::Result<bool> {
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
            .condition_expression("attribute_not_exists(last_sent_at) OR last_sent_at <= :cutoff")
            .expression_attribute_values(
                ":cutoff",
                AttributeValue::N(now.saturating_sub(min_interval).to_string()),
            )
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity("put_login_code", r.consumed_capacity(), CapKind::Write);
                Ok(true)
            }
            Err(SdkError::ServiceError(se)) if se.err().is_conditional_check_failed_exception() => {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn count_login_code_attempt(
        &self,
        email: &str,
        now: u64,
        max_attempts: u64,
    ) -> db::Result<Option<db::LoginCode>> {
        self.ensure_writable()?;
        let resp = self
            .client
            .update_item()
            .table_name(self.table_name("login_code"))
            .key("email", AttributeValue::S(email.to_string()))
            .update_expression("ADD attempts :one")
            // False when there is no row, so this never creates one.
            .condition_expression("expires_at > :now AND attempts < :max")
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":max", AttributeValue::N(max_attempts.to_string()))
            .return_values(ReturnValue::AllNew)
            .return_consumed_capacity(ReturnConsumedCapacity::Total)
            .send()
            .await;
        match resp {
            Ok(r) => {
                record_capacity(
                    "count_login_code_attempt",
                    r.consumed_capacity(),
                    CapKind::Write,
                );
                Ok(r.attributes.map(hydrate_item).transpose()?)
            }
            Err(SdkError::ServiceError(se)) if se.err().is_conditional_check_failed_exception() => {
                Ok(None)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn take_login_code(&self, email: &str, code_hash: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("login_code"))
            .key("email", AttributeValue::S(email.to_string()))
            .condition_expression("code_hash = :hash")
            .expression_attribute_values(":hash", AttributeValue::S(code_hash.to_string()))
            .send()
            .await;
        match resp {
            Ok(_) => Ok(true),
            Err(SdkError::ServiceError(se)) if se.err().is_conditional_check_failed_exception() => {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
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
            // A code or a challenge is often used moments after it is written.
            .consistent_read(true)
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

    async fn replace_ephemeral_state(
        &self,
        was: Option<&str>,
        id: &str,
        kind: &str,
        payload: &str,
        expires_at: u64,
    ) -> db::Result<bool> {
        self.ensure_writable()?;
        let mut put = self
            .client
            .put_item()
            .table_name(self.table_name("ephemeral_state"))
            .item("id", AttributeValue::S(id.to_string()))
            .item("kind", AttributeValue::S(kind.to_string()))
            .item("payload", AttributeValue::S(payload.to_string()))
            .item("expires_at", AttributeValue::N(expires_at.to_string()));
        put = match was {
            Some(was) => put
                .condition_expression("payload = :was")
                .expression_attribute_values(":was", AttributeValue::S(was.to_string())),
            None => put.condition_expression("attribute_not_exists(id)"),
        };
        match put.send().await {
            Ok(_) => Ok(true),
            Err(SdkError::ServiceError(se)) if se.err().is_conditional_check_failed_exception() => {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
    }

    async fn take_ephemeral_state(&self, id: &str, payload: &str) -> db::Result<bool> {
        self.ensure_writable()?;
        let resp = self
            .client
            .delete_item()
            .table_name(self.table_name("ephemeral_state"))
            .key("id", AttributeValue::S(id.to_string()))
            .condition_expression("payload = :payload")
            .expression_attribute_values(":payload", AttributeValue::S(payload.to_string()))
            .send()
            .await;
        match resp {
            Ok(_) => Ok(true),
            Err(SdkError::ServiceError(se)) if se.err().is_conditional_check_failed_exception() => {
                Ok(false)
            }
            Err(e) => Err(db::Error::Infrastructure(sdk_err_msg(e))),
        }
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
