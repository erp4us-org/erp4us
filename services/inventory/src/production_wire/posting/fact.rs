//! Wire proof for Inventory's result. Encode only a validated posting effect,
//! to be persisted with that effect and published only after commit.

use super::{Destination, Posting};
use crate::values::count_unit;
use crate::{
    netting::{Item, positive},
    production_wire::MAX_BODY_BYTES,
};
use erp4us_messaging::{
    Actor, Contract, Delivery, Envelope, Error, Kind, Layer, Route, Scope, Version,
};
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const SOURCE: &str = "erp4us.inventory";

#[derive(Clone, Copy)]
pub(crate) struct Stamp {
    pub(crate) message: Uuid,
    pub(crate) posting: Uuid,
    pub(crate) at: DateTime,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Allocation {
    ParentRun { sku: String, revision: String },
    SalesLine {},
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StockPosted {
    posting_id: Uuid,
    completion_id: Uuid,
    run_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
    plan_id: Uuid,
    sku: String,
    revision: String,
    unit: String,
    output_pieces: String,
    allocation: Allocation,
}

fn invalid() -> Error {
    Error::InvalidEnvelope("Inventory production posting result")
}

impl Contract for StockPosted {
    const ROUTE: Route<'static> = Route {
        layer: Layer::Business,
        domain: "inventory",
        kind: Kind::Event,
        resource: "production-run",
        action: "stock-posted",
    };
    const SCHEMA_VERSION: &'static str = "1.0.0";
    const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
    const SCHEMA_SUPPORT: &'static str = "=1.0.0";
    const DELIVERY: Delivery = Delivery::JetStream("ERP4US_BUSINESS_EVENTS_V1");

    fn validate(&self) -> Result<(), Error> {
        let output = Item {
            sku: self.sku.clone(),
            revision: Some(self.revision.clone()),
        };
        if [
            self.posting_id,
            self.completion_id,
            self.run_id,
            self.order_id,
            self.line_id,
            self.plan_id,
        ]
        .iter()
        .any(Uuid::is_nil)
            || !output.valid()
            || self.unit != count_unit()
            || positive(&self.output_pieces).is_none()
        {
            return Err(invalid());
        }
        if let Allocation::ParentRun { sku, revision } = &self.allocation {
            let parent = Item {
                sku: sku.clone(),
                revision: Some(revision.clone()),
            };
            if parent == output || !parent.valid() {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

fn timestamp(at: DateTime) -> Result<String, Error> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(at.timestamp_millis()) * 1_000_000)
        .ok()
        .and_then(|clock| clock.format(&Rfc3339).ok())
        .ok_or_else(invalid)
}

fn envelope(posting: &Posting<'_, '_>, stamp: Stamp) -> Result<Envelope<StockPosted>, Error> {
    let run = posting.run;
    let cause = run.completion;
    let source = &cause.payload;
    let tenant = cause.tenant_id.ok_or_else(invalid)?;
    let actor = cause.actor.as_ref().ok_or_else(invalid)?;
    let distinct = [
        stamp.message,
        stamp.posting,
        cause.message_id,
        source.completion_id,
        source.run_id,
    ];
    for (i, id) in distinct.iter().enumerate() {
        if id.is_nil() || distinct[..i].contains(id) {
            return Err(invalid());
        }
    }
    let allocation = match &run.destination {
        Destination::ParentRun { item, .. } => Allocation::ParentRun {
            sku: item.sku.clone(),
            revision: item.revision.clone().ok_or_else(invalid)?,
        },
        Destination::SalesLine => Allocation::SalesLine {},
    };
    let event = Envelope {
        message_id: stamp.message,
        message_type: StockPosted::ROUTE.subject(1, Scope::Tenant(tenant), 1)?,
        protocol_version: Version::new(1, 0, 0),
        schema_version: Version::new(1, 0, 0),
        service_version: Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| invalid())?,
        timestamp: timestamp(stamp.at)?,
        source_service: SOURCE.into(),
        tenant_id: Some(tenant),
        organization_id: Some(cause.organization_id.ok_or_else(invalid)?),
        actor: Some(Actor {
            id: actor.id.clone(),
            kind: actor.kind.clone(),
        }),
        correlation_id: cause.correlation_id,
        causation_id: Some(cause.message_id),
        traceparent: None,
        tracestate: None,
        payload: StockPosted {
            posting_id: stamp.posting,
            completion_id: source.completion_id,
            run_id: source.run_id,
            order_id: source.order_id,
            line_id: source.line_id,
            plan_id: source.plan_id,
            sku: run.output.sku.clone(),
            revision: run.output.revision.clone().ok_or_else(invalid)?,
            unit: count_unit().into(),
            output_pieces: run.output_pieces.to_string(),
            allocation,
        },
    };
    event.validate()?;
    Ok(event)
}

pub(crate) fn encode(posting: &Posting<'_, '_>, stamp: Stamp) -> Result<String, Error> {
    serde_json::to_string(&envelope(posting, stamp)?)
        .ok()
        .filter(|body| body.len() <= MAX_BODY_BYTES)
        .ok_or_else(invalid)
}

#[cfg(test)]
mod tests;
