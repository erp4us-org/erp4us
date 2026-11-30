//! Test-only codec. A receiver must authorize the Inventory publisher before
//! decoding. Matching a result here does not commit a Sales state transition.

use super::SavedDispatch;
use crate::domain::{Unit, pieces, valid_product_revision, valid_sku};
use erp4us_messaging::{
    Actor, Contract, Delivery, Envelope, Error, HeaderMap, Kind, Layer, Route, Scope, Version,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
use uuid::Uuid;

const BODY_LIMIT: usize = 7 * 1024;

// Must come from verified actor context, independently of the request body.
#[derive(Clone, Copy)]
enum ActorKind {
    User,
    Service,
    Agent,
}

impl ActorKind {
    fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Service => "service",
            Self::Agent => "agent",
        }
    }
}

#[derive(Clone, Copy)]
struct Stamp {
    message_id: Uuid,
    requested_at: OffsetDateTime,
    actor_kind: ActorKind,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ShipComplete {
    dispatch_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
    confirmation_event_id: Uuid,
    sku: String,
    product_revision: String,
    unit: Unit,
    pieces: String,
}

impl Contract for ShipComplete {
    const ROUTE: Route<'static> = Route {
        layer: Layer::Business,
        domain: "inventory",
        kind: Kind::Command,
        resource: "dispatch",
        action: "ship-complete",
    };
    const SCHEMA_VERSION: &'static str = "1.0.0";
    const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
    const SCHEMA_SUPPORT: &'static str = "=1.0.0";
    const DELIVERY: Delivery = Delivery::JetStream("ERP4US_BUSINESS_COMMANDS_V1");

    fn validate(&self) -> Result<(), Error> {
        if [
            self.dispatch_id,
            self.order_id,
            self.line_id,
            self.confirmation_event_id,
        ]
        .iter()
        .any(Uuid::is_nil)
            || !valid_sku(&self.sku)
            || !valid_product_revision(&self.product_revision)
            || pieces(&self.pieces).is_none()
        {
            return Err(Error::InvalidEnvelope("ship-complete tuple"));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct StockPosted {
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
        if self.posting_id.is_nil() {
            return Err(Error::InvalidEnvelope("Inventory dispatch posting ID"));
        }
        self.dispatch.validate()
    }
}

struct PendingCommand {
    request_command_id: Uuid,
    command: Envelope<ShipComplete>,
    body: Vec<u8>,
}

impl PendingCommand {
    /// Prepare immutable outbox bytes from an owner-validated intent. The caller
    /// must save these bytes in the same commit as the new dispatch.
    fn prepare(saved: &SavedDispatch, stamp: Stamp) -> Result<Self, Error> {
        let invalid = || Error::InvalidEnvelope("Sales pending dispatch command");
        let intent = &saved.intent;
        let request = intent.request;
        let line = request.line;
        if request.actor.is_nil()
            || line.organization_id.is_nil()
            || [request.command_id, intent.confirmation_event_id].contains(&saved.id)
            || [saved.id, request.command_id, intent.confirmation_event_id]
                .contains(&stamp.message_id)
        {
            return Err(invalid());
        }
        let command = Envelope {
            message_id: stamp.message_id,
            message_type: ShipComplete::ROUTE.subject(1, Scope::Tenant(line.tenant_id), 1)?,
            protocol_version: Version::new(1, 0, 0),
            schema_version: Version::new(1, 0, 0),
            service_version: Version::parse(env!("CARGO_PKG_VERSION"))
                .map_err(|_| Error::InvalidContract)?,
            timestamp: stamp
                .requested_at
                .to_offset(UtcOffset::UTC)
                .format(&Rfc3339)
                .map_err(|_| invalid())?,
            source_service: "erp4us.sales".into(),
            tenant_id: Some(line.tenant_id),
            organization_id: Some(line.organization_id),
            actor: Some(Actor {
                id: request.actor.to_string(),
                kind: stamp.actor_kind.label().into(),
            }),
            correlation_id: stamp.message_id,
            causation_id: None,
            traceparent: None,
            tracestate: None,
            payload: ShipComplete {
                dispatch_id: saved.id,
                order_id: line.order_id,
                line_id: line.line_id,
                confirmation_event_id: intent.confirmation_event_id,
                sku: intent.sku.clone(),
                product_revision: intent.product_revision.clone(),
                unit: intent.unit,
                pieces: request.pieces.to_string(),
            },
        };
        command.validate()?;
        let body = serde_json::to_vec(&command).map_err(Error::Serialize)?;
        if body.len() > BODY_LIMIT {
            return Err(invalid());
        }
        Ok(Self {
            request_command_id: request.command_id,
            command,
            body,
        })
    }

    fn decode_result(
        &self,
        subject: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Envelope<StockPosted>, Error> {
        let invalid = || Error::InvalidEnvelope("Inventory result for pending Sales dispatch");
        if body.len() > BODY_LIMIT {
            return Err(invalid());
        }
        let event = Envelope::<StockPosted>::decode(subject, headers, body)?;
        let command = &self.command;
        let payload = &event.payload;
        let prior_ids = [
            command.message_id,
            command.payload.dispatch_id,
            command.payload.confirmation_event_id,
            self.request_command_id,
        ];
        if event.source_service != "erp4us.inventory"
            || payload.dispatch != command.payload
            || event.message_id == payload.posting_id
            || prior_ids.contains(&event.message_id)
            || prior_ids.contains(&payload.posting_id)
            || !OffsetDateTime::parse(&event.timestamp, &Rfc3339)
                .is_ok_and(|clock| clock.offset().is_utc())
        {
            return Err(invalid());
        }

        // Shared decoding checks the route and headers. Compare the original
        // UUID spellings and the closed actor/payload objects before accepting.
        let raw: Value = serde_json::from_slice(body).map_err(Error::Deserialize)?;
        let ids = [
            ("messageId", Some(event.message_id)),
            ("tenantId", command.tenant_id),
            ("organizationId", command.organization_id),
            ("correlationId", Some(command.correlation_id)),
            ("causationId", Some(command.message_id)),
        ];
        if ids.into_iter().any(|(field, id)| {
            id.is_none_or(|expected| raw[field].as_str() != Some(expected.to_string().as_str()))
        }) || raw["actor"] != serde_json::to_value(&command.actor).map_err(Error::Serialize)?
            || raw["payload"] != serde_json::to_value(payload).map_err(Error::Serialize)?
        {
            return Err(invalid());
        }
        Ok(event)
    }
}

mod tests;
