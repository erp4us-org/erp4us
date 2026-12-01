//! Sales-owned dispatch persistence. The caller must authorize the operation first.

use super::{
    Decision, LineKey, Reject, Request, SavedDispatch, ShipCompleteIntent, VerifiedShipComplete,
    wire::{ActorKind, PendingCommand, Stamp},
};
use crate::{
    domain::Unit,
    store::{SavedOrder, Store, scoped},
};
use erp4us_identity::Scope;
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{Binary, Document, doc, spec::BinarySubtype},
    options::{
        Acknowledgment, CollectionOptions, IndexOptions, ReadConcern, ReadPreference,
        SelectionCriteria, WriteConcern,
    },
};
use posting::Shipment;
use std::time::Duration;
use time::OffsetDateTime;
use tokio::time::timeout;
use uuid::Uuid;

const DISPATCHES: &str = "dispatches";
const DB_LIMIT: Duration = Duration::from_secs(3);
const SCHEMA_VERSION: i32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Accepted {
    pub(super) dispatch: SavedDispatch,
    pub(super) requested_at: String,
    command_body: Vec<u8>,
    command_pending: bool,
    shipped: Option<Shipment>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Created(Accepted),
    Replay(Accepted),
}

impl Accepted {
    fn new(dispatch: SavedDispatch, stamp: Stamp) -> Result<Self, Reject> {
        let command = PendingCommand::prepare(&dispatch, stamp).map_err(|_| Reject::Unavailable)?;
        Ok(Self {
            dispatch,
            requested_at: command.requested_at().to_owned(),
            command_body: command.into_body(),
            command_pending: true,
            shipped: None,
        })
    }

    pub(super) fn posting(&self) -> Option<(Uuid, &str)> {
        self.shipped.as_ref().map(Shipment::posting)
    }

    fn record(&self) -> Document {
        let intent = &self.dispatch.intent;
        let request = intent.request;
        let mut row = doc! {
            "_id": self.dispatch.id.to_string(),
            "schema_version": SCHEMA_VERSION,
            "tenant_id": request.line.tenant_id.to_string(),
            "organization_id": request.line.organization_id.to_string(),
            "order_id": request.line.order_id.to_string(),
            "line_id": request.line.line_id.to_string(),
            "actor_id": request.actor.to_string(),
            "command_id": request.command_id.to_string(),
            "expected_revision": i64::from(request.expected_revision),
            "pieces": request.pieces.to_string(),
            "confirmation_event_id": intent.confirmation_event_id.to_string(),
            "sku": &intent.sku,
            "product_revision": &intent.product_revision,
            "unit": "EA",
            "outbox": {
                "pending": self.command_pending,
                "body": Binary {
                    subtype: BinarySubtype::Generic,
                    bytes: self.command_body.clone(),
                },
            },
        };
        if let Some(shipped) = &self.shipped {
            row.insert("shipped", shipped.record());
        }
        row
    }

    fn read(row: &Document) -> Option<Self> {
        if row.get_i32("schema_version").ok()? != SCHEMA_VERSION
            || row.get_str("unit").ok()? != "EA"
        {
            return None;
        }
        let id = |field| Uuid::parse_str(row.get_str(field).ok()?).ok();
        let request = Request::new(
            Scope {
                tenant: id("tenant_id")?,
                organization: id("organization_id")?,
                actor: id("actor_id")?,
            },
            id("order_id")?,
            id("line_id")?,
            id("command_id")?,
            row.get_i64("expected_revision").ok()?.try_into().ok()?,
            row.get_str("pieces").ok()?,
        )
        .ok()?;
        let outbox = row.get_document("outbox").ok()?;
        let dispatch = SavedDispatch {
            id: id("_id")?,
            intent: ShipCompleteIntent {
                request,
                confirmation_event_id: id("confirmation_event_id")?,
                sku: row.get_str("sku").ok()?.into(),
                product_revision: row.get_str("product_revision").ok()?.into(),
                unit: Unit::Each,
            },
        };
        let command_body = outbox.get_binary_generic("body").ok()?;
        let command = PendingCommand::read_body(&dispatch, command_body).ok()?;
        let mut saved = Self {
            dispatch,
            requested_at: command.requested_at().to_owned(),
            command_body: command_body.clone(),
            command_pending: outbox.get_bool("pending").ok()?,
            shipped: None,
        };
        if row.contains_key("shipped") {
            saved.shipped = Some(Shipment::read(row.get_document("shipped").ok()?, &command)?);
        }
        // Reject inconsistent or unexpected fields instead of rebuilding evidence.
        (saved.record() == *row).then_some(saved)
    }
}

fn scope(request: Request) -> Scope {
    Scope {
        tenant: request.line.tenant_id,
        organization: request.line.organization_id,
        actor: request.actor,
    }
}

fn line_selector(line: LineKey) -> Document {
    doc! {
        "tenant_id": line.tenant_id.to_string(),
        "organization_id": line.organization_id.to_string(),
        "order_id": line.order_id.to_string(),
        "line_id": line.line_id.to_string(),
    }
}

fn command_selector(request: Request) -> Document {
    let mut filter = scoped(scope(request));
    filter.insert("command_id", request.command_id.to_string());
    filter
}

#[derive(Clone)]
pub(super) struct DispatchStore {
    db: Database,
    orders: Collection<SavedOrder>,
    dispatches: Collection<Document>,
}

impl DispatchStore {
    pub(super) async fn open(store: &Store) -> Result<Self, Reject> {
        let dispatches = store.db.collection_with_options(
            DISPATCHES,
            CollectionOptions::builder()
                .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
                .write_concern(
                    WriteConcern::builder()
                        .w(Acknowledgment::Majority)
                        .w_timeout(DB_LIMIT)
                        .build(),
                )
                .build(),
        );
        let unique = |keys| {
            IndexModel::builder()
                .keys(keys)
                .options(IndexOptions::builder().unique(true).build())
                .build()
        };
        timeout(
            DB_LIMIT,
            dispatches.create_indexes([
                unique(doc! { "tenant_id": 1, "organization_id": 1, "order_id": 1, "line_id": 1 }),
                unique(doc! { "tenant_id": 1, "organization_id": 1, "command_id": 1 }),
                posting::unique_result_key("shipped.message_id"),
                posting::unique_result_key("shipped.posting_id"),
            ]),
        )
        .await
        .map_err(|_| Reject::Unavailable)?
        .map_err(|_| Reject::Unavailable)?;
        Ok(Self {
            db: store.db.clone(),
            orders: store.orders.clone(),
            dispatches,
        })
    }

    async fn row(
        &self,
        filter: Document,
        session: &mut ClientSession,
    ) -> Result<Option<Accepted>, Reject> {
        self.dispatches
            .find_one(filter)
            .session(session)
            .max_time(DB_LIMIT)
            .await
            .map_err(|_| Reject::Unavailable)?
            .as_ref()
            .map(|row| Accepted::read(row).ok_or(Reject::Unavailable))
            .transpose()
    }

    async fn committed_row(&self, filter: Document) -> Result<Option<Accepted>, Reject> {
        timeout(
            DB_LIMIT,
            self.dispatches
                .find_one(filter)
                .read_concern(ReadConcern::majority())
                .max_time(DB_LIMIT),
        )
        .await
        .map_err(|_| Reject::Unavailable)?
        .map_err(|_| Reject::Unavailable)?
        .as_ref()
        .map(|row| Accepted::read(row).ok_or(Reject::Unavailable))
        .transpose()
    }

    pub(super) async fn by_line(&self, line: LineKey) -> Result<Option<Accepted>, Reject> {
        self.committed_row(line_selector(line)).await
    }

    async fn lookup(&self, request: Request) -> Result<Option<Accepted>, Reject> {
        timeout(DB_LIMIT, async {
            // Both uniqueness keys must see the same majority-committed view,
            // even when another request inserts between these reads.
            let mut session = self
                .db
                .client()
                .start_session()
                .snapshot(true)
                .await
                .map_err(|_| Reject::Unavailable)?;
            let by_line = self.row(line_selector(request.line), &mut session).await?;
            let by_command = self.row(command_selector(request), &mut session).await?;
            match request.recover(
                by_line.as_ref().map(|saved| &saved.dispatch),
                by_command.as_ref().map(|saved| &saved.dispatch),
            )? {
                Some(_) if by_line == by_command => Ok(by_line),
                Some(_) => Err(Reject::Unavailable),
                None => Ok(None),
            }
        })
        .await
        .map_err(|_| Reject::Unavailable)?
    }

    #[cfg(feature = "preview-execution-proof")]
    pub(super) async fn accept_confirmed(
        &self,
        request: Request,
        actor_kind: ActorKind,
    ) -> Result<Outcome, Reject> {
        self.accept_using(request, actor_kind, VerifiedShipComplete::from_confirmed)
            .await
    }

    #[cfg(test)]
    pub(super) async fn accept(
        &self,
        request: Request,
        terms: Option<VerifiedShipComplete>,
        actor_kind: ActorKind,
    ) -> Result<Outcome, Reject> {
        self.accept_using(request, actor_kind, |_| terms).await
    }

    async fn accept_using(
        &self,
        request: Request,
        actor_kind: ActorKind,
        verified_terms: impl FnOnce(&SavedOrder) -> Option<VerifiedShipComplete>,
    ) -> Result<Outcome, Reject> {
        if let Some(saved) = self.lookup(request).await? {
            return Ok(Outcome::Replay(saved));
        }
        let mut filter = scoped(scope(request));
        filter.insert("draft.id", request.line.order_id.to_string());
        // New intents use the Sales-owned immutable confirmation. A retry does
        // not depend on reloading its confirmation or terms.
        let order = timeout(
            DB_LIMIT,
            self.orders
                .find_one(filter)
                .read_concern(ReadConcern::majority())
                .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
                .max_time(DB_LIMIT),
        )
        .await
        .map_err(|_| Reject::Unavailable)?
        .map_err(|_| Reject::Unavailable)?;
        let terms = order.as_ref().and_then(verified_terms);
        let Decision::New(intent) = request.decide(order.as_ref(), terms, None, None)? else {
            return Err(Reject::Unavailable);
        };
        let candidate = Accepted::new(
            SavedDispatch {
                id: Uuid::new_v4(),
                intent,
            },
            Stamp {
                message_id: Uuid::new_v4(),
                requested_at: OffsetDateTime::now_utc(),
                actor_kind,
            },
        )?;
        self.insert(candidate).await
    }

    async fn insert(&self, candidate: Accepted) -> Result<Outcome, Reject> {
        let result = timeout(DB_LIMIT, self.dispatches.insert_one(candidate.record())).await;
        if matches!(result, Ok(Ok(_))) {
            return Ok(Outcome::Created(candidate));
        }
        // A duplicate, timeout or write-concern error does not establish whether
        // this write won. Reconcile once; do not issue another insert here.
        self.recover_insert(candidate.dispatch.intent.request).await
    }

    async fn recover_insert(&self, request: Request) -> Result<Outcome, Reject> {
        self.lookup(request)
            .await?
            .map(Outcome::Replay)
            .ok_or(Reject::Unavailable)
    }
}

pub(super) mod posting;
pub(super) mod relay;
#[cfg(test)]
mod tests;
