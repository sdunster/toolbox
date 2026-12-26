//! What became of an email, as tickets and broadcasts both show it.

use async_graphql::{Enum, SimpleObject};

use crate::db;

/// `BroadcastRecipient.deliveryStatus` — see `db::DeliveryStatus`.
#[derive(Enum, Copy, Clone, Debug, PartialEq, Eq)]
pub enum DeliveryStatusType {
    Delayed,
    Delivered,
    Bounced,
    Rejected,
    Complained,
}

impl From<db::DeliveryStatus> for DeliveryStatusType {
    fn from(s: db::DeliveryStatus) -> Self {
        match s {
            db::DeliveryStatus::Delayed => Self::Delayed,
            db::DeliveryStatus::Delivered => Self::Delivered,
            db::DeliveryStatus::Bounced => Self::Bounced,
            db::DeliveryStatus::Rejected => Self::Rejected,
            db::DeliveryStatus::Complained => Self::Complained,
        }
    }
}

/// One recipient's delivery status for a ticket message — see
/// `TicketMessage.deliveries`.
#[derive(SimpleObject, Clone, Debug, PartialEq)]
#[graphql(name = "MessageDelivery")]
pub struct MessageDeliveryInfo {
    pub email: String,
    pub status: DeliveryStatusType,
    pub detail: Option<String>,
    pub updated_at: i64,
}

impl From<db::MessageDelivery> for MessageDeliveryInfo {
    fn from(d: db::MessageDelivery) -> Self {
        Self {
            email: d.email,
            status: d.status.into(),
            detail: d.detail,
            updated_at: d.updated_at as i64,
        }
    }
}

/// Why an address is on the suppression list — `db::SuppressionReason`
/// over GraphQL.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
pub enum SuppressionReasonType {
    /// A permanent bounce: the mailbox doesn't exist or refuses mail.
    HardBounce,
    /// The recipient marked our mail as spam.
    Complaint,
}

impl From<db::SuppressionReason> for SuppressionReasonType {
    fn from(r: db::SuppressionReason) -> Self {
        match r {
            db::SuppressionReason::HardBounce => Self::HardBounce,
            db::SuppressionReason::Complaint => Self::Complaint,
        }
    }
}

/// An address Toolbox no longer mails — see `crate::suppression`. Only
/// ever exposed for an address already on a ticket the caller can see,
/// and without saying which instance's mail triggered it.
#[derive(SimpleObject, Clone, Debug)]
pub struct UndeliverableEmail {
    pub email: String,
    pub reason: SuppressionReasonType,
    pub suppressed_at: i64,
}

impl From<db::EmailSuppression> for UndeliverableEmail {
    fn from(s: db::EmailSuppression) -> Self {
        Self {
            email: s.email,
            reason: s.reason.into(),
            suppressed_at: s.suppressed_at as i64,
        }
    }
}
