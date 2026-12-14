use super::{Lot, Quantity, RECEIPTS, Reject, VERSION, field};
use crate::values::StockQuantity;
use crate::{
    material_plan::handoff::{DEADLINE, Handoff, MAX_PAYLOAD, SOURCE},
    netting::Item,
    preview::scoped,
};
use erp4us_identity::Scope;
use erp4us_messaging::{
    Actor, Contract, Delivery, Envelope, Error, JetStream, Kind, Layer, Route,
    Scope as SubjectScope, Version,
};
use mongodb::{
    Database, IndexModel,
    bson::{DateTime, Document, doc},
    options::{IndexOptions, ReadConcern, WriteConcern},
};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in super::super) struct Fact {
    receipt_id: Uuid,
    plan_id: Uuid,
    demand_id: Uuid,
    allocation_id: Uuid,
    purchase_order_id: Uuid,
    purchase_line_id: Uuid,
    sku: String,
    #[serde(deserialize_with = "super::super::required_revision")]
    revision: Option<String>,
    accepted_stock: Quantity,
    receipt_sequence: i32,
}

impl Contract for Fact {
    const ROUTE: Route<'static> = Route {
        layer: Layer::Business,
        domain: "inventory",
        kind: Kind::Event,
        resource: "purchase-receipt",
        action: "posted",
    };
    const SCHEMA_VERSION: &'static str = "2.0.0";
    const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
    const SCHEMA_SUPPORT: &'static str = "=2.0.0";
    const DELIVERY: Delivery = Delivery::JetStream("ERP4US_BUSINESS_EVENTS_V2");

    fn validate(&self) -> Result<(), Error> {
        let item = Item {
            sku: self.sku.clone(),
            revision: self.revision.clone(),
        };
        if !item.valid()
            || self.accepted_stock.positive_microunits().is_none()
            || self.receipt_sequence < 1
            || [
                self.receipt_id,
                self.plan_id,
                self.demand_id,
                self.allocation_id,
                self.purchase_order_id,
                self.purchase_line_id,
            ]
            .iter()
            .any(Uuid::is_nil)
        {
            return Err(Error::InvalidEnvelope("exact posted receipt"));
        }
        Ok(())
    }
}

impl From<&Lot> for Fact {
    fn from(lot: &Lot) -> Self {
        let source = &lot.binding.source;
        Self {
            receipt_id: lot.request.receipt,
            plan_id: lot.binding.plan,
            demand_id: source.demand_id,
            allocation_id: source.allocation_id,
            purchase_order_id: lot.binding.purchase_order,
            purchase_line_id: source.purchase_line_id,
            sku: source.sku.clone(),
            revision: source.revision.clone(),
            accepted_stock: lot.stock.clone(),
            receipt_sequence: lot.sequence,
        }
    }
}

pub(super) fn prepare(scope: Scope, lot: &Lot) -> mongodb::error::Result<Handoff> {
    let invalid = || mongodb::error::Error::custom(Reject::InvalidState);
    let event_id = Uuid::new_v4();
    let event = Envelope {
        message_id: event_id,
        message_type: Fact::ROUTE
            .subject(1, SubjectScope::Tenant(scope.tenant), 2)
            .map_err(|_| invalid())?,
        protocol_version: Version::new(1, 0, 0),
        schema_version: Version::new(2, 0, 0),
        service_version: Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| invalid())?,
        timestamp: OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(|_| invalid())?,
        source_service: SOURCE.into(),
        tenant_id: Some(scope.tenant),
        organization_id: Some(scope.organization),
        // The isolated receipt exercise uses a verified human receiver.
        actor: Some(Actor {
            id: lot.actor.to_string(),
            kind: "user".into(),
        }),
        correlation_id: event_id,
        causation_id: None,
        traceparent: None,
        tracestate: None,
        payload: Fact::from(lot),
    };
    event.validate().map_err(|_| invalid())?;
    let envelope = serde_json::to_string(&event)
        .ok()
        .filter(|json| json.len() <= MAX_PAYLOAD && event_id != lot.request.receipt)
        .ok_or_else(invalid)?;
    Ok(Handoff {
        event_id,
        envelope,
        pending: true,
    })
}

pub(super) async fn publish(
    db: &Database,
    broker: &JetStream,
    scope: Scope,
    receipt: Option<Uuid>,
    after_ack: impl FnOnce() -> Result<(), &'static str>,
) -> Result<bool, &'static str> {
    let mut filter = doc! {
        "_id.tenantId": scope.tenant.to_string(), "_id.organizationId": scope.organization.to_string(),
        "schemaVersion": VERSION, "exactOutbox.pending": true,
    };
    if let Some(receipt) = receipt {
        filter.insert("_id.receiptId", receipt.to_string());
    }
    let rows = db.collection::<Document>(RECEIPTS);
    let Some(row) = rows
        .find_one(filter)
        .sort(doc! {"exactOutbox.event_id": 1})
        .read_concern(ReadConcern::majority())
        .max_time(DEADLINE)
        .await
        .map_err(|_| "read")?
    else {
        return Ok(false);
    };
    let lot: Lot = field(&row, "lot").map_err(|_| "lot")?;
    let receipt = lot.request.receipt;
    let mut id = scoped(scope.tenant, scope.organization);
    id.insert("receiptId", receipt.to_string());
    let posted: super::Posted = field(&row, "posted").map_err(|_| "posted")?;
    let pending: Handoff = field(&row, "exactOutbox").map_err(|_| "outbox")?;
    if pending.envelope.len() > MAX_PAYLOAD {
        return Err("outbox payload limit");
    }
    let event: Envelope<Fact> = serde_json::from_str(&pending.envelope).map_err(|_| "decode")?;
    event.validate().map_err(|_| "envelope")?;
    if lot != posted.lot
        || row.get_document("_id") != Ok(&id)
        || event.message_id != pending.event_id
        || event.message_id == receipt
        || event.correlation_id != event.message_id
        || event.causation_id.is_some()
        || event.source_service != SOURCE
        || event.tenant_id != Some(scope.tenant)
        || event.organization_id != Some(scope.organization)
        || !event
            .actor
            .as_ref()
            .is_some_and(|actor| actor.id == lot.actor.to_string() && actor.kind == "user")
        || event.payload != Fact::from(&lot)
        || serde_json::to_string(&event).map_err(|_| "encode")? != pending.envelope
    {
        return Err("outbox binding");
    }
    timeout(DEADLINE, broker.publish(&event))
        .await
        .map_err(|_| "timeout")?
        .map_err(|_| "ack")?;
    after_ack()?;
    rows.update_one(
        doc! {
            "_id": id, "schemaVersion": VERSION, "exactOutbox.pending": true,
            "exactOutbox.event_id": pending.event_id.to_string(),
            "exactOutbox.envelope": &pending.envelope,
        },
        doc! {"$set": {"exactOutbox.pending": false, "exactOutbox.published_at": DateTime::now()}},
    )
    .write_concern(WriteConcern::majority())
    .await
    .map_err(|_| "mark")?;
    Ok(true)
}

pub(super) async fn initialize(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Document>(RECEIPTS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"_id.tenantId": 1, "_id.organizationId": 1, "exactOutbox.event_id": 1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"schemaVersion": VERSION, "exactOutbox.pending": true},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}
