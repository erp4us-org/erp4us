use super::*;
use serde_json::json;

const EXAMPLE: &str =
    include_str!("../../../../contracts/examples/nats/inventory-dispatch-ship-complete-v1.json");
const OTHER: Uuid = Uuid::from_u128(100);

struct Example {
    allowed: Organization,
    subject: String,
    headers: HeaderMap,
    body: Value,
}

impl Example {
    fn read() -> Self {
        let mut record: Value = serde_json::from_str(EXAMPLE).unwrap();
        let mut headers = HeaderMap::new();
        for (name, value) in record["headers"].as_object().unwrap() {
            headers.insert(name.as_str(), value.as_str().unwrap());
        }
        let body = record["envelope"].take();
        Self {
            allowed: Organization {
                tenant: body["tenantId"].as_str().unwrap().parse().unwrap(),
                organization: body["organizationId"].as_str().unwrap().parse().unwrap(),
            },
            subject: record["subject"].as_str().unwrap().into(),
            headers,
            body,
        }
    }

    fn replace_metadata(&mut self, field: &str, header: &str, value: &str) {
        self.body[field] = json!(value);
        self.headers.insert(header, value);
    }

    fn decode(&self) -> Result<Command, Error> {
        decode(
            self.allowed,
            &self.subject,
            &self.headers,
            &serde_json::to_vec(&self.body).unwrap(),
        )
    }
}

#[test]
fn decodes_the_published_command_and_normalizes_transport_replay() {
    let mut example = Example::read();
    let first = example.decode().unwrap();
    assert_eq!(first.sales.scope, example.allowed);
    assert_eq!(first.item.sku, "NM-1000");
    assert_eq!(first.item.revision.as_deref(), Some("A"));
    assert_eq!(first.pieces, 10);
    assert_eq!(first.actor.kind, "user");
    assert_eq!(first.actor.id.to_string(), example.body["actor"]["id"]);
    assert_eq!(
        first.dispatch_id.to_string(),
        example.body["payload"]["dispatchId"]
    );
    assert_eq!(first.origin, example.body);
    example.headers.insert(
        "Nats-Msg-Id",
        format!("replay-52-{}", first.message_id).as_str(),
    );
    let replay = decode(
        example.allowed,
        &example.subject,
        &example.headers,
        &serde_json::to_vec_pretty(&example.body).unwrap(),
    )
    .unwrap();
    assert_eq!(replay, first);

    example.body["actor"]["kind"] = json!("service");
    let changed = example.decode().unwrap();
    assert_eq!(changed.message_id, first.message_id);
    assert_eq!(changed.dispatch_id, first.dispatch_id);
    assert_ne!(changed, first);
}

#[test]
fn checked_dispatch_encodes_the_exact_inventory_result_without_stock_internals() {
    use fact::{Stamp, StockPosted, encode};
    use mongodb::bson::DateTime;

    let command = Example::read().decode().unwrap();
    let (reservation, balance) = stock(&command);
    let posting = command.decide(&reservation, &balance).unwrap();
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../contracts/examples/nats/inventory-dispatch-stock-posted-v1.json"
    ))
    .unwrap();
    let body = &sample["envelope"];
    let at = OffsetDateTime::parse(body["timestamp"].as_str().unwrap(), &Rfc3339).unwrap();
    let stamp = Stamp {
        message: body["messageId"].as_str().unwrap().parse().unwrap(),
        posting: body["payload"]["postingId"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
        at: DateTime::from_millis(at.unix_timestamp() * 1000),
    };
    let encoded = encode(&posting, stamp).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), *body);
    assert_eq!(encode(&posting, stamp).unwrap(), encoded);
    let mut headers = HeaderMap::new();
    for (key, value) in sample["headers"].as_object().unwrap() {
        headers.insert(key.as_str(), value.as_str().unwrap());
    }
    let decoded = Envelope::<StockPosted>::decode(
        sample["subject"].as_str().unwrap(),
        &headers,
        encoded.as_bytes(),
    )
    .unwrap();
    assert_eq!(decoded.causation_id, Some(command.message_id));
    for invalid in [
        Stamp {
            message: command.message_id,
            ..stamp
        },
        Stamp {
            posting: command.dispatch_id,
            ..stamp
        },
        Stamp {
            posting: stamp.message,
            ..stamp
        },
    ] {
        assert!(encode(&posting, invalid).is_err());
    }
}

#[test]
fn refuses_foreign_scope_wrong_source_versions_or_nonroot_causation() {
    let other = OTHER.to_string();
    for (field, header, value) in [
        ("organizationId", "Erp4us-Organization-Id", other.as_str()),
        ("sourceService", "Erp4us-Source", "erp4us.inventory"),
        ("correlationId", "Erp4us-Correlation-Id", other.as_str()),
        ("causationId", "Erp4us-Causation-Id", other.as_str()),
        ("protocolVersion", "Erp4us-Protocol-Version", "1.0.1"),
        ("schemaVersion", "Erp4us-Schema-Version", "1.1.0"),
    ] {
        let mut wrong = Example::read();
        wrong.replace_metadata(field, header, value);
        assert!(wrong.decode().is_err(), "{field}");
    }
    let mut foreign = Example::read();
    foreign.subject = foreign
        .subject
        .replace(&foreign.allowed.tenant.to_string(), &other);
    foreign.body["messageType"] = json!(foreign.subject);
    foreign.replace_metadata("tenantId", "Erp4us-Tenant-Id", &other);
    assert!(foreign.decode().is_err());

    let mut wrong_header = Example::read();
    wrong_header
        .headers
        .insert("Erp4us-Organization-Id", other.as_str());
    assert!(wrong_header.decode().is_err());

    let sample = Example::read();
    let mut body = serde_json::to_vec(&sample.body).unwrap();
    body.resize(MAX_BODY_BYTES, b' ');
    assert!(decode(sample.allowed, &sample.subject, &sample.headers, &body).is_ok());
    body.push(b' ');
    assert!(decode(sample.allowed, &sample.subject, &sample.headers, &body).is_err());
}

#[test]
fn refuses_unknown_payload_fields_and_noncanonical_wire_values() {
    let sample = Example::read();
    let mut changed = Example::read();
    let dispatch_id = sample.body["payload"]["dispatchId"].as_str().unwrap();
    for (field, value) in [
        ("dispatchId", json!(dispatch_id.to_uppercase())),
        ("dispatchId", sample.body["messageId"].clone()),
        ("confirmationEventId", json!(Uuid::nil())),
        ("unit", json!("KG")),
        ("sku", json!("NM-1000\n")),
        ("productRevision", json!("")),
        ("pieces", json!("0")),
        ("pieces", json!(10)),
        ("pieces", json!("010")),
        ("pieces", json!("10\n")),
        ("pieces", json!("1001")),
        ("warehouseId", json!(OTHER)),
    ] {
        changed.body = sample.body.clone();
        changed.body["payload"][field] = value;
        assert!(changed.decode().is_err(), "{field}");
    }
    for (field, value) in [
        ("causationId", Value::Null),
        ("traceparent", Value::Null),
        ("timestamp", json!("2026-11-28T11:30:00+01:00")),
        ("actor", json!({"id": Uuid::nil(), "kind": "user"})),
        (
            "actor",
            json!({"id": OTHER, "kind": "user", "grant": "inventory"}),
        ),
    ] {
        changed.body = sample.body.clone();
        changed.body[field] = value;
        assert!(changed.decode().is_err(), "{field}");
    }
    changed.body = sample.body;
    changed.body["payload"]["pieces"] = json!("1000");
    assert_eq!(changed.decode().unwrap().pieces, 1000);
}

fn stock(command: &Command) -> (Reservation, Balance) {
    let stock = StockKey {
        scope: command.sales.scope,
        warehouse: Uuid::from_u128(13),
        item: command.item.clone(),
    };
    (
        Reservation {
            sales: command.sales,
            confirmation: command.confirmation,
            stock: stock.clone(),
            active: true,
            requested: 10,
            held: 10,
            outstanding: 0,
        },
        Balance {
            stock,
            quantities: Some(Quantities {
                on_hand: 17,
                available: 4,
                other_holds: 3,
            }),
        },
    )
}

#[test]
fn consumes_the_complete_hold_and_preserves_free_stock_and_unrelated_holds() {
    let command = Example::read().decode().unwrap();
    let (reservation, mut balance) = stock(&command);
    let posting = command.decide(&reservation, &balance).unwrap();
    assert_eq!(posting.command, &command);
    assert_eq!(posting.stock, &reservation.stock);
    assert_eq!(posting.held_after, 0);
    assert_eq!(posting.ledger_delta, -10);
    assert_eq!(
        posting.balance_after,
        Quantities {
            on_hand: 7,
            available: 4,
            other_holds: 3
        }
    );
    balance.quantities = Some(Quantities {
        on_hand: 10,
        available: 0,
        other_holds: 0,
    });
    assert_eq!(
        command
            .decide(&reservation, &balance)
            .unwrap()
            .balance_after
            .on_hand,
        0
    );
}

#[test]
fn denies_a_different_reservation_confirmation_product_or_warehouse() {
    let command = Example::read().decode().unwrap();
    for sales in [
        SalesLine {
            order: OTHER,
            ..command.sales
        },
        SalesLine {
            line: OTHER,
            ..command.sales
        },
        SalesLine {
            scope: Organization {
                organization: OTHER,
                ..command.sales.scope
            },
            ..command.sales
        },
        SalesLine {
            scope: Organization {
                tenant: OTHER,
                ..command.sales.scope
            },
            ..command.sales
        },
    ] {
        let (mut reservation, balance) = stock(&command);
        reservation.sales = sales;
        assert_eq!(
            command.decide(&reservation, &balance),
            Err(Reject::WrongReservation)
        );
    }
    let (mut reservation, balance) = stock(&command);
    reservation.confirmation = OTHER;
    assert_eq!(
        command.decide(&reservation, &balance),
        Err(Reject::WrongReservation)
    );

    let (mut reservation, mut balance) = stock(&command);
    balance.stock.warehouse = OTHER;
    assert_eq!(
        command.decide(&reservation, &balance),
        Err(Reject::WrongStock)
    );
    for item in [
        Item {
            sku: "NM-1100".into(),
            revision: Some("A".into()),
        },
        Item {
            sku: "NM-1000".into(),
            revision: Some("B".into()),
        },
    ] {
        reservation.stock.item = item;
        balance.stock = reservation.stock.clone();
        assert_eq!(
            command.decide(&reservation, &balance),
            Err(Reject::WrongStock)
        );
    }
}

#[test]
fn denies_partial_cancelled_or_underbacked_stock_without_an_effect() {
    let command = Example::read().decode().unwrap();
    let (mut reservation, mut balance) = stock(&command);
    let mut partial = Example::read();
    partial.body["payload"]["pieces"] = json!("6");
    assert_eq!(
        partial.decode().unwrap().decide(&reservation, &balance),
        Err(Reject::IneligibleReservation)
    );
    reservation.active = false;
    assert_eq!(
        command.decide(&reservation, &balance),
        Err(Reject::IneligibleReservation)
    );
    reservation.active = true;
    reservation.held = 6;
    reservation.outstanding = 4;
    assert_eq!(
        command.decide(&reservation, &balance),
        Err(Reject::MissingHold)
    );
    reservation.held = 10;
    reservation.outstanding = 0;

    let normal = balance.quantities.unwrap();
    for on_hand in [9, 10, 16] {
        balance.quantities = Some(Quantities { on_hand, ..normal });
        assert_eq!(
            command.decide(&reservation, &balance),
            Err(Reject::ShortBacking)
        );
    }
    for available in [-1, i32::MAX] {
        balance.quantities = Some(Quantities {
            available,
            ..normal
        });
        assert_eq!(
            command.decide(&reservation, &balance),
            Err(Reject::InvalidBalance)
        );
    }
    balance.quantities = None;
    assert_eq!(
        command.decide(&reservation, &balance),
        Err(Reject::UnverifiedBalance)
    );
}
