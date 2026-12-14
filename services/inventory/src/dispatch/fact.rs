//! Dispatch result construction. The caller saves the bytes atomically with
//! the checked posting; nothing publishes them from this boundary.

use super::{Command, MAX_BODY_BYTES, Posting, ShipComplete};
use crate::values::count_unit;
use erp4us_messaging::{
    Actor, Contract, Delivery, Envelope, Error, Kind, Layer, Route, Scope, Version,
};
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(crate) struct Stamp {
    pub(crate) message: Uuid,
    pub(crate) posting: Uuid,
    pub(crate) at: DateTime,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StockPosted {
    posting_id: Uuid,
    #[serde(flatten)]
    dispatch: ShipComplete,
}

impl Contract for StockPosted {
    const ROUTE: Route<'static> = Route {
        layer: Layer::Business,
        domain: "inventory",
        kind: Kind::Event,
        resource: "dispatch",
        action: "stock-posted",
    };
    const SCHEMA_VERSION: &'static str = "1.0.0";
    const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
    const SCHEMA_SUPPORT: &'static str = "=1.0.0";
    const DELIVERY: Delivery = Delivery::JetStream("ERP4US_BUSINESS_EVENTS_V1");

    fn validate(&self) -> Result<(), Error> {
        if self.posting_id.is_nil()
            || [
                self.dispatch.dispatch_id,
                self.dispatch.confirmation_event_id,
            ]
            .contains(&self.posting_id)
        {
            return Err(invalid());
        }
        self.dispatch.validate()
    }
}

fn invalid() -> Error {
    Error::InvalidEnvelope("Inventory dispatch posting result")
}

pub(crate) fn encode(posting: &Posting<'_>, stamp: Stamp) -> Result<String, Error> {
    let version = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| Error::InvalidContract)?;
    let result = event(posting.command, stamp, version)?;
    let body = serde_json::to_string(&result).map_err(Error::Serialize)?;
    if body.len() > MAX_BODY_BYTES {
        return Err(invalid());
    }
    Ok(body)
}

pub(crate) fn recover(
    command: &Command,
    stamp: Stamp,
    body: &str,
) -> Result<Envelope<StockPosted>, Error> {
    if body.len() > MAX_BODY_BYTES {
        return Err(invalid());
    }
    let saved: Envelope<StockPosted> = serde_json::from_str(body).map_err(Error::Deserialize)?;
    let expected = event(command, stamp, saved.service_version)?;
    if serde_json::to_vec(&expected).map_err(Error::Serialize)? != body.as_bytes() {
        return Err(invalid());
    }
    Ok(expected)
}

fn event(
    command: &Command,
    stamp: Stamp,
    service_version: Version,
) -> Result<Envelope<StockPosted>, Error> {
    let sales = command.sales;
    if [stamp.message, stamp.posting].contains(&command.message_id)
        || [stamp.posting, command.dispatch_id, command.confirmation].contains(&stamp.message)
    {
        return Err(invalid());
    }
    let clock = OffsetDateTime::from_unix_timestamp_nanos(
        i128::from(stamp.at.timestamp_millis()) * 1_000_000,
    )
    .map_err(|_| invalid())?;
    let result = Envelope {
        message_id: stamp.message,
        message_type: StockPosted::ROUTE.subject(1, Scope::Tenant(sales.scope.tenant), 1)?,
        protocol_version: Version::new(1, 0, 0),
        schema_version: Version::new(1, 0, 0),
        service_version,
        timestamp: clock.format(&Rfc3339).map_err(|_| invalid())?,
        source_service: "erp4us.inventory".into(),
        tenant_id: Some(sales.scope.tenant),
        organization_id: Some(sales.scope.organization),
        actor: Some(Actor {
            id: command.actor.id.to_string(),
            kind: command.actor.kind.clone(),
        }),
        correlation_id: command.message_id,
        causation_id: Some(command.message_id),
        traceparent: None,
        tracestate: None,
        payload: StockPosted {
            posting_id: stamp.posting,
            dispatch: ShipComplete {
                dispatch_id: command.dispatch_id,
                order_id: sales.order,
                line_id: sales.line,
                confirmation_event_id: command.confirmation,
                sku: command.item.sku.clone(),
                product_revision: command.item.revision.clone().ok_or_else(invalid)?,
                unit: count_unit().into(),
                pieces: command.pieces.to_string(),
            },
        },
    };
    result.validate()?;
    Ok(result)
}
