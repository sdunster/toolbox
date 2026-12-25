//! The best-effort email a customer gets about something that has already
//! happened to their ticket: the acknowledgement of a new one, a close or
//! reopen notice.

use tracing::{info, warn};

use super::one;
use crate::app::{HasDb, HasMail};
use crate::db;
use crate::db::prelude::*;
use crate::mail::Handler as _;
use crate::outbound;
use crate::suppression;

/// Build, send and record (as a `System` message) one notice about `ticket`, to
/// whichever of these addresses can be delivered to. **Every failure, at any
/// stage, is logged and swallowed**: the ticket exists, or its status changed, by
/// the time this runs, and failing the operation would invite a retry that opens
/// a second ticket. Contrast [`super::tickets::reply`], whose email is its whole
/// point. `context` names the operation in the log.
pub(super) async fn send(
    app: &(impl HasDb + HasMail + Sync),
    ticket: &db::Ticket,
    requester_emails: &[String],
    cc_emails: &[String],
    body: &str,
    context: &str,
) {
    let Some((instance, addresses)) =
        load_instance_and_addresses(app, &ticket.instance_id, context).await
    else {
        return;
    };
    let recipients =
        suppression::filter_recipients(app, requester_emails, cc_emails, context).await;
    if recipients.to.is_empty() && recipients.cc.is_empty() {
        info!(
            "{context}: every recipient of ticket {} is suppressed; no notification sent",
            ticket.id
        );
        return;
    }
    let built = match outbound::build_outbound(
        &instance,
        &addresses,
        ticket,
        &recipients.to,
        &recipients.cc,
        body,
        &outbound::Threading::default(),
    ) {
        Ok(b) => b,
        Err(e) => {
            warn!(
                "{context}: could not build notification for ticket {}: {e}",
                ticket.id
            );
            return;
        }
    };
    let message_id = match app
        .mail()
        .send_raw_tagged(
            &built.raw,
            &built.to,
            &built.cc,
            &crate::ticket_delivery::send_tags(&ticket.id),
        )
        .await
    {
        Ok(id) => id,
        Err(e) => {
            warn!(
                "{context}: failed to send notification for ticket {}: {e}",
                ticket.id
            );
            return;
        }
    };
    let msg = match app
        .db()
        .create_ticket_message(
            &ticket.id,
            db::TicketMessageKind::System,
            None,
            None,
            &built.to,
            &built.cc,
            Some(body),
            None,
            None,
            None,
        )
        .await
    {
        Ok(m) => m,
        Err(e) => {
            warn!(
                "{context}: notification sent for ticket {} but could not persist the system message: {e}",
                ticket.id
            );
            return;
        }
    };
    if let Err(e) = app
        .db()
        .update_ticket_message(
            &msg.id,
            db::TicketMessageUpdateShape::SetRfcMessageId {
                rfc_message_id: &message_id,
            },
        )
        .await
    {
        warn!(
            "{context}: could not stamp rfc_message_id on notification for ticket {}: {e}",
            ticket.id
        );
    }
}

/// An instance and its inbound addresses, without which no ticket mail can be
/// built. `None`, having logged why, if either can't be loaded.
async fn load_instance_and_addresses(
    app: &(impl HasDb + Sync),
    instance_id: &str,
    context: &str,
) -> Option<(db::Instance, Vec<db::InboundAddress>)> {
    let instance = match app.db().get_instances(&[instance_id]).await {
        Ok(rows) => one(rows),
        Err(e) => {
            warn!("{context}: could not load instance {instance_id}: {e}");
            return None;
        }
    };
    let Some(instance) = instance else {
        warn!("{context}: instance {instance_id} missing");
        return None;
    };
    match app
        .db()
        .list_inbound_addresses_by_instance(&instance.id)
        .await
    {
        Ok(addresses) => Some((instance, addresses)),
        Err(e) => {
            warn!("{context}: could not load inbound addresses for instance {instance_id}: {e}");
            None
        }
    }
}
