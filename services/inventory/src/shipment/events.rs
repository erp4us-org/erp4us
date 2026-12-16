//! The shipment event Inventory publishes and one step of its relay.
use super::{MAX_LINES, MAX_PIECES, MAX_SERIAL_NUMBERS, Serial, serial_number};
use crate::values::counted;
use erp4us_messaging::{
    Actor, Contract, Delivery, Envelope, Error, JetStream, Kind, Layer, Route, Scope, Version,
};
use erp4us_values::Quantity;
use mongodb::Database;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::timeout;
use uuid::Uuid;

const STREAM: &str = "ERP4US_BUSINESS_EVENTS_V1";
const SOURCE: &str = "erp4us.inventory";

fn valid_item(sku: &str, revision: Option<&str>) -> bool {
    erp4us_article_code::is_valid(sku)
        && revision.is_none_or(|revision| {
            (1..=32).contains(&revision.len())
                && revision
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

fn valid_number(number: &str) -> bool {
    number.len() == 11
        && number.starts_with("DN-")
        && number[3..].bytes().all(|b| b.is_ascii_digit())
}

/// One shipped line: this shipment's quantity and the line's running total.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShippedLine {
    pub line_id: Uuid,
    pub sku: String,
    pub product_revision: Option<String>,
    pub quantity: Quantity,
    pub shipped_total: Quantity,
    /// One per unit of a serial-numbered article (schema 1.1.0); absent otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub serials: Vec<Serial>,
}

/// `inventory.event.shipment.recorded.v1`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShipmentRecorded {
    pub shipment_id: Uuid,
    pub delivery_note_number: String,
    pub sales_order_id: Uuid,
    pub shipped_at: String,
    pub lines: Vec<ShippedLine>,
}

impl Contract for ShipmentRecorded {
    const ROUTE: Route<'static> = Route {
        layer: Layer::Business,
        domain: "inventory",
        kind: Kind::Event,
        resource: "shipment",
        action: "recorded",
    };
    const SCHEMA_VERSION: &'static str = "1.1.0";
    const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
    // Events recorded before serial numbers stay publishable.
    const SCHEMA_SUPPORT: &'static str = ">=1.0.0, <1.2.0";
    const DELIVERY: Delivery = Delivery::JetStream(STREAM);

    fn validate(&self) -> Result<(), Error> {
        let lines = &self.lines;
        let serials = lines
            .iter()
            .flat_map(|line| &line.serials)
            .map(|serial| &serial.serial_number);
        let distinct = serials
            .clone()
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let valid = !self.shipment_id.is_nil()
            && distinct == serials.clone().count()
            && distinct <= MAX_SERIAL_NUMBERS
            && serials
                .clone()
                .all(|serial| serial_number(serial).as_ref() == Some(serial))
            && !self.sales_order_id.is_nil()
            && valid_number(&self.delivery_note_number)
            && OffsetDateTime::parse(&self.shipped_at, &Rfc3339).is_ok()
            && (1..=MAX_LINES).contains(&lines.len())
            && lines.iter().enumerate().all(|(index, line)| {
                let quantity = counted(&line.quantity, MAX_PIECES);
                let total = counted(&line.shipped_total, MAX_PIECES);
                !line.line_id.is_nil()
                    && lines[..index]
                        .iter()
                        .all(|other| other.line_id != line.line_id)
                    && valid_item(&line.sku, line.product_revision.as_deref())
                    && quantity.zip(total).is_some_and(|(q, t)| q <= t)
                    && (line.serials.is_empty()
                        || quantity.and_then(|q| usize::try_from(q).ok())
                            == Some(line.serials.len()))
            });
        if valid {
            Ok(())
        } else {
            Err(Error::InvalidEnvelope("shipment recorded"))
        }
    }
}

/// The shipment event of a shipment by the verified actor; it starts a correlation.
pub(super) fn recorded(
    scope: erp4us_identity::Scope,
    payload: ShipmentRecorded,
) -> Result<Envelope<ShipmentRecorded>, Error> {
    let message_id = Uuid::new_v4();
    let schema =
        Version::parse(ShipmentRecorded::SCHEMA_VERSION).map_err(|_| Error::InvalidContract)?;
    let event = Envelope {
        message_id,
        message_type: ShipmentRecorded::ROUTE.subject(
            1,
            Scope::Tenant(scope.tenant),
            schema.major,
        )?,
        protocol_version: Version::new(1, 0, 0),
        schema_version: schema,
        service_version: Version::parse(env!("CARGO_PKG_VERSION"))
            .map_err(|_| Error::InvalidContract)?,
        timestamp: OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(|_| Error::InvalidEnvelope("timestamp"))?,
        source_service: SOURCE.into(),
        tenant_id: Some(scope.tenant),
        organization_id: Some(scope.organization),
        actor: Some(Actor {
            id: scope.actor.to_string(),
            kind: "user".into(),
        }),
        correlation_id: message_id,
        causation_id: None,
        traceparent: None,
        tracestate: None,
        payload,
    };
    event.validate()?;
    Ok(event)
}

/// Publishes the oldest pending shipment event of the tenant. Returns whether one was sent.
pub(crate) async fn relay_next(
    db: &Database,
    jetstream: &JetStream,
    publish_timeout: Duration,
) -> Result<bool, &'static str> {
    let Some(shipment) = super::next_event(db).await.map_err(|_| "read")? else {
        return Ok(false);
    };
    let event: Envelope<ShipmentRecorded> =
        serde_json::from_str(&shipment.envelope_json).map_err(|_| "decode")?;
    event.validate().map_err(|_| "invalid")?;
    if event.message_id != shipment.message_id
        || event.tenant_id != Some(shipment.key.tenant_id)
        || event.organization_id != Some(shipment.key.organization_id)
        || event.payload.shipment_id != shipment.key.shipment_id
        || event.payload.sales_order_id != shipment.sales_order_id
    {
        return Err("identity");
    }
    timeout(publish_timeout, jetstream.publish(&event))
        .await
        .map_err(|_| "timeout")?
        .map_err(|_| "publish")?;
    super::mark_sent(db, &shipment).await.map_err(|_| "mark")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quantity(value: &str) -> Quantity {
        serde_json::from_value(serde_json::json!({"value": value, "unit": "EA"})).unwrap()
    }

    #[test]
    fn the_shipment_event_is_a_tenant_fact_of_the_shipping_actor() {
        let scope = erp4us_identity::Scope {
            tenant: Uuid::from_u128(1),
            organization: Uuid::from_u128(2),
            actor: Uuid::from_u128(9),
        };
        let payload = ShipmentRecorded {
            shipment_id: Uuid::from_u128(4),
            delivery_note_number: "DN-00000001".into(),
            sales_order_id: Uuid::from_u128(5),
            shipped_at: "2026-12-15T10:00:00Z".into(),
            lines: vec![ShippedLine {
                line_id: Uuid::from_u128(6),
                sku: "NM-1000".into(),
                product_revision: Some("A".into()),
                quantity: quantity("2"),
                shipped_total: quantity("3"),
                serials: Vec::new(),
            }],
        };
        let event = recorded(scope, payload.clone()).unwrap();
        assert_eq!(
            event.message_type,
            "v1.business.00000000-0000-0000-0000-000000000001.inventory.event.shipment.recorded.v1"
        );
        assert_eq!(event.correlation_id, event.message_id);
        let mut over = payload.clone();
        over.lines[0].quantity = quantity("4");
        assert!(recorded(scope, over).is_err());
        let mut number = payload.clone();
        number.delivery_note_number = "SO-00000001".into();
        assert!(recorded(scope, number).is_err());
        let mut twice = payload.clone();
        twice.lines.push(twice.lines[0].clone());
        assert!(recorded(scope, twice).is_err());
        let mut numbered = payload;
        numbered.lines[0].serials = Serial::all(&["M-1".into(), "M-2".into()]);
        assert!(recorded(scope, numbered.clone()).is_ok());
        numbered.lines[0].serials.pop();
        assert!(recorded(scope, numbered).is_err());
    }

    #[test]
    fn the_published_example_is_valid() {
        let event: Envelope<ShipmentRecorded> = serde_json::from_str(include_str!(
            "../../../../contracts/examples/nats/inventory-shipment-recorded-v1.json"
        ))
        .unwrap();
        event.validate().unwrap();
        assert_eq!(event.payload.lines[0].shipped_total, quantity("2"));
    }
}
