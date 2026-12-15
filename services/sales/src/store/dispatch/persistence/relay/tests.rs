use super::super::tests::fixture_options;
use super::*;
use crate::store::{
    Confirm, ConfirmOrder, Insert, Store,
    dispatch::{
        persistence::{ActorKind, OffsetDateTime, Outcome, Stamp, VerifiedShipComplete, scope},
        tests::{fixture, new_dispatch},
    },
};
use erp4us_messaging::{ConnectOptions, Connection, Contract, Delivery, stream};
use mongodb::Client;
use std::{num::NonZeroU16, time::Duration};

mod joined;

#[test]
fn pending_command_requires_exact_scope_pending_marker_and_bytes() {
    let (order, request, terms) = fixture();
    let saved = Accepted::new(
        new_dispatch(&order, request, terms),
        Stamp {
            message_id: Uuid::new_v4(),
            requested_at: OffsetDateTime::UNIX_EPOCH,
            actor_kind: ActorKind::User,
        },
    )
    .unwrap();
    let line = request.line;
    let row = saved.record();
    let read = |row| Pending::read(row, line.tenant_id, line.organization_id);
    assert_eq!(read(row.clone()).unwrap().unchanged, row);
    assert!(Pending::read(row.clone(), Uuid::new_v4(), line.organization_id).is_none());
    assert!(Pending::read(row.clone(), line.tenant_id, Uuid::new_v4()).is_none());

    let mut acknowledged = row.clone();
    acknowledged
        .get_document_mut("outbox")
        .unwrap()
        .insert("pending", false);
    assert!(read(acknowledged).is_none());

    let mut corrupt = row;
    corrupt
        .get_document_mut("outbox")
        .unwrap()
        .get_binary_generic_mut("body")
        .unwrap()
        .push(b' ');
    assert!(read(corrupt).is_none());
}

async fn connect_broker() -> JetStream {
    let port: NonZeroU16 = std::env::var("SALES_DISPATCH_TEST_NATS_PORT")
        .expect("disposable loopback JetStream port")
        .parse()
        .unwrap();
    Connection::connect(
        &format!("nats://127.0.0.1:{port}"),
        ConnectOptions::new()
            .connection_timeout(DB_LIMIT)
            .max_reconnects(1)
            .ignore_discovered_servers(),
    )
    .await
    .unwrap()
    .jetstream(DB_LIMIT)
}

async fn accept(
    orders: &Store,
    store: &DispatchStore,
    tenant: Uuid,
    organization: Uuid,
) -> Accepted {
    let (mut order, mut request, _) = fixture();
    order.draft.id = Uuid::new_v4();
    order.input.as_mut().unwrap().id = order.draft.id;
    order.tenant_id = tenant.to_string();
    order.organization_id = organization.to_string();
    order.confirmation = None;
    request.line.order_id = order.draft.id;
    request.line.line_id = order.draft.single_line().unwrap().id;
    request.line.tenant_id = tenant;
    request.line.organization_id = organization;
    request.command_id = Uuid::new_v4();
    assert!(matches!(
        orders.insert(&order).await.unwrap(),
        Insert::Created
    ));
    let mut confirmer = scope(request);
    confirmer.actor = Uuid::parse_str(&order.created_by).unwrap();
    let Confirm::Saved(_) = orders
        .confirm(
            confirmer,
            order.draft.id,
            ConfirmOrder {
                command_id: Uuid::new_v4(),
                expected_revision: 1,
                letterhead_revision: None,
            },
            None,
        )
        .await
        .unwrap()
    else {
        panic!("expected a saved Sales confirmation");
    };
    let confirmed = orders
        .get(confirmer, order.draft.id)
        .await
        .unwrap()
        .unwrap();
    let terms = VerifiedShipComplete::from_persisted(
        request.line,
        confirmed.confirmation.unwrap().message_id,
        "ship-complete",
    )
    .unwrap();
    let Outcome::Created(saved) = store
        .accept(request, Some(terms), ActorKind::User)
        .await
        .unwrap()
    else {
        panic!("expected a new dispatch");
    };
    saved
}

fn config(name: &str, subject: &str) -> stream::Config {
    stream::Config {
        name: name.into(),
        subjects: vec![subject.into()],
        storage: stream::StorageType::Memory,
        max_message_size: 8 * 1024,
        max_messages: 3,
        max_age: Duration::from_secs(120),
        duplicate_window: Duration::from_secs(120),
        ..Default::default()
    }
}

async fn replace_body(store: &DispatchStore, saved: &Accepted, body: Vec<u8>) {
    use mongodb::bson::{Binary, spec::BinarySubtype};
    let line = saved.dispatch.intent.request.line;
    assert_eq!(
        store
            .dispatches
            .update_one(
                doc! {
                    "_id": saved.dispatch.id.to_string(),
                    "tenant_id": line.tenant_id.to_string(),
                    "organization_id": line.organization_id.to_string(),
                    "outbox.pending": true,
                },
                doc! {"$set": {"outbox.body": Binary { subtype: BinarySubtype::Generic, bytes: body }}},
            )
            .await
            .unwrap()
            .modified_count,
        1
    );
}

#[tokio::test]
#[ignore = "requires a fresh database on a dedicated loopback replica set and empty loopback JetStream"]
async fn relay_keeps_pending_until_expected_ack_and_replays_after_restart() {
    let uri = std::env::var("SALES_DISPATCH_TEST_MONGO_URI").expect("dedicated test Mongo URI");
    let options = fixture_options(&uri)
        .await
        .expect("disposable Sales dispatch database");
    let db = Client::with_options(options.clone())
        .unwrap()
        .default_database()
        .unwrap();
    assert!(db.list_collection_names().await.unwrap().is_empty());
    let orders = Store::open(db).await.unwrap();
    let store = DispatchStore::open(&orders).await.unwrap();
    let broker = connect_broker().await;
    let operations = broker.operations();
    assert_eq!(operations.query_account().await.unwrap().streams, 0);

    let (_, fixture_request, _) = fixture();
    let tenant = fixture_request.line.tenant_id;
    let organization = fixture_request.line.organization_id;
    let foreign_org = accept(&orders, &store, tenant, Uuid::new_v4()).await;
    let foreign_tenant = accept(&orders, &store, Uuid::new_v4(), organization).await;
    let relay = Relay::open(&store, tenant, organization).await.unwrap();
    assert_eq!(relay.publish_next(&broker).await.unwrap(), None);
    let mut saved = [
        accept(&orders, &store, tenant, organization).await,
        accept(&orders, &store, tenant, organization).await,
    ];
    saved.sort_by_key(|entry| entry.dispatch.id);
    let [original, second] = saved;
    let request = original.dispatch.intent.request;
    let subject = format!("v1.business.{tenant}.inventory.command.dispatch.ship-complete.v1");

    assert_eq!(
        relay.publish_next(&broker).await,
        Err(Failure::NotAcknowledged)
    );
    let wrong_name = "SALES_DISPATCH_WRONG_STREAM";
    let wrong = operations
        .create_stream(config(wrong_name, &subject))
        .await
        .unwrap();
    assert_eq!(
        relay.publish_next(&broker).await,
        Err(Failure::NotAcknowledged)
    );
    assert_eq!(wrong.get_info().await.unwrap().state.messages, 0);
    assert_eq!(
        store.lookup(request).await.unwrap().as_ref(),
        Some(&original)
    );
    operations.delete_stream(wrong_name).await.unwrap();

    let Delivery::JetStream(name) = ShipComplete::DELIVERY else {
        panic!("expected a durable command");
    };
    assert_eq!(name, "ERP4US_BUSINESS_COMMANDS_V1");
    let stream = operations
        .create_stream(config(name, &subject))
        .await
        .unwrap();
    // Same JSON values, different bytes: reject rather than reconstruct and send.
    let mut corrupt = original.command_body.clone();
    corrupt.push(b' ');
    replace_body(&store, &original, corrupt).await;
    assert_eq!(
        relay.publish_next(&broker).await,
        Err(Failure::InvalidCommand)
    );
    assert_eq!(stream.get_info().await.unwrap().state.messages, 0);
    // This restore only matches a row that still has its pending marker.
    replace_body(&store, &original, original.command_body.clone()).await;

    // Simulate losing a successful response before recording delivery.
    let pending = relay.next_pending().await.unwrap().unwrap();
    let _ = broker.publish(&pending.command).await.unwrap();
    let wire = stream.get_raw_message(1).await.unwrap();
    assert_eq!(wire.subject.as_str(), subject);
    assert_eq!(wire.payload.as_ref(), original.command_body);
    let received =
        Envelope::<ShipComplete>::decode(&subject, &wire.headers, &wire.payload).unwrap();
    assert_eq!(received.message_id, pending.command.message_id);
    assert_eq!(received.organization_id, Some(organization));
    assert_eq!(
        wire.headers.get("Nats-Msg-Id").unwrap().as_str(),
        received.message_id.to_string()
    );
    assert_eq!(
        store.lookup(request).await.unwrap().as_ref(),
        Some(&original)
    );

    let db = Client::with_options(options)
        .unwrap()
        .default_database()
        .unwrap();
    let reopened = DispatchStore::open(&Store::open(db).await.unwrap())
        .await
        .unwrap();
    let relay = Relay::open(&reopened, tenant, organization).await.unwrap();
    let broker = connect_broker().await;
    assert_eq!(
        relay.publish_next(&broker).await.unwrap(),
        Some(Published {
            sequence: 1,
            duplicate: true,
            marked: true,
        })
    );
    assert_eq!(stream.get_info().await.unwrap().state.messages, 1);
    let mut expected = original.record();
    expected
        .get_document_mut("outbox")
        .unwrap()
        .insert("pending", false);
    let by_line = reopened.by_line(request.line).await.unwrap().unwrap();
    assert_eq!(by_line.record(), expected);
    assert!(by_line.posting().is_none());
    assert_eq!(
        reopened
            .accept(request, None, ActorKind::User)
            .await
            .unwrap(),
        Outcome::Replay(by_line)
    );
    assert_eq!(
        reopened
            .lookup(second.dispatch.intent.request)
            .await
            .unwrap()
            .as_ref(),
        Some(&second)
    );

    assert_eq!(
        relay.publish_next(&broker).await.unwrap(),
        Some(Published {
            sequence: 2,
            duplicate: false,
            marked: true,
        })
    );
    let wire = stream.get_raw_message(2).await.unwrap();
    assert_eq!(wire.payload.as_ref(), second.command_body);
    assert_eq!(relay.publish_next(&broker).await.unwrap(), None);
    for foreign in [foreign_org, foreign_tenant] {
        assert_eq!(
            reopened
                .lookup(foreign.dispatch.intent.request)
                .await
                .unwrap()
                .as_ref(),
            Some(&foreign)
        );
    }
    crate::store::dispatch::persistence::posting::receive::tests::prove_result_delivery(
        &reopened, &broker, &original,
    )
    .await;
}
