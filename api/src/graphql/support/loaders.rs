//! DataLoader keys of a support instance — see `graphql::dataloader`.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::anyhow;
use async_graphql::ID;
use async_graphql::dataloader::Loader;

use crate::app::{App, HasDb};
use crate::db;
use crate::db::prelude::*;
use crate::graphql::dataloader::DatabaseLoader;

/// `TicketMessage.deliveries` — every message in a thread reads the same
/// ticket's `message_delivery` rows, so they're loaded once per ticket.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TicketDeliveriesKey(pub ID);

/// Every `message_delivery` row (delivery and engagement) of each requested ticket (one
/// `ticket_id-index` query per ticket — in practice one per request, since a
/// thread view shows one ticket). A ticket with none maps to an empty list.
impl<A: App + HasDb + Send + Sync + 'static> Loader<TicketDeliveriesKey> for DatabaseLoader<A> {
    type Value = Vec<db::MessageDeliveryRow>;
    type Error = Arc<anyhow::Error>;

    async fn load(
        &self,
        keys: &[TicketDeliveriesKey],
    ) -> std::result::Result<
        HashMap<TicketDeliveriesKey, Vec<db::MessageDeliveryRow>>,
        Arc<anyhow::Error>,
    > {
        let mut map = HashMap::new();
        for key in keys {
            let rows = self
                .app
                .db()
                .list_message_deliveries(key.0.as_str())
                .await
                .map_err(|e| Arc::new(anyhow!("DB error: {:?}", e)))?;
            map.insert(key.clone(), rows);
        }
        Ok(map)
    }
}
