//! Deliver a committed receipt without changing its identity or owner bytes.

use super::{COMMIT_LIMIT, DB_LIMIT, Organization, RECEIPTS, Store, fact, majority_write, records};
use erp4us_messaging::{Envelope, JetStream};
use mongodb::bson::{DateTime, Document, doc};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Storage,
    InvalidFact,
    NotAcknowledged,
}

#[cfg(feature = "preview-receiving-proof")]
pub(crate) async fn relay_automation_receipts(
    warehouse: crate::preview::Warehouse,
) -> std::io::Result<()> {
    use crate::preview;
    use erp4us_messaging::{ConnectOptions, Connection};
    use mongodb::{IndexModel, options::IndexOptions};
    use std::{io, time::Duration};
    use tokio::time::sleep;

    let unavailable = || io::Error::other("Inventory Automation receipt relay unavailable");
    let store = Store::open(&preview::open().await?)
        .await
        .map_err(|_| unavailable())?;
    let destination = warehouse.stock_key(preview::AUTOMATION_COMPONENT, None);
    let pending = store.majority_read(RECEIPTS);
    timeout(
        DB_LIMIT,
        pending
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"destination": 1, "postedAt": 1, "_id": 1})
                    .options(
                        IndexOptions::builder()
                            .partial_filter_expression(
                                doc! {"state": "confirmed", "outbox.pending": true},
                            )
                            .build(),
                    )
                    .build(),
            )
            .into_future(),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;

    let connection = Connection::connect(
        &preview::required("NATS_URL")?,
        ConnectOptions::with_user_and_password(
            "inventory_automation_receipts".into(),
            preview::required("NATS_PASSWORD")?,
        )
        .custom_inbox_prefix("_INBOX.inventory-automation-receipts")
        .connection_timeout(COMMIT_LIMIT),
    )
    .await
    .map_err(|_| unavailable())?;
    let jetstream = connection.jetstream(COMMIT_LIMIT);
    let scope = Organization {
        tenant: warehouse.tenant,
        organization: warehouse.organization,
    };
    loop {
        let next = timeout(
            DB_LIMIT,
            pending
                .find_one(doc! {
                    "destination": &destination,
                    "state": "confirmed", "outbox.pending": true,
                })
                .sort(doc! {"postedAt": 1, "_id": 1})
                .max_time(DB_LIMIT)
                .into_future(),
        )
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
        let Some(row) = next else {
            sleep(Duration::from_millis(250)).await;
            continue;
        };
        let key = row.get_document("_id").map_err(|_| unavailable())?;
        let receipt = Uuid::try_parse(key.get_str("receiptId").map_err(|_| unavailable())?)
            .map_err(|_| unavailable())?;
        if *key != records::receipt_ref(scope, receipt) {
            return Err(unavailable());
        }
        store
            .publish_pending_receipt(scope, receipt, &jetstream, Some(&destination))
            .await
            .map_err(|_| unavailable())?;
    }
}

pub(super) fn decode(
    scope: Organization,
    receipt: Uuid,
    row: &Document,
) -> Result<Envelope<fact::Posted>, Failure> {
    let invalid = |_| Failure::InvalidFact;
    let actor = row.get_str("actorId").map_err(invalid)?;
    let actor = Uuid::try_parse(actor).map_err(|_| Failure::InvalidFact)?;
    let intent =
        records::read_intent(scope, actor, receipt, row).map_err(|_| Failure::InvalidFact)?;
    let saved = intent.confirmed.ok_or(Failure::InvalidFact)?;
    let outbox = row.get_document("outbox").map_err(invalid)?;
    if outbox.get_bool("pending") != Ok(true) {
        return Err(Failure::InvalidFact);
    }
    let body = outbox.get_str("envelope").map_err(invalid)?;
    if body.len() > 7 * 1024 {
        return Err(Failure::InvalidFact);
    }
    let event: Envelope<fact::Posted> =
        serde_json::from_str(body).map_err(|_| Failure::InvalidFact)?;
    event.validate().map_err(|_| Failure::InvalidFact)?;
    if event.source_service != fact::SOURCE
        || event.message_id != saved.message_id
        || event.correlation_id != saved.message_id
        || event.causation_id.is_some()
        || event.timestamp != fact::timestamp(&saved).map_err(|_| Failure::InvalidFact)?
        || event.tenant_id != Some(scope.tenant)
        || event.organization_id != Some(scope.organization)
        || !event
            .actor
            .as_ref()
            .is_some_and(|recorded| recorded.id == actor.to_string())
        || event.payload != fact::Posted::from_receipt(&saved)
        || serde_json::to_string(&event).map_err(|_| Failure::InvalidFact)? != body
    {
        return Err(Failure::InvalidFact);
    }
    Ok(event)
}

impl Store {
    /// The caller supplies a fixture's pre-authorized scope; a receipt ID is not
    /// authority. Only a broker-acknowledged event advances this outbox cursor.
    pub(super) async fn publish_pending_receipt(
        &self,
        scope: Organization,
        receipt: Uuid,
        jetstream: &JetStream,
        destination: Option<&Document>,
    ) -> Result<Option<(u64, bool)>, Failure> {
        let identity = records::receipt_ref(scope, receipt);
        let pending = self.majority_read(RECEIPTS);
        let mut filter = doc! {"_id": &identity, "state": "confirmed", "outbox.pending": true};
        if let Some(destination) = destination {
            filter.insert("destination", destination);
        }
        let row = timeout(
            DB_LIMIT,
            pending.find_one(filter).max_time(DB_LIMIT).into_future(),
        )
        .await
        .map_err(|_| Failure::Storage)?
        .map_err(|_| Failure::Storage)?;
        let Some(row) = row else { return Ok(None) };
        let event = decode(scope, receipt, &row)?;
        let ack = timeout(COMMIT_LIMIT, jetstream.publish(&event))
            .await
            .map_err(|_| Failure::NotAcknowledged)?
            .map_err(|_| Failure::NotAcknowledged)?;
        timeout(
            DB_LIMIT,
            self.db
                .collection::<Document>(RECEIPTS)
                .update_one(
                    doc! {
                        "_id": identity, "state": "confirmed", "outbox.pending": true,
                        "outbox.messageId": event.message_id.to_string(),
                    },
                    doc! {"$set": {"outbox.pending": false, "outbox.publishedAt": DateTime::now()}},
                )
                .write_concern(majority_write())
                .into_future(),
        )
        .await
        .map_err(|_| Failure::Storage)?
        .map_err(|_| Failure::Storage)?;
        Ok(Some((ack.sequence, ack.duplicate)))
    }
}
