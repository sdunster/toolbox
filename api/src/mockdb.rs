//! In-process implementation of [`crate::db::Handler`] that fails every method.
//!
//! This is *not* a lightweight substitute for a real database — its job is
//! exercising error paths (what happens when the DB call in the middle of a
//! resolver fails?), not standing in for one. Tests that need actual data need a
//! real DynamoDB (Local or otherwise); `bin/export-schema` and
//! `tests/graphql_error_codes.rs` use this because they only need *a* type that
//! implements [`crate::db::Handler`], never because they read or write through it.

use crate::db;

#[derive(Debug, Default, Clone, Copy)]
pub struct Handler;

impl Handler {
    pub fn new() -> Self {
        Self
    }

    /// Every method routes through this rather than inventing its own error, so a
    /// mockdb failure always reads the same way regardless of which method
    /// produced it.
    fn unsupported<T>() -> db::Result<T> {
        Err(db::Error::Infrastructure(
            "mockdb operation not implemented".to_string(),
        ))
    }
}

impl db::AccountStore for Handler {
    // ── instance ──────────────────────────────────────────────────────────

    async fn get_instances<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::Instance>>> {
        Self::unsupported()
    }

    async fn get_instance_id_by_slug(&self, _slug: &str) -> db::Result<Option<String>> {
        Self::unsupported()
    }

    async fn create_instance(
        &self,
        _name: &str,
        _slug: &str,
        _from_name: &str,
        _signature: &str,
        _public_submission_enabled: bool,
        _kind: db::InstanceKind,
    ) -> db::Result<db::Instance> {
        Self::unsupported()
    }

    async fn update_instance(
        &self,
        _id: &str,
        _change: db::InstanceUpdateShape<'_>,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn list_instances(&self) -> db::Result<Vec<db::Instance>> {
        Self::unsupported()
    }

    // ── membership ────────────────────────────────────────────────────────

    async fn create_membership(
        &self,
        _user_id: &str,
        _instance_id: &str,
        _role: db::MembershipRole,
    ) -> db::Result<db::Membership> {
        Self::unsupported()
    }

    async fn delete_membership(&self, _id: &str) -> db::Result<()> {
        Self::unsupported()
    }

    async fn update_membership_role(&self, _id: &str, _role: db::MembershipRole) -> db::Result<()> {
        Self::unsupported()
    }

    async fn update_membership_notification_settings(
        &self,
        _id: &str,
        _patch: &db::NotificationSettingsPatch,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn list_memberships_by_user(&self, _user_id: &str) -> db::Result<Vec<db::Membership>> {
        Self::unsupported()
    }

    async fn list_memberships_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::Membership>> {
        Self::unsupported()
    }

    // ── user ──────────────────────────────────────────────────────────────

    async fn get_users<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::User>>> {
        Self::unsupported()
    }

    async fn get_user_id_by_email(&self, _email: &str) -> db::Result<Option<String>> {
        Self::unsupported()
    }

    async fn create_user(&self, _email: &str, _name: &str) -> db::Result<db::User> {
        Self::unsupported()
    }

    async fn list_users(&self) -> db::Result<Vec<db::User>> {
        Self::unsupported()
    }

    async fn update_user(&self, _id: &str, _change: db::UserUpdateShape<'_>) -> db::Result<()> {
        Self::unsupported()
    }

    // ── login_code ────────────────────────────────────────────────────────

    async fn put_login_code(
        &self,
        _email: &str,
        _code_hash: &str,
        _expires_at: u64,
        _now: u64,
        _min_interval: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn count_login_code_attempt(
        &self,
        _email: &str,
        _now: u64,
        _max_attempts: u64,
    ) -> db::Result<Option<db::LoginCode>> {
        Self::unsupported()
    }

    async fn take_login_code(&self, _email: &str, _code_hash: &str) -> db::Result<bool> {
        Self::unsupported()
    }

    // ── user_token ────────────────────────────────────────────────────────

    async fn create_user_token(
        &self,
        _id: &str,
        _token_hash: &str,
        _user_id: &str,
        _expires_at: u64,
    ) -> db::Result<db::UserToken> {
        Self::unsupported()
    }

    async fn get_user_token(&self, _id: &str) -> db::Result<Option<db::UserToken>> {
        Self::unsupported()
    }

    async fn update_user_token(
        &self,
        _id: &str,
        _change: db::UserTokenUpdateShape,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn delete_user_token(&self, _id: &str) -> db::Result<()> {
        Self::unsupported()
    }

    // ── oauth_grant ───────────────────────────────────────────────────────

    async fn create_oauth_grant(&self, _grant: &db::OAuthGrant) -> db::Result<()> {
        Self::unsupported()
    }

    async fn get_oauth_grant(&self, _id: &str) -> db::Result<Option<db::OAuthGrant>> {
        Self::unsupported()
    }

    async fn update_oauth_grant(
        &self,
        _id: &str,
        _change: db::OAuthGrantUpdateShape,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn delete_oauth_grant(&self, _id: &str) -> db::Result<()> {
        Self::unsupported()
    }

    async fn list_oauth_grants_by_user(&self, _user_id: &str) -> db::Result<Vec<db::OAuthGrant>> {
        Self::unsupported()
    }

    // ── webauthn_credential ───────────────────────────────────────────────

    async fn create_webauthn_credential(
        &self,
        _id: &str,
        _user_id: &str,
        _name: &str,
        _passkey_json: &str,
    ) -> db::Result<db::WebauthnCredential> {
        Self::unsupported()
    }

    async fn get_webauthn_credential(
        &self,
        _id: &str,
    ) -> db::Result<Option<db::WebauthnCredential>> {
        Self::unsupported()
    }

    async fn list_webauthn_credentials_by_user(
        &self,
        _user_id: &str,
    ) -> db::Result<Vec<db::WebauthnCredential>> {
        Self::unsupported()
    }

    async fn count_webauthn_credentials_by_user(&self, _user_id: &str) -> db::Result<usize> {
        Self::unsupported()
    }

    async fn update_webauthn_credential(
        &self,
        _id: &str,
        _change: db::WebauthnCredentialUpdate,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn delete_webauthn_credential(&self, _id: &str) -> db::Result<()> {
        Self::unsupported()
    }

    // ── ephemeral_state (generic) ────────────────────────────────────────────

    async fn put_ephemeral_state(
        &self,
        _id: &str,
        _kind: &str,
        _payload: &str,
        _expires_at: u64,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn get_ephemeral_state(&self, _id: &str) -> db::Result<Option<db::EphemeralState>> {
        Self::unsupported()
    }

    async fn delete_ephemeral_state(&self, _id: &str) -> db::Result<()> {
        Self::unsupported()
    }

    async fn replace_ephemeral_state(
        &self,
        _was: Option<&str>,
        _id: &str,
        _kind: &str,
        _payload: &str,
        _expires_at: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn take_ephemeral_state(&self, _id: &str, _payload: &str) -> db::Result<bool> {
        Self::unsupported()
    }

    // ── WebAuthn challenge state ──────────────────────────────────────────────

    async fn put_webauthn_state(
        &self,
        _id: &str,
        _kind: &str,
        _user_id: Option<&str>,
        _state_json: &str,
        _expires_at: u64,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn get_webauthn_state(&self, _id: &str) -> db::Result<Option<db::WebauthnState>> {
        Self::unsupported()
    }

    async fn delete_webauthn_state(&self, _id: &str) -> db::Result<()> {
        Self::unsupported()
    }
}

impl db::SupportStore for Handler {
    // ── inbound_address ──────────────────────────────────────────────────────

    async fn create_inbound_address(
        &self,
        _address: &str,
        _instance_id: &str,
        _kind: db::AddressKind,
    ) -> db::Result<db::InboundAddress> {
        Self::unsupported()
    }

    async fn get_inbound_address(&self, _address: &str) -> db::Result<Option<db::InboundAddress>> {
        Self::unsupported()
    }

    async fn delete_inbound_address(&self, _address: &str) -> db::Result<()> {
        Self::unsupported()
    }

    async fn list_inbound_addresses_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::InboundAddress>> {
        Self::unsupported()
    }

    // ── api_token ─────────────────────────────────────────────────────────

    async fn create_api_token(
        &self,
        _id: &str,
        _instance_id: &str,
        _name: &str,
        _token_hash: &str,
        _created_by_user_id: &str,
    ) -> db::Result<db::ApiToken> {
        Self::unsupported()
    }

    async fn get_api_token(&self, _id: &str) -> db::Result<Option<db::ApiToken>> {
        Self::unsupported()
    }

    async fn list_api_tokens_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::ApiToken>> {
        Self::unsupported()
    }

    async fn update_api_token(
        &self,
        _id: &str,
        _change: db::ApiTokenUpdateShape<'_>,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn delete_api_token(&self, _id: &str) -> db::Result<()> {
        Self::unsupported()
    }

    // ── broadcast ─────────────────────────────────────────────────────────

    async fn create_broadcast(&self, _broadcast: &db::Broadcast) -> db::Result<()> {
        Self::unsupported()
    }

    async fn claim_broadcast_recipient(&self, _id: &str, _index: usize) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_broadcast_progress(
        &self,
        _id: &str,
        _seq: u64,
        _next_batch_at: Option<u64>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_broadcast_send_result(
        &self,
        _id: &str,
        _index: usize,
        _result: &db::BroadcastSendResult,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_broadcast_delivery(
        &self,
        _id: &str,
        _index: usize,
        _update: &db::DeliveryUpdate,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_broadcast_engagement(
        &self,
        _id: &str,
        _index: usize,
        _engagement: db::Engagement,
        _at: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn get_broadcast_consistent(&self, _id: &str) -> db::Result<Option<db::Broadcast>> {
        Self::unsupported()
    }

    async fn update_broadcast_draft(&self, _broadcast: &db::Broadcast) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_broadcast_test_sent(&self, _id: &str, _at: u64) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn start_broadcast_draft(
        &self,
        _id: &str,
        _recipients: &[db::BroadcastRecipient],
        _now: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn delete_broadcast_draft(&self, _id: &str) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn list_broadcasts(
        &self,
        _instance_id: &str,
        _limit: i32,
    ) -> db::Result<Vec<db::Broadcast>> {
        Self::unsupported()
    }

    async fn set_broadcast_senders(
        &self,
        _instance_id: &str,
        _previous: &[db::BroadcastSender],
        _senders: &[db::BroadcastSender],
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    // ── message_delivery ──────────────────────────────────────────────────

    async fn record_message_delivery(
        &self,
        _ticket_id: &str,
        _ses_message_id: &str,
        _email: &str,
        _update: &db::DeliveryUpdate,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn record_message_engagement(
        &self,
        _ticket_id: &str,
        _ses_message_id: &str,
        _engagement: db::Engagement,
        _at: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn list_message_deliveries(
        &self,
        _ticket_id: &str,
    ) -> db::Result<Vec<db::MessageDeliveryRow>> {
        Self::unsupported()
    }

    // ── ticket ────────────────────────────────────────────────────────────

    async fn get_tickets<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::Ticket>>> {
        Self::unsupported()
    }

    async fn increment_ticket_counter(&self, _instance_id: &str) -> db::Result<u64> {
        Self::unsupported()
    }

    async fn create_ticket(
        &self,
        _instance_id: &str,
        _number: u64,
        _subject: &str,
        _requester_emails: &[String],
        _cc_emails: &[String],
    ) -> db::Result<db::Ticket> {
        Self::unsupported()
    }

    async fn create_ticket_with_id(
        &self,
        _id: &str,
        _instance_id: &str,
        _number: u64,
        _subject: &str,
        _requester_emails: &[String],
        _cc_emails: &[String],
    ) -> db::Result<Option<db::Ticket>> {
        Self::unsupported()
    }

    async fn update_ticket(&self, _id: &str, _change: db::TicketUpdateShape<'_>) -> db::Result<()> {
        Self::unsupported()
    }

    async fn list_tickets(
        &self,
        _instance_id: &str,
        _filter: db::TicketListFilter,
        _page: db::ListTicketsPage,
    ) -> db::Result<Vec<db::Ticket>> {
        Self::unsupported()
    }

    async fn get_ticket_id_by_instance_number(
        &self,
        _instance_id: &str,
        _number: u64,
    ) -> db::Result<Option<String>> {
        Self::unsupported()
    }

    // ── ticket_message ───────────────────────────────────────────────────

    async fn create_ticket_message(
        &self,
        _ticket_id: &str,
        _kind: db::TicketMessageKind,
        _author_user_id: Option<&str>,
        _from_email: Option<&str>,
        _to_emails: &[String],
        _cc_emails: &[String],
        _body_text: Option<&str>,
        _body_html: Option<&str>,
        _in_reply_to: Option<&str>,
        _references: Option<&str>,
    ) -> db::Result<db::TicketMessage> {
        Self::unsupported()
    }

    async fn create_ticket_message_with_id(
        &self,
        _id: &str,
        _ticket_id: &str,
        _kind: db::TicketMessageKind,
        _author_user_id: Option<&str>,
        _from_email: Option<&str>,
        _to_emails: &[String],
        _cc_emails: &[String],
        _body_text: Option<&str>,
        _body_html: Option<&str>,
        _in_reply_to: Option<&str>,
        _references: Option<&str>,
    ) -> db::Result<Option<db::TicketMessage>> {
        Self::unsupported()
    }

    async fn list_ticket_messages(&self, _ticket_id: &str) -> db::Result<Vec<db::TicketMessage>> {
        Self::unsupported()
    }

    async fn update_ticket_message(
        &self,
        _id: &str,
        _change: db::TicketMessageUpdateShape<'_>,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn get_ticket_id_by_rfc_message_id(
        &self,
        _rfc_message_id: &str,
    ) -> db::Result<Option<String>> {
        Self::unsupported()
    }

    // ── processed_message ─────────────────────────────────────────────────

    async fn claim_processed_message(
        &self,
        _ses_message_id: &str,
        _now: u64,
        _claimed_until: u64,
        _expires_at: u64,
    ) -> db::Result<db::InboundClaim> {
        Self::unsupported()
    }

    async fn complete_processed_message(
        &self,
        _ses_message_id: &str,
        _claimed_until: u64,
        _now: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn release_processed_message(
        &self,
        _ses_message_id: &str,
        _claimed_until: u64,
        _now: u64,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    // ── email_suppression ─────────────────────────────────────────────────

    async fn get_email_suppressions<T: AsRef<str> + Sync>(
        &self,
        _emails: &[T],
    ) -> db::Result<Vec<Option<db::EmailSuppression>>> {
        Self::unsupported()
    }

    async fn record_email_suppression(
        &self,
        _email: &str,
        _reason: db::SuppressionReason,
        _detail: Option<&str>,
        _now: u64,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn delete_email_suppression(&self, _email: &str) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn scan_email_suppressions(
        &self,
        _cursor: Option<db::ScanCursor>,
    ) -> db::Result<db::ScanPage<db::EmailSuppression>> {
        Self::unsupported()
    }
}

impl db::FinanceStore for Handler {
    // ── client ────────────────────────────────────────────────────────────

    async fn create_client(
        &self,
        _instance_id: &str,
        _fields: &db::ClientFields,
    ) -> db::Result<db::Client> {
        Self::unsupported()
    }

    async fn get_clients<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::Client>>> {
        Self::unsupported()
    }

    async fn list_clients_by_instance(&self, _instance_id: &str) -> db::Result<Vec<db::Client>> {
        Self::unsupported()
    }

    async fn update_client(
        &self,
        _id: &str,
        _fields: &db::ClientFields,
        _archived: bool,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    // ── project ───────────────────────────────────────────────────────────

    async fn create_project(
        &self,
        _instance_id: &str,
        _fields: &db::ProjectFields,
    ) -> db::Result<db::Project> {
        Self::unsupported()
    }

    async fn get_projects<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::Project>>> {
        Self::unsupported()
    }

    async fn list_projects_by_instance(&self, _instance_id: &str) -> db::Result<Vec<db::Project>> {
        Self::unsupported()
    }

    async fn update_project(
        &self,
        _id: &str,
        _change: db::ProjectUpdateShape<'_>,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    // ── billable_item ─────────────────────────────────────────────────────

    async fn create_billable_item(
        &self,
        _item: &db::NewBillableItem<'_>,
    ) -> db::Result<db::BillableItem> {
        Self::unsupported()
    }

    async fn rebill_expense(
        &self,
        _expense_id: &str,
        _item: &db::NewBillableItem<'_>,
    ) -> db::Result<Option<db::BillableItem>> {
        Self::unsupported()
    }

    async fn get_billable_items<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::BillableItem>>> {
        Self::unsupported()
    }

    async fn update_billable_item(
        &self,
        _id: &str,
        _invoice_id: Option<&str>,
        _change: db::BillableItemUpdateShape<'_>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn delete_billable_item(
        &self,
        _id: &str,
        _source_expense_id: Option<&str>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn list_billable_items(
        &self,
        _scope: db::BillableItemScope<'_>,
        _filter: db::BillableItemFilter,
        _page: db::ListBillableItemsPage,
    ) -> db::Result<Vec<db::BillableItem>> {
        Self::unsupported()
    }

    async fn get_billable_items_consistent<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::BillableItem>>> {
        Self::unsupported()
    }

    // ── expense ───────────────────────────────────────────────────────────

    async fn create_expense(
        &self,
        _instance_id: &str,
        _fields: &db::ExpenseFields,
        _created_by_user_id: &str,
    ) -> db::Result<db::Expense> {
        Self::unsupported()
    }

    async fn get_expenses<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::Expense>>> {
        Self::unsupported()
    }

    async fn update_expense(&self, _id: &str, _fields: &db::ExpenseFields) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn delete_expense(&self, _id: &str) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_expense_receipts(
        &self,
        _id: &str,
        _expected: &[db::ExpenseReceipt],
        _receipts: &[db::ExpenseReceipt],
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn list_expenses_in_range(
        &self,
        _instance_id: &str,
        _from: &str,
        _to: &str,
    ) -> db::Result<Vec<db::Expense>> {
        Self::unsupported()
    }

    async fn list_all_expenses_by_project(
        &self,
        _project_id: &str,
    ) -> db::Result<Vec<db::Expense>> {
        Self::unsupported()
    }

    async fn list_expenses(
        &self,
        _scope: db::ExpenseScope<'_>,
        _category: Option<db::ExpenseCategory>,
        _brand: Option<db::BrandFilter<'_>>,
        _page: db::ListExpensesPage,
    ) -> db::Result<Vec<db::Expense>> {
        Self::unsupported()
    }

    async fn sum_vehicle_km_tenths(
        &self,
        _instance_id: &str,
        _user_id: &str,
        _from: &str,
        _to: &str,
    ) -> db::Result<i64> {
        Self::unsupported()
    }

    // ── invoice ───────────────────────────────────────────────────────────

    async fn get_invoices<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::Invoice>>> {
        Self::unsupported()
    }

    async fn get_invoice_consistent(&self, _id: &str) -> db::Result<Option<db::Invoice>> {
        Self::unsupported()
    }

    async fn create_invoice(
        &self,
        _invoice: &db::NewInvoice<'_>,
    ) -> db::Result<Option<db::Invoice>> {
        Self::unsupported()
    }

    async fn update_invoice_details(
        &self,
        _invoice_id: &str,
        _expected_version: u64,
        _reference: Option<&str>,
        _notes: Option<&str>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn add_invoice_items(
        &self,
        _invoice_id: &str,
        _project_id: &str,
        _item_ids: &[String],
        _new_items: &[db::NewBillableItem<'_>],
        _expected_version: u64,
    ) -> db::Result<Option<Vec<db::BillableItem>>> {
        Self::unsupported()
    }

    async fn remove_invoice_items(
        &self,
        _invoice_id: &str,
        _item_ids: &[String],
        _expected_version: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn delete_invoice(
        &self,
        _invoice_id: &str,
        _item_ids: &[String],
        _expected_version: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn finalize_invoice(
        &self,
        _instance_id: &str,
        _invoice_id: &str,
        _expected_version: u64,
        _finalized: &db::FinalizeInvoice<'_>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_invoice_payments(
        &self,
        _invoice_id: &str,
        _expected_version: u64,
        _payments: &[db::InvoicePayment],
        _settled_date: Option<&str>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_invoice_sent(
        &self,
        _invoice_id: &str,
        _sent_at: u64,
        _to: &[String],
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn list_all_finalized_invoices(
        &self,
        _scope: db::InvoiceScope<'_>,
    ) -> db::Result<Vec<db::Invoice>> {
        Self::unsupported()
    }

    async fn set_invoice_pdf_key(&self, _invoice_id: &str, _key: &str) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_draft_invoice_brand(
        &self,
        _invoice_id: &str,
        _brand_id: Option<&str>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn increment_invoice_counter(&self, _instance_id: &str) -> db::Result<u64> {
        Self::unsupported()
    }

    async fn get_invoice_counter(&self, _instance_id: &str) -> db::Result<u64> {
        Self::unsupported()
    }

    async fn set_last_invoice_number(
        &self,
        _instance_id: &str,
        _new_value: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn invoice_number_used(&self, _instance_id: &str, _number: u32) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn list_invoices(
        &self,
        _scope: db::InvoiceScope<'_>,
        _filter: db::InvoiceListFilter,
        _brand: Option<db::BrandFilter<'_>>,
        _page: db::ListInvoicesPage,
    ) -> db::Result<Vec<db::Invoice>> {
        Self::unsupported()
    }

    // ── credit_note ───────────────────────────────────────────────────────

    async fn create_credit_note(
        &self,
        _note: &db::CreditNote,
        _invoice_expected_version: u64,
        _settled_date: Option<&str>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn get_credit_notes<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::CreditNote>>> {
        Self::unsupported()
    }

    async fn get_credit_note_consistent(&self, _id: &str) -> db::Result<Option<db::CreditNote>> {
        Self::unsupported()
    }

    async fn list_credit_notes(
        &self,
        _scope: db::CreditNoteScope<'_>,
        _brand: Option<db::BrandFilter<'_>>,
        _page: db::ListCreditNotesPage,
    ) -> db::Result<Vec<db::CreditNote>> {
        Self::unsupported()
    }

    async fn list_all_credit_notes(
        &self,
        _scope: db::CreditNoteScope<'_>,
    ) -> db::Result<Vec<db::CreditNote>> {
        Self::unsupported()
    }

    async fn increment_credit_note_counter(&self, _instance_id: &str) -> db::Result<u64> {
        Self::unsupported()
    }

    async fn get_credit_note_counter(&self, _instance_id: &str) -> db::Result<u64> {
        Self::unsupported()
    }

    async fn set_last_credit_note_number(
        &self,
        _instance_id: &str,
        _new_value: u64,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn credit_note_number_used(&self, _instance_id: &str, _number: u32) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_credit_note_pdf_key(&self, _id: &str, _key: &str) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn set_credit_note_sent(
        &self,
        _id: &str,
        _sent_at: u64,
        _to: &[String],
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    // ── brand ─────────────────────────────────────────────────────────────

    async fn set_brands(
        &self,
        _instance_id: &str,
        _previous: &[db::Brand],
        _brands: &[db::Brand],
    ) -> db::Result<bool> {
        Self::unsupported()
    }
}

impl db::HouseholdStore for Handler {
    // ── household ─────────────────────────────────────────────────────────

    async fn create_household_person(
        &self,
        _instance_id: &str,
        _fields: &db::HouseholdPersonFields,
    ) -> db::Result<db::HouseholdPerson> {
        Self::unsupported()
    }

    async fn get_household_people<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdPerson>>> {
        Self::unsupported()
    }

    async fn list_household_people_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdPerson>> {
        Self::unsupported()
    }

    async fn update_household_person(
        &self,
        _id: &str,
        _fields: &db::HouseholdPersonFields,
        _archived: bool,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn create_household_account(
        &self,
        _instance_id: &str,
        _fields: &db::HouseholdAccountFields,
    ) -> db::Result<db::HouseholdAccount> {
        Self::unsupported()
    }

    async fn get_household_accounts<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdAccount>>> {
        Self::unsupported()
    }

    async fn list_household_accounts_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdAccount>> {
        Self::unsupported()
    }

    async fn update_household_account(
        &self,
        _id: &str,
        _fields: &db::HouseholdAccountFields,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn create_household_import_batch(
        &self,
        _batch: &db::HouseholdImportBatch,
    ) -> db::Result<db::BatchCreate> {
        Self::unsupported()
    }

    async fn get_household_import_batches<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdImportBatch>>> {
        Self::unsupported()
    }

    async fn list_household_import_batches_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdImportBatch>> {
        Self::unsupported()
    }

    async fn complete_household_import_batch(
        &self,
        _id: &str,
        _result: &db::ImportBatchResult,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn put_household_raw_rows(&self, _rows: &[db::HouseholdRawRow]) -> db::Result<()> {
        Self::unsupported()
    }

    async fn list_household_raw_rows(
        &self,
        _batch_id: &str,
    ) -> db::Result<Vec<db::HouseholdRawRow>> {
        Self::unsupported()
    }

    async fn get_household_import_keys<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdImportKey>>> {
        Self::unsupported()
    }

    async fn insert_household_txns(&self, _txns: &[db::HouseholdTxn]) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn get_household_txns<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdTxn>>> {
        Self::unsupported()
    }

    async fn list_household_txns_by_account(
        &self,
        _account_id: &str,
        _from: Option<&str>,
        _to: Option<&str>,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        Self::unsupported()
    }

    async fn list_household_txns_by_instance(
        &self,
        _instance_id: &str,
        _from: Option<&str>,
        _to: Option<&str>,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        Self::unsupported()
    }

    async fn list_household_txns_spread_until(
        &self,
        _instance_id: &str,
        _from: &str,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        Self::unsupported()
    }

    async fn list_household_provisional_txns(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdTxn>> {
        Self::unsupported()
    }

    async fn void_household_provisional(
        &self,
        _id: &str,
        _at: u64,
        _reason: Option<&str>,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn update_household_provisional(
        &self,
        _write: &db::ProvisionalEditWrite,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn match_household_provisional(
        &self,
        _write: &db::ProvisionalMatchWrite,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn unmatch_household_provisional(
        &self,
        _write: &db::ProvisionalMatchWrite,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn household_txn_neighbour(
        &self,
        _account_id: &str,
        _date: &str,
        _which: db::Neighbour,
    ) -> db::Result<Option<db::HouseholdTxn>> {
        Self::unsupported()
    }

    async fn put_household_conflicts(&self, _c: &[db::HouseholdConflict]) -> db::Result<()> {
        Self::unsupported()
    }

    async fn get_household_conflicts<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdConflict>>> {
        Self::unsupported()
    }

    async fn list_household_conflicts_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdConflict>> {
        Self::unsupported()
    }

    async fn resolve_household_conflict(
        &self,
        _id: &str,
        _resolution: db::ConflictResolution,
        _resolved_by_user_id: Option<&str>,
        _insert: &[db::HouseholdTxn],
        _supersede_ids: &[String],
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn update_household_txn_enrichment(
        &self,
        _txn_id: &str,
        _expected_version: u32,
        _enrichment: &db::TxnEnrichment,
        _event: &db::HouseholdEnrichmentEvent,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn rewrite_household_txn_enrichment(
        &self,
        _txn_id: &str,
        _expected_version: u32,
        _enrichment: &db::TxnEnrichment,
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn update_household_txn_enrichments(
        &self,
        _writes: &[db::TxnEnrichmentWrite],
    ) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn list_household_enrichment_events(
        &self,
        _txn_id: &str,
    ) -> db::Result<Vec<db::HouseholdEnrichmentEvent>> {
        Self::unsupported()
    }

    async fn create_household_merchant(
        &self,
        _instance_id: &str,
        _name: &str,
    ) -> db::Result<db::HouseholdMerchant> {
        Self::unsupported()
    }

    async fn get_household_merchants<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdMerchant>>> {
        Self::unsupported()
    }

    async fn list_household_merchants_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdMerchant>> {
        Self::unsupported()
    }

    async fn update_household_merchant(&self, _id: &str, _name: &str) -> db::Result<()> {
        Self::unsupported()
    }

    async fn create_household_rule(
        &self,
        _instance_id: &str,
        _fields: &db::HouseholdRuleFields,
    ) -> db::Result<db::HouseholdRule> {
        Self::unsupported()
    }

    async fn get_household_rules<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdRule>>> {
        Self::unsupported()
    }

    async fn list_household_rules_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdRule>> {
        Self::unsupported()
    }

    async fn update_household_rule(
        &self,
        _id: &str,
        _fields: &db::HouseholdRuleFields,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn put_household_balance_check(&self, _c: &db::HouseholdBalanceCheck) -> db::Result<()> {
        Self::unsupported()
    }

    async fn get_household_balance_checks<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdBalanceCheck>>> {
        Self::unsupported()
    }

    async fn list_household_balance_checks_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdBalanceCheck>> {
        Self::unsupported()
    }

    async fn delete_household_balance_check(&self, _id: &str) -> db::Result<()> {
        Self::unsupported()
    }

    async fn put_household_receipt(&self, _r: &db::HouseholdReceipt) -> db::Result<()> {
        Self::unsupported()
    }

    async fn get_household_receipts<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdReceipt>>> {
        Self::unsupported()
    }

    async fn list_household_receipts_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdReceipt>> {
        Self::unsupported()
    }

    async fn list_household_receipt_txn_ids(&self, _instance_id: &str) -> db::Result<Vec<String>> {
        Self::unsupported()
    }

    async fn list_household_receipts_by_txn(
        &self,
        _txn_id: &str,
    ) -> db::Result<Vec<db::HouseholdReceipt>> {
        Self::unsupported()
    }

    async fn update_household_receipt_details(
        &self,
        _id: &str,
        _details: &db::ReceiptDetails,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn remove_household_receipt(&self, _id: &str, _removed_at: u64) -> db::Result<()> {
        Self::unsupported()
    }

    async fn put_household_receipt_items(
        &self,
        _items: &[db::HouseholdReceiptItem],
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn set_household_receipt_items(
        &self,
        _receipt: &db::HouseholdReceipt,
        _items: &[db::HouseholdReceiptItem],
        _total_cents: i64,
    ) -> db::Result<()> {
        Self::unsupported()
    }

    async fn get_household_receipt_items<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdReceiptItem>>> {
        Self::unsupported()
    }

    async fn search_household_receipt_items(
        &self,
        _instance_id: &str,
        _from: &str,
        _to: &str,
        _tokens: &[String],
    ) -> db::Result<Vec<db::HouseholdReceiptItem>> {
        Self::unsupported()
    }

    async fn save_household_holdings(&self, _h: &[db::HouseholdHolding]) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn get_household_holdings<T: AsRef<str> + Sync>(
        &self,
        _ids: &[T],
    ) -> db::Result<Vec<Option<db::HouseholdHolding>>> {
        Self::unsupported()
    }

    async fn list_household_holdings_by_instance(
        &self,
        _instance_id: &str,
    ) -> db::Result<Vec<db::HouseholdHolding>> {
        Self::unsupported()
    }

    async fn delete_household_holding(&self, _id: &str, _version: u64) -> db::Result<bool> {
        Self::unsupported()
    }

    async fn put_household_fx_rates(
        &self,
        _instance_id: &str,
        _pair: &str,
        _source: &str,
        _rates: &[db::FxRateInput],
    ) -> db::Result<usize> {
        Self::unsupported()
    }

    async fn get_household_fx_rate_on_or_before(
        &self,
        _instance_id: &str,
        _pair: &str,
        _date: &str,
    ) -> db::Result<Option<db::FxRate>> {
        Self::unsupported()
    }

    async fn list_household_fx_rates(
        &self,
        _instance_id: &str,
        _pair: &str,
        _from: &str,
        _to: &str,
    ) -> db::Result<Vec<db::FxRate>> {
        Self::unsupported()
    }

    // ── household_event ───────────────────────────────────────────────────

    async fn set_household_events(
        &self,
        _instance_id: &str,
        _previous: &[db::HouseholdEvent],
        _events: &[db::HouseholdEvent],
    ) -> db::Result<bool> {
        Self::unsupported()
    }
}
