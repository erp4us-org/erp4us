use super::*;
use crate::store::dispatch::persistence::posting::{PostingScope, ResultOutcome, ResultReject};
use erp4us_messaging::HeaderMap;

const RESULT: &str = include_str!(
    "../../../../../../../contracts/examples/nats/inventory-dispatch-stock-posted-v1.json"
);
const POSTED_AT: &str = "2026-11-28T10:30:02Z";

pub(in crate::store::dispatch::persistence) fn result(
    saved: &Accepted,
    message_id: Uuid,
    posting_id: Uuid,
) -> Value {
    let example: Value = serde_json::from_str(RESULT).unwrap();
    let mut event = example["envelope"].clone();
    let command: Value = serde_json::from_slice(&saved.command_body).unwrap();
    let tenant = event["tenantId"].as_str().unwrap();
    event["messageType"] = json!(
        event["messageType"]
            .as_str()
            .unwrap()
            .replace(tenant, command["tenantId"].as_str().unwrap())
    );
    for field in [
        "tenantId",
        "organizationId",
        "correlationId",
        "actor",
        "payload",
    ] {
        event[field] = command[field].clone();
    }
    event["causationId"] = command["messageId"].clone();
    event["messageId"] = json!(message_id);
    event["payload"]["postingId"] = json!(posting_id);
    event
}

fn posting_scope(request: Request) -> PostingScope {
    PostingScope {
        tenant: request.line.tenant_id,
        organization: request.line.organization_id,
    }
}

async fn apply(
    store: &DispatchStore,
    allowed: PostingScope,
    event: &Value,
    replay: bool,
) -> Result<ResultOutcome, ResultReject> {
    let mut headers = HeaderMap::new();
    for (header, field) in [
        ("Erp4us-Protocol-Version", "protocolVersion"),
        ("Erp4us-Schema-Version", "schemaVersion"),
        ("Erp4us-Service-Version", "serviceVersion"),
        ("Erp4us-Message-Id", "messageId"),
        ("Erp4us-Correlation-Id", "correlationId"),
        ("Erp4us-Causation-Id", "causationId"),
        ("Erp4us-Source", "sourceService"),
        ("Erp4us-Tenant-Id", "tenantId"),
        ("Erp4us-Organization-Id", "organizationId"),
    ] {
        headers.insert(header, event[field].as_str().unwrap());
    }
    let message_id = event["messageId"].as_str().unwrap();
    let delivery_id = if replay {
        format!("replay-52-{message_id}")
    } else {
        message_id.to_owned()
    };
    headers.insert("Nats-Msg-Id", delivery_id);
    headers.insert("Content-Type", "application/json");
    store
        .apply_result(
            allowed,
            event["messageType"].as_str().unwrap(),
            &headers,
            &serde_json::to_vec(event).unwrap(),
        )
        .await
}

fn expected_shipment(event: &Value) -> Document {
    doc! {
        "message_id": event["messageId"].as_str().unwrap(),
        "posting_id": event["payload"]["postingId"].as_str().unwrap(),
        "posted_at": POSTED_AT,
        "body": Binary {
            subtype: BinarySubtype::Generic,
            bytes: serde_json::to_vec(event).unwrap(),
        },
    }
}

#[test]
fn shipped_record_revalidates_both_keys_and_the_result_against_the_original_command() {
    let (order, request, terms) = fixture();
    let saved = accepted(&order, request, terms);
    let event = result(&saved, Uuid::new_v4(), Uuid::new_v4());
    let mut row = saved.record();
    row.insert("shipped", expected_shipment(&event));
    let stored: Document = bson::from_slice(&bson::to_vec(&row).unwrap()).unwrap();
    let recovered = Accepted::read(&stored).unwrap();
    assert_eq!(recovered.dispatch, saved.dispatch);
    assert_eq!(recovered.command_body, saved.command_body);
    assert_eq!(recovered.record(), stored);

    for (field, replacement) in [
        ("message_id", OTHER.to_string()),
        ("posting_id", OTHER.to_string()),
        ("posted_at", "2026-11-29T10:30:02Z".into()),
    ] {
        let mut damaged = stored.clone();
        damaged
            .get_document_mut("shipped")
            .unwrap()
            .insert(field, replacement);
        assert!(Accepted::read(&damaged).is_none(), "{field}");
    }
    let mut wrong_cause = event;
    wrong_cause["causationId"] = json!(OTHER);
    row.insert("shipped", expected_shipment(&wrong_cause));
    assert!(Accepted::read(&row).is_none());
}

async fn another_dispatch(orders: &Store, store: &DispatchStore, scope: PostingScope) -> Accepted {
    let (mut order, mut request, _) = fixture();
    order.confirmation = None;
    order.draft.id = Uuid::new_v4();
    order.input.as_mut().unwrap().id = order.draft.id;
    order.tenant_id = scope.tenant.to_string();
    order.organization_id = scope.organization.to_string();
    request.command_id = Uuid::new_v4();
    request.line.order_id = order.draft.id;
    request.line.tenant_id = scope.tenant;
    request.line.organization_id = scope.organization;
    assert!(matches!(
        orders.insert(&order).await.unwrap(),
        Insert::Created
    ));
    let (_, terms) = confirm_fixture(orders, request).await;
    let Outcome::Created(saved) = store
        .accept(request, Some(terms), ActorKind::User)
        .await
        .unwrap()
    else {
        panic!("expected a second pending dispatch");
    };
    saved
}

pub(super) async fn prove_result_application(
    orders: &Store,
    store: &DispatchStore,
    options: ClientOptions,
    saved: Accepted,
) {
    let request = saved.dispatch.intent.request;
    let scope = posting_scope(request);
    let message_id = Uuid::new_v4();
    let posting_id = Uuid::new_v4();
    let event = result(&saved, message_id, posting_id);

    let foreign_scopes = [
        PostingScope {
            tenant: OTHER,
            ..scope
        },
        PostingScope {
            organization: OTHER,
            ..scope
        },
    ];
    for foreign in foreign_scopes {
        assert_eq!(
            apply(store, foreign, &event, false).await,
            Err(ResultReject::InvalidResult)
        );
    }
    let mut unknown = event.clone();
    unknown["payload"]["dispatchId"] = json!(OTHER);
    assert_eq!(
        apply(store, scope, &unknown, false).await,
        Err(ResultReject::DispatchNotFound)
    );
    let mut mismatched = event.clone();
    mismatched["payload"]["pieces"] = json!("6");
    assert_eq!(
        apply(store, scope, &mismatched, false).await,
        Err(ResultReject::InvalidResult)
    );
    assert_eq!(store.lookup(request).await.unwrap().as_ref(), Some(&saved));

    // Model the relay recording its broker acknowledgement before the
    // Inventory result arrives. This transport marker is not shipment proof.
    assert_eq!(
        store
            .dispatches
            .update_one(
                line_selector(request.line),
                doc! {"$set": {"outbox.pending": false}}
            )
            .await
            .unwrap()
            .modified_count,
        1
    );
    let acknowledged = store.lookup(request).await.unwrap().unwrap();
    assert!(!acknowledged.command_pending);
    assert!(acknowledged.shipped.is_none());
    assert_eq!(acknowledged.command_body, saved.command_body);
    http::tests::prove_recovery(store, &acknowledged).await;

    let (first, concurrent) = tokio::join!(
        apply(store, scope, &event, false),
        apply(store, scope, &event, true),
    );
    assert!(matches!(
        (first.unwrap(), concurrent.unwrap()),
        (ResultOutcome::Shipped, ResultOutcome::Replay)
            | (ResultOutcome::Replay, ResultOutcome::Shipped)
    ));

    // Discard the write response and read back the only committed evidence
    // through a separate Mongo client, including the original Sales command.
    let db = Client::with_options(options)
        .unwrap()
        .default_database()
        .unwrap();
    let reopened = DispatchStore::open(&Store::open(db).await.unwrap())
        .await
        .unwrap();
    let recovered = reopened.lookup(request).await.unwrap().unwrap();
    let mut expected = acknowledged.record();
    expected.insert("shipped", expected_shipment(&event));
    assert_eq!(recovered.record(), expected);
    http::tests::prove_recovery(&reopened, &recovered).await;
    assert_replay(
        reopened.accept(request, None, ActorKind::User).await,
        &recovered,
    );
    assert_eq!(
        apply(&reopened, scope, &event, true).await,
        Ok(ResultOutcome::Replay)
    );

    let mut changed_content = event.clone();
    changed_content["timestamp"] = json!("2026-11-28T10:30:03Z");
    let changed_message = result(&saved, Uuid::new_v4(), posting_id);
    let changed_posting = result(&saved, message_id, Uuid::new_v4());
    for conflict in [changed_content, changed_message, changed_posting] {
        assert_eq!(
            apply(&reopened, scope, &conflict, false).await,
            Err(ResultReject::Conflict)
        );
    }

    let other = another_dispatch(orders, &reopened, scope).await;
    for conflict in [
        result(&other, message_id, Uuid::new_v4()),
        result(&other, Uuid::new_v4(), posting_id),
    ] {
        assert_eq!(
            apply(&reopened, scope, &conflict, false).await,
            Err(ResultReject::Conflict)
        );
        assert_eq!(
            reopened
                .lookup(other.dispatch.intent.request)
                .await
                .unwrap()
                .as_ref(),
            Some(&other)
        );
    }
    for foreign in foreign_scopes {
        let other = another_dispatch(orders, &reopened, foreign).await;
        let mut foreign_lookup = result(&other, message_id, posting_id);
        foreign_lookup["payload"]["dispatchId"] = json!(saved.dispatch.id);
        assert_eq!(
            apply(&reopened, foreign, &foreign_lookup, false).await,
            Err(ResultReject::DispatchNotFound)
        );
        let independent = result(&other, message_id, posting_id);
        assert_eq!(
            apply(&reopened, foreign, &independent, false).await,
            Ok(ResultOutcome::Shipped)
        );
    }
    assert_eq!(reopened.lookup(request).await.unwrap(), Some(recovered));
}
