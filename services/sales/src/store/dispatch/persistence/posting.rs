use super::{Accepted, DB_LIMIT, DispatchStore};
use crate::store::dispatch::wire::{PendingCommand, StockPosted};
use erp4us_messaging::{Envelope, HeaderMap};
use mongodb::{
    IndexModel,
    bson::{Binary, Document, doc, spec::BinarySubtype},
    options::{IndexOptions, ReadConcern},
};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Shipment {
    message_id: Uuid,
    posting_id: Uuid,
    posted_at: String,
    body: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(super) struct PostingScope {
    pub(super) tenant: Uuid,
    pub(super) organization: Uuid,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ResultOutcome {
    Shipped,
    Replay,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ResultReject {
    InvalidResult,
    DispatchNotFound,
    Conflict,
    Unavailable,
}

impl Shipment {
    fn new(event: Envelope<StockPosted>, body: &[u8]) -> Self {
        Self {
            message_id: event.message_id,
            posting_id: event.payload.posting_id,
            posted_at: event.timestamp,
            body: body.to_vec(),
        }
    }

    pub(super) fn record(&self) -> Document {
        doc! {
            "message_id": self.message_id.to_string(),
            "posting_id": self.posting_id.to_string(),
            "posted_at": &self.posted_at,
            "body": Binary { subtype: BinarySubtype::Generic, bytes: self.body.clone() },
        }
    }

    pub(super) fn read(row: &Document, command: &PendingCommand) -> Option<Self> {
        let body = row.get_binary_generic("body").ok()?;
        let event = StockPosted::read_body(body).ok()?;
        command.match_result(&event, body).ok()?;
        Some(Self::new(event, body))
    }

    fn replay(&self, other: &Self) -> Result<ResultOutcome, ResultReject> {
        if self == other {
            Ok(ResultOutcome::Replay)
        } else {
            Err(ResultReject::Conflict)
        }
    }
}

pub(super) fn unique_result_key(field: &str) -> IndexModel {
    IndexModel::builder()
        .keys(doc! { "tenant_id": 1, "organization_id": 1, field: 1 })
        .options(
            IndexOptions::builder()
                .unique(true)
                .partial_filter_expression(doc! { field: { "$type": "string" } })
                .build(),
        )
        .build()
}

impl PostingScope {
    fn selector(self) -> Document {
        doc! {
            "tenant_id": self.tenant.to_string(),
            "organization_id": self.organization.to_string(),
        }
    }
}

impl DispatchStore {
    /// The caller has already authorized the Inventory publisher for `allowed`.
    /// The event's actor is attribution from the dispatch command.
    pub(super) async fn apply_result(
        &self,
        allowed: PostingScope,
        subject: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<ResultOutcome, ResultReject> {
        let event =
            StockPosted::decode(subject, headers, body).map_err(|_| ResultReject::InvalidResult)?;
        if event.tenant_id != Some(allowed.tenant)
            || event.organization_id != Some(allowed.organization)
        {
            return Err(ResultReject::InvalidResult);
        }
        let dispatch_id = event.payload.dispatch.dispatch_id.to_string();
        let mut selector = allowed.selector();
        selector.insert("_id", &dispatch_id);
        let saved = self
            .result_dispatch(selector.clone())
            .await?
            .ok_or(ResultReject::DispatchNotFound)?;
        let command = PendingCommand::read_body(&saved.dispatch, &saved.command_body)
            .map_err(|_| ResultReject::Unavailable)?;
        command
            .match_result(&event, body)
            .map_err(|_| ResultReject::InvalidResult)?;
        let shipment = Shipment::new(event, body);
        if let Some(committed) = saved.shipped {
            return committed.replay(&shipment);
        }

        // One compare-and-set commits shipment and both inbox identities. The
        // command bytes and its broker-acknowledgment marker stay untouched.
        // The relay may advance that marker independently of result delivery.
        let mut pending = saved.record();
        pending.remove("outbox");
        pending.insert(
            "outbox.body",
            Binary {
                subtype: BinarySubtype::Generic,
                bytes: saved.command_body,
            },
        );
        pending.insert("shipped", doc! { "$exists": false });
        let write = timeout(
            DB_LIMIT,
            self.dispatches
                .update_one(pending, doc! { "$set": { "shipped": shipment.record() } }),
        )
        .await;
        if matches!(write, Ok(Ok(result)) if result.modified_count == 1) {
            return Ok(ResultOutcome::Shipped);
        }

        // A competing write or uncertain acknowledgement may have committed.
        // Only majority-visible evidence can prove replay or a key conflict.
        if let Some(committed) = self
            .result_dispatch(selector)
            .await?
            .and_then(|row| row.shipped)
        {
            return committed.replay(&shipment);
        }
        let mut duplicate = allowed.selector();
        duplicate.extend(doc! {
            "_id": { "$ne": dispatch_id },
            "$or": [
                { "shipped.message_id": shipment.message_id.to_string() },
                { "shipped.posting_id": shipment.posting_id.to_string() },
            ],
        });
        if self.result_dispatch(duplicate).await?.is_some() {
            Err(ResultReject::Conflict)
        } else {
            Err(ResultReject::Unavailable)
        }
    }

    async fn result_dispatch(&self, filter: Document) -> Result<Option<Accepted>, ResultReject> {
        timeout(
            DB_LIMIT,
            self.dispatches
                .find_one(filter)
                .read_concern(ReadConcern::majority())
                .max_time(DB_LIMIT),
        )
        .await
        .map_err(|_| ResultReject::Unavailable)?
        .map_err(|_| ResultReject::Unavailable)?
        .as_ref()
        .map(|row| Accepted::read(row).ok_or(ResultReject::Unavailable))
        .transpose()
    }
}
