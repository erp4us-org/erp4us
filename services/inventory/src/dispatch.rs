//! Ship-complete intake and stock decision. The caller must already
//! authorize the publisher and supply Inventory's configured scope. Actor and
//! source in the envelope are evidence, not credentials.

use crate::netting::{Item, positive};
use crate::values::count_unit;
use erp4us_messaging::{Contract, Delivery, Envelope, Error, HeaderMap, Kind, Layer, Route, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const MAX_BODY_BYTES: usize = 7 * 1024;

pub(super) mod fact;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Organization {
    pub(super) tenant: Uuid,
    pub(super) organization: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SalesLine {
    pub(super) scope: Organization,
    pub(super) order: Uuid,
    pub(super) line: Uuid,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShipComplete {
    dispatch_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
    confirmation_event_id: Uuid,
    sku: String,
    product_revision: String,
    unit: String,
    pieces: String,
}

impl ShipComplete {
    fn item(&self) -> Item {
        Item {
            sku: self.sku.clone(),
            revision: Some(self.product_revision.clone()),
        }
    }

    fn quantity(&self) -> Option<i32> {
        positive(&self.pieces).filter(|&quantity| quantity <= 1000)
    }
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
            || self.dispatch_id == self.confirmation_event_id
            || self.unit != count_unit()
            || !self.item().valid()
            || self.quantity().is_none()
        {
            return Err(Error::InvalidEnvelope("Inventory ship-complete payload"));
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Attribution {
    pub(super) id: Uuid,
    kind: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Command {
    pub(super) sales: SalesLine,
    pub(super) message_id: Uuid,
    pub(super) dispatch_id: Uuid,
    pub(super) confirmation: Uuid,
    pub(super) item: Item,
    pub(super) pieces: i32,
    pub(super) actor: Attribution,
    // Compare normalized envelope content, excluding transport delivery IDs.
    pub(super) origin: Value,
}

pub(super) fn decode(
    allowed: Organization,
    subject: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Command, Error> {
    if allowed.organization.is_nil()
        || body.len() > MAX_BODY_BYTES
        || ShipComplete::ROUTE.subject(1, Scope::Tenant(allowed.tenant), 1)? != subject
    {
        return Err(invalid_command());
    }
    let event = Envelope::<ShipComplete>::decode(subject, headers, body)?;
    checked_command(allowed, event, body)
}

fn invalid_command() -> Error {
    Error::InvalidEnvelope("Sales ship-complete dispatch command")
}

/// Recover the normalized command saved by the owner transaction. The broker
/// header and publisher checks already happened on the delivery path.
pub(super) fn recover_command(allowed: Organization, origin: &str) -> Result<Command, Error> {
    if origin.len() > MAX_BODY_BYTES {
        return Err(invalid_command());
    }
    let event: Envelope<ShipComplete> = serde_json::from_str(origin).map_err(Error::Deserialize)?;
    event.validate()?;
    checked_command(allowed, event, origin.as_bytes())
}

fn checked_command(
    allowed: Organization,
    event: Envelope<ShipComplete>,
    body: &[u8],
) -> Result<Command, Error> {
    let payload = event.payload;
    if event.tenant_id != Some(allowed.tenant)
        || event.organization_id != Some(allowed.organization)
        || event.source_service != "erp4us.sales"
        || event.correlation_id != event.message_id
        || [payload.dispatch_id, payload.confirmation_event_id].contains(&event.message_id)
        || !OffsetDateTime::parse(&event.timestamp, &Rfc3339)
            .is_ok_and(|clock| clock.offset().is_utc())
    {
        return Err(invalid_command());
    }
    let origin: Value = serde_json::from_slice(body).map_err(Error::Deserialize)?;
    let actor = event.actor.ok_or_else(invalid_command)?;
    let actor_id = Uuid::try_parse(&actor.id)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == actor.id)
        .ok_or_else(invalid_command)?;
    // Typed transport decoding normalizes UUIDs and optional fields. Check the
    // closed wire shapes and canonical spelling without retaining headers.
    if [
        ("tenantId", allowed.tenant),
        ("organizationId", allowed.organization),
        ("messageId", event.message_id),
        ("correlationId", event.message_id),
    ]
    .into_iter()
    .any(|(name, id)| origin[name].as_str() != Some(id.to_string().as_str()))
        || origin.get("causationId").is_some()
        || ["traceparent", "tracestate"]
            .iter()
            .any(|field| origin.get(field).is_some_and(Value::is_null))
        || origin["actor"] != serde_json::to_value(&actor).map_err(Error::Serialize)?
        || origin["payload"] != serde_json::to_value(&payload).map_err(Error::Serialize)?
    {
        return Err(invalid_command());
    }

    Ok(Command {
        sales: SalesLine {
            scope: allowed,
            order: payload.order_id,
            line: payload.line_id,
        },
        message_id: event.message_id,
        dispatch_id: payload.dispatch_id,
        confirmation: payload.confirmation_event_id,
        item: payload.item(),
        pieces: payload.quantity().ok_or_else(invalid_command)?,
        actor: Attribution {
            id: actor_id,
            kind: actor.kind,
        },
        origin,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StockKey {
    pub(super) scope: Organization,
    pub(super) warehouse: Uuid,
    pub(super) item: Item,
}

pub(super) struct Reservation {
    pub(super) sales: SalesLine,
    pub(super) confirmation: Uuid,
    pub(super) stock: StockKey,
    pub(super) active: bool,
    pub(super) requested: i32,
    pub(super) held: i32,
    /// Inventory demand not held for this line, distinct from Sales fulfillment.
    pub(super) outstanding: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Quantities {
    pub(super) on_hand: i32,
    pub(super) available: i32,
    pub(super) other_holds: i32,
}

pub(super) struct Balance {
    pub(super) stock: StockKey,
    /// Requires verified on-hand and all holds on this exact stock key except
    /// the selected reservation's hold. Unknown evidence is not zero.
    pub(super) quantities: Option<Quantities>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reject {
    WrongReservation,
    WrongStock,
    IneligibleReservation,
    MissingHold,
    UnverifiedBalance,
    InvalidBalance,
    ShortBacking,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Posting<'a> {
    pub(super) command: &'a Command,
    pub(super) stock: &'a StockKey,
    pub(super) balance_after: Quantities,
    pub(super) held_after: i32,
    pub(super) ledger_delta: i32,
}

impl Command {
    /// Look up a committed replay first. For a new command, pass evidence from
    /// one Inventory transaction and guard the exact reservation and balance
    /// when applying this effect. The decision does not make a durable write.
    pub(super) fn decide<'a>(
        &'a self,
        reservation: &'a Reservation,
        balance: &Balance,
    ) -> Result<Posting<'a>, Reject> {
        if reservation.sales != self.sales || reservation.confirmation != self.confirmation {
            return Err(Reject::WrongReservation);
        }
        let stock = &reservation.stock;
        if stock.scope != self.sales.scope
            || stock.warehouse.is_nil()
            || stock.item != self.item
            || balance.stock != *stock
        {
            return Err(Reject::WrongStock);
        }
        if !reservation.active
            || reservation.requested != self.pieces
            || reservation.held < 0
            || reservation.outstanding < 0
            || reservation.held.checked_add(reservation.outstanding) != Some(reservation.requested)
        {
            return Err(Reject::IneligibleReservation);
        }
        if reservation.held != self.pieces {
            return Err(Reject::MissingHold);
        }

        let current = balance.quantities.ok_or(Reject::UnverifiedBalance)?;
        if current.on_hand < 0 || current.available < 0 || current.other_holds < 0 {
            return Err(Reject::InvalidBalance);
        }
        let required = current
            .available
            .checked_add(current.other_holds)
            .and_then(|remaining| remaining.checked_add(self.pieces))
            .ok_or(Reject::InvalidBalance)?;
        if current.on_hand < required {
            return Err(Reject::ShortBacking);
        }

        Ok(Posting {
            command: self,
            stock,
            balance_after: Quantities {
                on_hand: current.on_hand - self.pieces,
                ..current
            },
            held_after: 0,
            ledger_delta: -self.pieces,
        })
    }
}

#[cfg(test)]
mod tests;
