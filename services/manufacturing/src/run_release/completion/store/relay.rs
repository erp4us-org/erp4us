//! Opt-in test-only publication of majority-committed Manufacturing actuals.

use super::{READ_LIMIT, Saved, Store, fact, read_with_event, run_key};
use erp4us_messaging::{Envelope, JetStream};
use mongodb::{
    IndexModel,
    bson::{DateTime, doc},
    options::{Hint, IndexOptions, ReadConcern},
};
use tokio::time::timeout;
use uuid::Uuid;

const PENDING_INDEX: &str = "scoped_pending_completion";

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    InvalidScope,
    Unavailable,
    InvalidFact,
    NotAcknowledged,
}

#[derive(Debug, PartialEq, Eq)]
struct Published {
    sequence: u64,
    duplicate: bool,
    marked: bool,
}

struct Relay<'a> {
    store: &'a Store,
    tenant: Uuid,
    organization: Uuid,
}

impl<'a> Relay<'a> {
    /// The caller supplies the fixture's configured scope, never an HTTP claim.
    async fn open(store: &'a Store, tenant: Uuid, organization: Uuid) -> Result<Self, Failure> {
        if tenant.is_nil() || organization.is_nil() {
            return Err(Failure::InvalidScope);
        }
        let index = IndexModel::builder()
            .keys(doc! {
                "_id.tenantId": 1, "_id.organizationId": 1,
                "recordedAt": 1, "commandKey.commandId": 1,
            })
            .options(
                IndexOptions::builder()
                    .name(PENDING_INDEX.to_owned())
                    .partial_filter_expression(doc! {"outbox.pending": true})
                    .build(),
            )
            .build();
        timeout(READ_LIMIT, async {
            store.completions.create_index(index).await
        })
        .await
        .map_err(|_| Failure::Unavailable)?
        .map_err(|_| Failure::Unavailable)?;
        Ok(Self {
            store,
            tenant,
            organization,
        })
    }

    async fn next_pending(&self) -> Result<Option<(Saved, Envelope<fact::Recorded>)>, Failure> {
        let row = timeout(READ_LIMIT, async {
            self.store
                .completions
                .find_one(doc! {
                    "_id.tenantId": self.tenant.to_string(),
                    "_id.organizationId": self.organization.to_string(),
                    "outbox.pending": true,
                })
                .sort(doc! {"recordedAt": 1, "commandKey.commandId": 1})
                .hint(Hint::Name(PENDING_INDEX.to_owned()))
                .read_concern(ReadConcern::majority())
                .max_time(READ_LIMIT)
                .await
        })
        .await
        .map_err(|_| Failure::Unavailable)?
        .map_err(|_| Failure::Unavailable)?;
        let Some(row) = row else { return Ok(None) };
        let (saved, event) = read_with_event(&row).ok_or(Failure::InvalidFact)?;
        let run = &saved.actuals.command.run;
        if run.tenant != self.tenant || run.organization != self.organization {
            return Err(Failure::InvalidFact);
        }
        Ok(Some((saved, event)))
    }

    /// One indexed pending row per call. Without an ACK this call cannot mark
    /// the row, though a concurrent relay may have received its own ACK.
    async fn publish_next(&self, jetstream: &JetStream) -> Result<Option<Published>, Failure> {
        let Some((saved, event)) = self.next_pending().await? else {
            return Ok(None);
        };
        let ack = timeout(READ_LIMIT, jetstream.publish(&event))
            .await
            .map_err(|_| Failure::NotAcknowledged)?
            .map_err(|_| Failure::NotAcknowledged)?;
        let update = timeout(READ_LIMIT, async {
            self.store
                .completions
                .update_one(
                    doc! {
                        "_id": run_key(&saved.actuals.command.run),
                        "outbox.pending": true, "outbox.messageId": event.message_id.to_string(),
                        "outbox.envelope": &saved.envelope,
                    },
                    doc! {"$set": {"outbox.pending": false, "outbox.publishedAt": DateTime::now()}},
                )
                .await
        })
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

#[cfg(test)]
mod tests;
