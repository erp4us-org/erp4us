use super::*;
use crate::{
    delivery::ConfirmedOrder,
    store::dispatch::{Request, ShipCompleteIntent},
};
use erp4us_identity::Scope as IdentityScope;
use serde_json::json;
use std::collections::BTreeMap;

const COMMAND: &str = include_str!(
    "../../../../../../contracts/examples/nats/inventory-dispatch-ship-complete-v1.json"
);
const RESULT: &str = include_str!(
    "../../../../../../contracts/examples/nats/inventory-dispatch-stock-posted-v1.json"
);
const OTHER: Uuid = Uuid::from_u128(100);

#[derive(Deserialize)]
struct Example {
    subject: String,
    headers: BTreeMap<String, String>,
    envelope: Value,
}

impl Example {
    fn read(json: &str) -> Self {
        serde_json::from_str(json).unwrap()
    }

    fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in &self.headers {
            headers.insert(name.as_str(), value.as_str());
        }
        headers
    }

    fn replace_metadata(&mut self, field: &str, header: &str, value: &str) {
        self.envelope[field] = json!(value);
        self.headers.insert(header.into(), value.into());
    }

    fn decode(&self, pending: &PendingCommand) -> Result<Envelope<StockPosted>, Error> {
        let body = serde_json::to_vec(&self.envelope).unwrap();
        let event = StockPosted::decode(&self.subject, &self.headers(), &body)?;
        pending.match_result(&event, &body)?;
        Ok(event)
    }
}

fn id(value: &Value) -> Uuid {
    value.as_str().unwrap().parse().unwrap()
}

fn fixture() -> (SavedDispatch, Stamp, Example) {
    let command = Example::read(COMMAND);
    let confirmation: Envelope<ConfirmedOrder> = serde_json::from_str(include_str!(
        "../../../../../../contracts/examples/nats/sales-order-confirmed-v1.json"
    ))
    .unwrap();
    let http: Value = serde_json::from_str(include_str!(
        "../../../../../../contracts/examples/sales/novamotion-ship-complete-v1.json"
    ))
    .unwrap();
    let request = Request::new(
        IdentityScope {
            tenant: confirmation.tenant_id.unwrap(),
            organization: confirmation.organization_id.unwrap(),
            actor: id(&command.envelope["actor"]["id"]),
        },
        confirmation.payload.order_id,
        confirmation.payload.line_id,
        id(&http["request"]["command_id"]),
        confirmation.payload.revision,
        http["request"]["pieces"].as_str().unwrap(),
    )
    .unwrap();
    let saved = SavedDispatch {
        id: id(&http["accepted"]["dispatch_id"]),
        intent: ShipCompleteIntent {
            request,
            confirmation_event_id: confirmation.message_id,
            sku: confirmation.payload.sku,
            product_revision: confirmation.payload.product_revision,
            unit: confirmation.payload.unit,
        },
    };
    let stamp = Stamp {
        message_id: id(&command.envelope["messageId"]),
        requested_at: OffsetDateTime::parse(
            http["accepted"]["requested_at"].as_str().unwrap(),
            &Rfc3339,
        )
        .unwrap(),
        actor_kind: ActorKind::User,
    };
    (saved, stamp, command)
}

fn pending() -> PendingCommand {
    let (saved, stamp, _) = fixture();
    PendingCommand::prepare(&saved, stamp).unwrap()
}

#[test]
fn pending_bytes_match_the_wire_fixture_and_keep_the_original_identity() {
    let (mut saved, stamp, mut expected) = fixture();
    // The historical bytes and headers still decode after a component bump.
    let historical = serde_json::to_vec(&expected.envelope).unwrap();
    let prior =
        Envelope::<ShipComplete>::decode(&expected.subject, &expected.headers(), &historical)
            .unwrap();
    assert_eq!(prior.message_id, stamp.message_id);
    expected.replace_metadata(
        "serviceVersion",
        "Erp4us-Service-Version",
        env!("CARGO_PKG_VERSION"),
    );
    let pending = PendingCommand::prepare(&saved, stamp).unwrap();
    let actual: Value = serde_json::from_slice(&pending.body).unwrap();
    assert_eq!(actual, expected.envelope);
    let command =
        Envelope::<ShipComplete>::decode(&expected.subject, &expected.headers(), &pending.body)
            .unwrap();
    assert_eq!(command.message_id, stamp.message_id);
    assert_eq!(
        command.payload.confirmation_event_id,
        saved.intent.confirmation_event_id
    );
    assert_eq!(command.payload.pieces, "10");
    assert_eq!(
        PendingCommand::prepare(&saved, stamp).unwrap().body,
        pending.body
    );
    for message_id in [
        Uuid::nil(),
        saved.id,
        saved.intent.request.command_id,
        saved.intent.confirmation_event_id,
    ] {
        assert!(
            PendingCommand::prepare(
                &saved,
                Stamp {
                    message_id,
                    ..stamp
                }
            )
            .is_err()
        );
    }
    saved.id = saved.intent.request.command_id;
    assert!(PendingCommand::prepare(&saved, stamp).is_err());
}

#[test]
fn only_the_matching_commit_is_evidence_and_transport_replay_keeps_its_identity() {
    let pending = pending();
    let mut example = Example::read(RESULT);
    let posted = example.decode(&pending).unwrap();
    assert_eq!(serde_json::to_value(&posted).unwrap(), example.envelope);
    assert_eq!(posted.causation_id, Some(pending.command.message_id));
    assert_eq!(posted.payload.dispatch.pieces, "10");
    let command = Example::read(COMMAND);
    assert!(command.decode(&pending).is_err());

    example.headers.insert(
        "Nats-Msg-Id".into(),
        format!("replay-52-{}", posted.message_id),
    );
    let replay = example.decode(&pending).unwrap();
    assert_eq!(replay.message_id, posted.message_id);
    assert_eq!(replay.payload, posted.payload);
}

#[test]
fn rejects_wrong_scope_source_causation_or_version_even_when_headers_agree() {
    let pending = pending();
    let other = OTHER.to_string();
    for (field, header, value) in [
        ("organizationId", "Erp4us-Organization-Id", other.as_str()),
        ("sourceService", "Erp4us-Source", "erp4us.sales"),
        ("causationId", "Erp4us-Causation-Id", other.as_str()),
        ("correlationId", "Erp4us-Correlation-Id", other.as_str()),
        ("protocolVersion", "Erp4us-Protocol-Version", "1.0.1"),
        ("schemaVersion", "Erp4us-Schema-Version", "1.1.0"),
    ] {
        let mut wrong = Example::read(RESULT);
        wrong.replace_metadata(field, header, value);
        assert!(wrong.decode(&pending).is_err(), "{field}");
    }
    let mut foreign = Example::read(RESULT);
    let tenant = foreign.envelope["tenantId"].as_str().unwrap();
    foreign.subject = foreign.subject.replace(tenant, &other);
    foreign.envelope["messageType"] = json!(foreign.subject);
    foreign.replace_metadata("tenantId", "Erp4us-Tenant-Id", &other);
    assert!(foreign.decode(&pending).is_err());

    let result = Example::read(RESULT);
    let mut headers = result.headers();
    headers.insert("Erp4us-Organization-Id", other.as_str());
    assert!(
        StockPosted::decode(
            &result.subject,
            &headers,
            &serde_json::to_vec(&result.envelope).unwrap(),
        )
        .is_err()
    );
    assert!(
        StockPosted::decode(
            &result.subject,
            &result.headers(),
            &vec![b' '; BODY_LIMIT + 1]
        )
        .is_err()
    );
}

#[test]
fn rejects_mismatched_or_noncanonical_posting_and_dispatch_fields() {
    let pending = pending();
    let result = Example::read(RESULT);
    let mut wrong = Example::read(RESULT);
    for (field, value) in [
        ("dispatchId", json!(OTHER)),
        ("orderId", json!(OTHER)),
        ("lineId", json!(OTHER)),
        ("confirmationEventId", json!(OTHER)),
        ("sku", json!("NM-1100")),
        ("productRevision", json!("B")),
        ("unit", json!("KG")),
        ("pieces", json!("6")),
        ("pieces", json!(10)),
        ("pieces", json!("010")),
        ("pieces", json!("10\n")),
        ("warehouseId", json!(OTHER)),
        ("postingId", json!(pending.command.message_id)),
        ("postingId", json!(result.envelope["messageId"])),
        (
            "postingId",
            json!(
                result.envelope["payload"]["postingId"]
                    .as_str()
                    .unwrap()
                    .to_uppercase()
            ),
        ),
    ] {
        wrong.envelope = result.envelope.clone();
        wrong.envelope["payload"][field] = value;
        assert!(wrong.decode(&pending).is_err(), "{field}");
    }
    wrong.envelope = result.envelope.clone();
    wrong.envelope["messageId"] = json!(
        result.envelope["messageId"]
            .as_str()
            .unwrap()
            .to_uppercase()
    );
    assert!(wrong.decode(&pending).is_err());
    wrong.envelope = result.envelope;
    wrong.envelope["timestamp"] = json!("2026-11-28T11:30:02+01:00");
    assert!(wrong.decode(&pending).is_err());
}

#[test]
fn the_result_must_preserve_the_original_actor_id_and_kind() {
    let (saved, stamp, _) = fixture();
    for actor_kind in [ActorKind::User, ActorKind::Service, ActorKind::Agent] {
        let pending = PendingCommand::prepare(
            &saved,
            Stamp {
                actor_kind,
                ..stamp
            },
        )
        .unwrap();
        let mut result = Example::read(RESULT);
        result.envelope["actor"]["kind"] = json!(actor_kind.label());
        assert!(result.decode(&pending).is_ok());
        result.envelope["actor"]["label"] = json!("extra");
        assert!(result.decode(&pending).is_err());
        result.envelope["actor"] = json!({"id": OTHER, "kind": actor_kind.label()});
        assert!(result.decode(&pending).is_err());
    }
    let mut changed_kind = Example::read(RESULT);
    changed_kind.envelope["actor"]["kind"] = json!("service");
    assert!(changed_kind.decode(&pending()).is_err());
}
