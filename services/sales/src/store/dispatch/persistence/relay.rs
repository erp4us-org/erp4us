//! Publication of majority-committed Sales dispatch commands.

use super::{Accepted, DB_LIMIT, DispatchStore};
use crate::store::dispatch::wire::ShipComplete;
use erp4us_messaging::{Envelope, JetStream};
use mongodb::{
    IndexModel,
    bson::{Document, doc},
    options::{Hint, IndexOptions, ReadConcern},
};
use tokio::time::timeout;
use uuid::Uuid;

const PENDING_INDEX: &str = "scoped_pending_dispatch_commands";

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    InvalidScope,
    Unavailable,
    InvalidCommand,
    NotAcknowledged,
}

#[derive(Debug, PartialEq, Eq)]
struct Published {
    sequence: u64,
    duplicate: bool,
    marked: bool,
}

struct Pending {
    command: Envelope<ShipComplete>,
    unchanged: Document,
}

impl Pending {
    fn read(mut row: Document, tenant: Uuid, organization: Uuid) -> Option<Self> {
        // This checks the full record, including byte-for-byte equality with
        // the canonical command for the saved intent and original writer.
        let saved = Accepted::read(&row)?;
        let line = saved.dispatch.intent.request.line;
        if !saved.command_pending
            || line.tenant_id != tenant
            || line.organization_id != organization
        {
            return None;
        }
        let command = serde_json::from_slice(&saved.command_body).ok()?;
        // Compare the saved intent and outbox, even if the Inventory result
        // commits a shipment between the read and the broker acknowledgement.
        row.remove("shipped");
        Some(Self {
            command,
            unchanged: row,
        })
    }
}

struct Relay<'a> {
    store: &'a DispatchStore,
    tenant: Uuid,
    organization: Uuid,
}

impl<'a> Relay<'a> {
    /// The caller supplies the configured scope.
    async fn open(
        store: &'a DispatchStore,
        tenant: Uuid,
        organization: Uuid,
    ) -> Result<Self, Failure> {
        if tenant.is_nil() || organization.is_nil() {
            return Err(Failure::InvalidScope);
        }
        let index = IndexModel::builder()
            .keys(doc! {"tenant_id": 1, "organization_id": 1, "_id": 1})
            .options(
                IndexOptions::builder()
                    .name(PENDING_INDEX.to_owned())
                    .partial_filter_expression(doc! {"outbox.pending": true})
                    .build(),
            )
            .build();
        timeout(DB_LIMIT, store.dispatches.create_index(index))
            .await
            .map_err(|_| Failure::Unavailable)?
            .map_err(|_| Failure::Unavailable)?;
        Ok(Self {
            store,
            tenant,
            organization,
        })
    }

    async fn next_pending(&self) -> Result<Option<Pending>, Failure> {
        let row = timeout(
            DB_LIMIT,
            self.store
                .dispatches
                .find_one(doc! {
                    "tenant_id": self.tenant.to_string(),
                    "organization_id": self.organization.to_string(),
                    "outbox.pending": true,
                })
                .sort(doc! {"_id": 1})
                .hint(Hint::Name(PENDING_INDEX.to_owned()))
                .read_concern(ReadConcern::majority())
                .max_time(DB_LIMIT),
        )
        .await
        .map_err(|_| Failure::Unavailable)?
        .map_err(|_| Failure::Unavailable)?;
        row.map(|row| {
            Pending::read(row, self.tenant, self.organization).ok_or(Failure::InvalidCommand)
        })
        .transpose()
    }

    /// Poll one row. Only the shared publisher's ACK from the declared command
    /// stream permits a marker update; a marker never establishes shipment.
    async fn publish_next(&self, broker: &JetStream) -> Result<Option<Published>, Failure> {
        let Some(pending) = self.next_pending().await? else {
            return Ok(None);
        };
        let ack = timeout(DB_LIMIT, broker.publish(&pending.command))
            .await
            .map_err(|_| Failure::NotAcknowledged)?
            .map_err(|_| Failure::NotAcknowledged)?;
        let update = timeout(
            DB_LIMIT,
            self.store
                .dispatches
                .update_one(pending.unchanged, doc! {"$set": {"outbox.pending": false}}),
        )
        .await
        .map_err(|_| Failure::Unavailable)?
        .map_err(|_| Failure::Unavailable)?;
        Ok(Some(Published {
            sequence: ack.sequence,
            duplicate: ack.duplicate,
            marked: update.modified_count == 1,
        }))
    }
}

#[cfg(feature = "preview-execution-proof")]
pub(in crate::store::dispatch) async fn run(
    store: &DispatchStore,
    organization: Uuid,
) -> std::io::Result<()> {
    use crate::preview;
    use std::{io, time::Duration};
    use tokio::time::sleep;

    let broker = preview::connect("sales_dispatch_relay").await?;
    let relay = Relay::open(store, preview::TENANT, organization)
        .await
        .map_err(|_| io::Error::other("Could not initialize Sales dispatch relay"))?;
    let idle = Duration::from_millis(300);
    let max_backoff = Duration::from_secs(5);
    let mut backoff = idle;
    loop {
        match relay.publish_next(&broker).await {
            Ok(Some(_)) => backoff = idle,
            Ok(None) => {
                backoff = idle;
                sleep(idle).await;
            }
            Err(stage) => {
                tracing::warn!(?stage, "Sales dispatch command pending; backing off");
                sleep(backoff).await;
                backoff = (backoff * 2).min(max_backoff);
            }
        }
    }
}

#[cfg(test)]
mod tests;
