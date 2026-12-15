//! Events of purchase orders raised for Sales orders.
//!
//! Procurement publishes `purchase-order.issued.v1` (the issued order with its lines, so that
//! Inventory expects the goods) and `purchase-order.cancelled.v1` (the remainder will not
//! come). Each event is appended to the order's outbox in the same write as the change; the
//! relay publishes them in order with the persisted message ID and marks one sent only after
//! the broker acknowledged it. Inventory's `purchase-receipt.recorded.v1` reports what was
//! received per line as a running total, so applying it again or late changes nothing.
use super::{
    Pieces,
    store::{self, Failure, Line, Received},
};
use crate::{Scope, configured_scope, drafts, required, terms_store::WriteGuard};
use erp4us_messaging::{
    AckKind, Actor, ConnectOptions, Connection, Contract, Delivery, Envelope, Error, JetStream,
    Kind, Layer, Route, Scope as Subject, Version, consumer,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::{io, time::Duration};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

pub(crate) const STREAM: &str = "ERP4US_BUSINESS_EVENTS_V1";
const SOURCE: &str = "erp4us.procurement";
const INVENTORY: &str = "erp4us.inventory";
const DURABLE: &str = "procurement-purchase-receipts-v1";
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(5);
const ACK_WAIT: Duration = Duration::from_secs(30);
const RETRY: [u64; 4] = [1, 2, 4, 8];
const APPLY_TIMEOUT: Duration = Duration::from_secs(8);
/// A Sales order has at most 50 lines, so its purchase orders have at most 50 parts.
const MAX_LINES: usize = 50;

fn valid_sku(sku: &str) -> bool {
    erp4us_article_code::is_valid(sku)
}

fn valid_revision(revision: Option<&str>) -> bool {
    revision.is_none_or(|revision| {
        (1..=32).contains(&revision.len())
            && revision
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

fn valid_date(date: &str) -> bool {
    date.parse::<jiff::civil::Date>()
        .is_ok_and(|parsed| parsed.to_string() == date)
}

fn unique<T: PartialEq>(ids: impl Iterator<Item = T> + Clone) -> bool {
    ids.clone()
        .enumerate()
        .all(|(index, id)| ids.clone().take(index).all(|other| other != id))
}

/// One line of an issued purchase order: what Inventory expects to receive.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct IssuedLine {
    #[serde(with = "uuid::serde::hyphenated")]
    pub line_id: Uuid,
    pub sku: String,
    pub product_revision: Option<String>,
    pub quantity: Pieces,
}

impl From<&Line> for IssuedLine {
    fn from(line: &Line) -> Self {
        Self {
            line_id: line.line_id,
            sku: line.line.part.sku.clone(),
            product_revision: line.line.part.product_revision.clone(),
            quantity: line.line.quantity,
        }
    }
}

/// `procurement.event.purchase-order.issued.v1`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PurchaseOrderIssued {
    #[serde(with = "uuid::serde::hyphenated")]
    pub purchase_order_id: Uuid,
    pub purchase_order_number: String,
    pub revision: i32,
    #[serde(with = "uuid::serde::hyphenated")]
    pub sales_order_id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    pub supplier_id: Uuid,
    pub expected_date: String,
    pub lines: Vec<IssuedLine>,
}

/// `procurement.event.purchase-order.cancelled.v1`: what is not received yet will not come.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PurchaseOrderCancelled {
    #[serde(with = "uuid::serde::hyphenated")]
    pub purchase_order_id: Uuid,
    pub purchase_order_number: String,
    pub revision: i32,
    pub reason: String,
}

fn valid_number(number: &str) -> bool {
    (1..=32).contains(&number.len())
        && number
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

macro_rules! contract {
    ($name:ty, $domain:literal, $resource:literal, $action:literal, |$payload:ident| $valid:expr) => {
        impl Contract for $name {
            const ROUTE: Route<'static> = Route {
                layer: Layer::Business,
                domain: $domain,
                kind: Kind::Event,
                resource: $resource,
                action: $action,
            };
            const SCHEMA_VERSION: &'static str = "1.0.0";
            const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
            const SCHEMA_SUPPORT: &'static str = "=1.0.0";
            const DELIVERY: Delivery = Delivery::JetStream(STREAM);

            fn validate(&self) -> Result<(), Error> {
                let $payload = self;
                if $valid {
                    Ok(())
                } else {
                    Err(Error::InvalidEnvelope(concat!($resource, " ", $action)))
                }
            }
        }
    };
}

contract!(
    PurchaseOrderIssued,
    "procurement",
    "purchase-order",
    "issued",
    |event| {
        !event.purchase_order_id.is_nil()
            && !event.sales_order_id.is_nil()
            && !event.supplier_id.is_nil()
            && valid_number(&event.purchase_order_number)
            && event.revision >= 2
            && valid_date(&event.expected_date)
            && (1..=MAX_LINES).contains(&event.lines.len())
            && unique(event.lines.iter().map(|line| line.line_id))
            && event.lines.iter().all(|line| {
                !line.line_id.is_nil()
                    && valid_sku(&line.sku)
                    && valid_revision(line.product_revision.as_deref())
                    && line.quantity.0 > 0
            })
    }
);

contract!(
    PurchaseOrderCancelled,
    "procurement",
    "purchase-order",
    "cancelled",
    |event| {
        !event.purchase_order_id.is_nil()
            && valid_number(&event.purchase_order_number)
            && event.revision >= 3
            && event.reason.trim() == event.reason
            && (1..=500).contains(&event.reason.chars().count())
            && !event.reason.chars().any(char::is_control)
    }
);

/// A new tenant-scoped Procurement event by the verified actor; it starts a correlation.
fn envelope<T: Contract>(scope: Scope, actor: Uuid, payload: T) -> Result<Envelope<T>, Error> {
    let message_id = Uuid::new_v4();
    let schema = Version::parse(T::SCHEMA_VERSION).map_err(|_| Error::InvalidContract)?;
    let event = Envelope {
        message_id,
        message_type: T::ROUTE.subject(1, Subject::Tenant(scope.tenant_id), schema.major)?,
        protocol_version: Version::new(1, 0, 0),
        schema_version: schema,
        service_version: Version::parse(env!("CARGO_PKG_VERSION"))
            .map_err(|_| Error::InvalidContract)?,
        timestamp: jiff::Timestamp::now().to_string(),
        source_service: SOURCE.into(),
        tenant_id: Some(scope.tenant_id),
        organization_id: Some(scope.organization_id),
        actor: Some(Actor {
            id: actor.to_string(),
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

pub(crate) fn issued(
    scope: Scope,
    actor: Uuid,
    payload: PurchaseOrderIssued,
) -> Result<Envelope<PurchaseOrderIssued>, Error> {
    envelope(scope, actor, payload)
}

pub(crate) fn cancelled(
    scope: Scope,
    actor: Uuid,
    payload: PurchaseOrderCancelled,
) -> Result<Envelope<PurchaseOrderCancelled>, Error> {
    envelope(scope, actor, payload)
}

/// A stored outbox envelope.
enum Outgoing {
    Issued(Envelope<PurchaseOrderIssued>),
    Cancelled(Envelope<PurchaseOrderCancelled>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageType {
    message_type: String,
}

fn decode<T: Contract>(json: &str) -> Result<Envelope<T>, Error> {
    let event: Envelope<T> = serde_json::from_str(json).map_err(Error::Deserialize)?;
    event.validate()?;
    Ok(event)
}

impl Outgoing {
    fn decode(json: &str) -> Result<Self, Error> {
        let probe: MessageType = serde_json::from_str(json).map_err(Error::Deserialize)?;
        let subject: erp4us_messaging::Subject = probe.message_type.parse()?;
        match (
            subject.resource.as_str(),
            subject.action.as_str(),
            subject.schema_major,
        ) {
            ("purchase-order", "issued", 1) => decode(json).map(Self::Issued),
            ("purchase-order", "cancelled", 1) => decode(json).map(Self::Cancelled),
            _ => Err(Error::InvalidEnvelope("procurement purchase order event")),
        }
    }

    /// Message ID, tenant, organization and purchase order of the event.
    fn identity(&self) -> (Uuid, Option<Uuid>, Option<Uuid>, Uuid) {
        match self {
            Self::Issued(event) => (
                event.message_id,
                event.tenant_id,
                event.organization_id,
                event.payload.purchase_order_id,
            ),
            Self::Cancelled(event) => (
                event.message_id,
                event.tenant_id,
                event.organization_id,
                event.payload.purchase_order_id,
            ),
        }
    }

    async fn publish(&self, jetstream: &JetStream) -> Result<(), Error> {
        match self {
            Self::Issued(event) => jetstream.publish(event).await.map(drop),
            Self::Cancelled(event) => jetstream.publish(event).await.map(drop),
        }
    }
}

fn outgoing(pending: &store::Pending) -> Result<Outgoing, Error> {
    let event = pending
        .next()
        .ok_or(Error::InvalidEnvelope("procurement outbox"))?;
    let outgoing = Outgoing::decode(&event.envelope_json)?;
    if outgoing.identity()
        != (
            event.message_id,
            Some(pending.tenant_id),
            Some(pending.organization_id),
            pending.purchase_order_id,
        )
    {
        return Err(Error::InvalidEnvelope("procurement outbox identity"));
    }
    Ok(outgoing)
}

async fn connect(user: &str, inbox: &str, retry: bool) -> io::Result<Connection> {
    let mut options =
        ConnectOptions::with_user_and_password(user.into(), required("NATS_PASSWORD")?)
            .custom_inbox_prefix(inbox)
            .connection_timeout(Duration::from_secs(3));
    if retry {
        options = options.retry_on_initial_connect();
    }
    Connection::connect(&required("NATS_URL")?, options)
        .await
        .map_err(|_| io::Error::other("Procurement broker operation unavailable"))
}

async fn open_store() -> io::Result<(drafts::Store, store::Store)> {
    let drafts = drafts::Store::open().await?;
    let orders = store::Store::open(drafts.database()).await?;
    Ok((drafts, orders))
}

/// Publishes the order purchase outbox of the configured tenant.
pub(crate) async fn relay() -> io::Result<()> {
    #[derive(Debug)]
    enum Stage {
        Read,
        Invalid,
        Timeout,
        Publish,
        Mark,
    }

    let scope = configured_scope().map_err(io::Error::other)?;
    let (_drafts, orders) = open_store().await?;
    let broker = connect("procurement_relay", "_INBOX.procurement-relay", true).await?;
    let jetstream = broker.jetstream(PUBLISH_TIMEOUT);
    let idle = Duration::from_millis(300);
    let mut backoff = idle;
    loop {
        let result: Result<bool, Stage> = async {
            let Some(pending) = orders
                .next_event(scope.tenant_id)
                .await
                .map_err(|_| Stage::Read)?
            else {
                return Ok(false);
            };
            let event = outgoing(&pending).map_err(|_| Stage::Invalid)?;
            timeout(PUBLISH_TIMEOUT, event.publish(&jetstream))
                .await
                .map_err(|_| Stage::Timeout)?
                .map_err(|_| Stage::Publish)?;
            orders.mark_sent(&pending).await.map_err(|_| Stage::Mark)?;
            Ok(true)
        }
        .await;
        match result {
            Ok(true) => backoff = idle,
            Ok(false) => {
                backoff = idle;
                sleep(idle).await;
            }
            Err(stage) => {
                tracing::warn!(?stage, "Procurement outbox pending; backing off");
                sleep(backoff).await;
                backoff = (backoff * 2).min(PUBLISH_TIMEOUT);
            }
        }
    }
}

/// One line of an Inventory receipt: this receipt's quantity and the running total.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReceivedLine {
    #[serde(with = "uuid::serde::hyphenated")]
    pub line_id: Uuid,
    pub sku: String,
    pub product_revision: Option<String>,
    pub quantity: Pieces,
    pub received_total: Pieces,
}

/// `inventory.event.purchase-receipt.recorded.v1` as Procurement reads it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PurchaseReceiptRecorded {
    #[serde(with = "uuid::serde::hyphenated")]
    pub receipt_id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    pub purchase_order_id: Uuid,
    pub lines: Vec<ReceivedLine>,
}

contract!(
    PurchaseReceiptRecorded,
    "inventory",
    "purchase-receipt",
    "recorded",
    |event| {
        !event.receipt_id.is_nil()
            && !event.purchase_order_id.is_nil()
            && (1..=MAX_LINES).contains(&event.lines.len())
            && unique(event.lines.iter().map(|line| line.line_id))
            && event.lines.iter().all(|line| {
                !line.line_id.is_nil()
                    && valid_sku(&line.sku)
                    && valid_revision(line.product_revision.as_deref())
                    && line.quantity.0 > 0
                    && line.quantity <= line.received_total
            })
    }
);

fn receipt_subject(scope: Scope) -> Result<String, Error> {
    PurchaseReceiptRecorded::ROUTE.subject(1, Subject::Tenant(scope.tenant_id), 1)
}

fn durable_config(filter: String) -> consumer::pull::Config {
    consumer::pull::Config {
        durable_name: Some(DURABLE.into()),
        filter_subject: filter,
        deliver_policy: consumer::DeliverPolicy::All,
        ack_policy: consumer::AckPolicy::Explicit,
        ack_wait: ACK_WAIT,
        max_ack_pending: 1,
        max_deliver: -1,
        ..Default::default()
    }
}

/// Creates the durable that reads Inventory's receipts of the configured tenant.
pub(crate) async fn provision(scope: Scope) -> io::Result<()> {
    let filter = receipt_subject(scope).map_err(|_| io::Error::other("Invalid receipt subject"))?;
    let broker = connect("provisioner", "_INBOX.procurement-receipts", false).await?;
    let jetstream = broker.jetstream(Duration::from_secs(5));
    let stream = jetstream
        .operations()
        .get_stream_no_info(STREAM)
        .await
        .map_err(|_| io::Error::other("Procurement broker operation unavailable"))?;
    let durable: consumer::PullConsumer = stream
        .get_or_create_consumer(DURABLE, durable_config(filter.clone()))
        .await
        .map_err(|_| io::Error::other("Procurement broker operation unavailable"))?;
    let actual = &durable.cached_info().config;
    if actual.filter_subject != filter
        || actual.ack_policy != consumer::AckPolicy::Explicit
        || actual.max_ack_pending != 1
        || actual.ack_wait != ACK_WAIT
    {
        return Err(io::Error::other(
            "Procurement receipt durable policy does not match configuration",
        ));
    }
    Ok(())
}

/// The receipt, if it is a valid Inventory fact for this scope.
fn permitted(
    scope: Scope,
    subject: &str,
    headers: &erp4us_messaging::HeaderMap,
    body: &[u8],
) -> Option<PurchaseReceiptRecorded> {
    let event: Envelope<PurchaseReceiptRecorded> = Envelope::decode(subject, headers, body).ok()?;
    (event.source_service == INVENTORY
        && event.tenant_id == Some(scope.tenant_id)
        && event.organization_id == Some(scope.organization_id)
        && event
            .actor
            .as_ref()
            .is_some_and(|actor| Uuid::parse_str(&actor.id).is_ok_and(|id| !id.is_nil())))
    .then_some(event.payload)
}

/// What to do with one delivery.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Ack,
    Retry(Duration),
    Quarantine(&'static str),
}

fn action(delivered: i64, result: Result<Received, Failure>) -> Action {
    match result {
        Ok(_) => Action::Ack,
        Err(Failure::NotFound) => Action::Quarantine("unknown-purchase-order"),
        Err(Failure::Conflict | Failure::Invalid) => Action::Quarantine("conflicting-receipt"),
        Err(Failure::Unavailable) => usize::try_from(delivered.saturating_sub(1))
            .ok()
            .and_then(|index| RETRY.get(index))
            .map_or(Action::Quarantine("retry-exhausted"), |delay| {
                Action::Retry(Duration::from_secs(*delay))
            }),
    }
}

fn unavailable<E>(_: E) -> io::Error {
    io::Error::other("Procurement broker operation unavailable")
}

/// Records Inventory's receipts on the purchase orders of the configured scope.
pub(crate) async fn consume_receipts() -> io::Result<()> {
    let scope = configured_scope().map_err(io::Error::other)?;
    let (drafts, orders) = open_store().await?;
    let guard = WriteGuard::open(drafts.database()).await?;
    let broker = connect(
        "procurement_inventory",
        "_INBOX.procurement-receipts",
        false,
    )
    .await?;
    let jetstream = broker.jetstream(Duration::from_secs(5));
    let stream = jetstream
        .operations()
        .get_stream_no_info(STREAM)
        .await
        .map_err(unavailable)?;
    let durable: consumer::PullConsumer =
        stream.get_consumer(DURABLE).await.map_err(unavailable)?;
    let mut messages = durable
        .stream()
        .max_messages_per_batch(1)
        .messages()
        .await
        .map_err(unavailable)?;
    while let Some(message) = messages.next().await {
        let message = message.map_err(unavailable)?;
        let info = message.info().map_err(unavailable)?;
        let receipt = message.headers.as_ref().and_then(|headers| {
            permitted(scope, message.subject.as_str(), headers, &message.payload)
        });
        let action = match receipt {
            None => Action::Quarantine("invalid-or-forbidden-envelope"),
            Some(receipt) => action(
                info.delivered,
                orders
                    .record_receipt(
                        &guard,
                        scope,
                        receipt.purchase_order_id,
                        receipt.lines,
                        Instant::now() + APPLY_TIMEOUT,
                    )
                    .await,
            ),
        };
        let ack = match action {
            Action::Ack => AckKind::Ack,
            Action::Retry(delay) => AckKind::Nak(Some(delay)),
            Action::Quarantine(reason) => {
                match drafts
                    .quarantine(STREAM, info.stream_sequence, info.delivered, reason)
                    .await
                {
                    Ok(()) => {
                        tracing::warn!(reason, "Procurement quarantined an Inventory receipt");
                        AckKind::Term
                    }
                    Err(_) => AckKind::Nak(Some(Duration::from_secs(10))),
                }
            }
        };
        message.ack_with(ack).await.map_err(unavailable)?;
    }
    Err(io::Error::other(
        "Procurement receipt consumer stream ended",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope {
            tenant_id: Uuid::from_u128(1),
            organization_id: Uuid::from_u128(2),
        }
    }

    fn issued_payload() -> PurchaseOrderIssued {
        PurchaseOrderIssued {
            purchase_order_id: Uuid::from_u128(3),
            purchase_order_number: "PO-00000042".into(),
            revision: 2,
            sales_order_id: Uuid::from_u128(4),
            supplier_id: Uuid::from_u128(5),
            expected_date: "2027-01-03".into(),
            lines: vec![IssuedLine {
                line_id: Uuid::from_u128(6),
                sku: "MB-GUIDE".into(),
                product_revision: Some("A".into()),
                quantity: Pieces(5),
            }],
        }
    }

    #[test]
    fn issued_and_cancelled_events_round_trip_through_the_outbox() {
        let event = issued(scope(), Uuid::from_u128(9), issued_payload()).unwrap();
        assert_eq!(
            event.message_type,
            "v1.business.00000000-0000-0000-0000-000000000001.procurement.event.purchase-order.issued.v1"
        );
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(
            json["payload"]["lines"][0]["quantity"],
            serde_json::json!({"value": "5", "unit": "EA"})
        );
        assert!(matches!(
            Outgoing::decode(&json.to_string()).unwrap(),
            Outgoing::Issued(_)
        ));
        let cancel = cancelled(
            scope(),
            Uuid::from_u128(9),
            PurchaseOrderCancelled {
                purchase_order_id: Uuid::from_u128(3),
                purchase_order_number: "PO-00000042".into(),
                revision: 3,
                reason: "Supplier cannot deliver".into(),
            },
        )
        .unwrap();
        let decoded = Outgoing::decode(&serde_json::to_string(&cancel).unwrap()).unwrap();
        assert_eq!(
            decoded.identity(),
            (
                cancel.message_id,
                Some(Uuid::from_u128(1)),
                Some(Uuid::from_u128(2)),
                Uuid::from_u128(3)
            )
        );
    }

    #[test]
    fn the_published_examples_are_what_both_sides_read() {
        let issued = include_str!(
            "../../../../contracts/examples/nats/procurement-purchase-order-issued-v1.json"
        );
        let cancelled = include_str!(
            "../../../../contracts/examples/nats/procurement-purchase-order-cancelled-v1.json"
        );
        assert!(matches!(Outgoing::decode(issued), Ok(Outgoing::Issued(_))));
        assert!(matches!(
            Outgoing::decode(cancelled),
            Ok(Outgoing::Cancelled(_))
        ));
        let recorded = include_str!(
            "../../../../contracts/examples/nats/inventory-purchase-receipt-recorded-v1.json"
        );
        let receipt = decode::<PurchaseReceiptRecorded>(recorded).unwrap();
        assert_eq!(receipt.payload.lines[0].received_total, Pieces(1));
    }

    #[test]
    fn issued_events_outside_the_rules_are_rejected() {
        let mut no_lines = issued_payload();
        no_lines.lines.clear();
        let mut empty_line = issued_payload();
        empty_line.lines[0].quantity = Pieces(0);
        let mut twice = issued_payload();
        twice.lines.push(twice.lines[0].clone());
        let mut bad_date = issued_payload();
        bad_date.expected_date = "2027-02-30".into();
        let mut draft = issued_payload();
        draft.revision = 1;
        for payload in [no_lines, empty_line, twice, bad_date, draft] {
            assert!(issued(scope(), Uuid::from_u128(9), payload).is_err());
        }
    }

    #[test]
    fn receipts_go_back_to_inventory_only_for_unavailable_storage() {
        assert_eq!(action(1, Ok(Received::Applied)), Action::Ack);
        assert_eq!(action(3, Ok(Received::Unchanged)), Action::Ack);
        assert_eq!(
            action(1, Err(Failure::Unavailable)),
            Action::Retry(Duration::from_secs(1))
        );
        assert_eq!(
            action(5, Err(Failure::Unavailable)),
            Action::Quarantine("retry-exhausted")
        );
        assert_eq!(
            action(1, Err(Failure::NotFound)),
            Action::Quarantine("unknown-purchase-order")
        );
        assert_eq!(
            action(1, Err(Failure::Conflict)),
            Action::Quarantine("conflicting-receipt")
        );
    }

    #[test]
    fn a_receipt_line_never_exceeds_its_running_total() {
        let receipt = |quantity, total| PurchaseReceiptRecorded {
            receipt_id: Uuid::from_u128(7),
            purchase_order_id: Uuid::from_u128(3),
            lines: vec![ReceivedLine {
                line_id: Uuid::from_u128(6),
                sku: "MB-GUIDE".into(),
                product_revision: Some("A".into()),
                quantity: Pieces(quantity),
                received_total: Pieces(total),
            }],
        };
        assert!(receipt(2, 5).validate().is_ok());
        assert!(receipt(3, 2).validate().is_err());
        assert!(receipt(0, 2).validate().is_err());
    }
}
