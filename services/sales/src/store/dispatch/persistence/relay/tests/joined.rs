use super::{
    super::super::tests::joined::{
        BrokerAccess, ORGANIZATION, TENANT, confirmation_path, database,
    },
    *,
};
use crate::store::dispatch::wire::StockPosted;
use erp4us_messaging::{Scope, consumer};
use serde_json::json;
use std::{fs::OpenOptions, io::Write};

async fn provision<T: Contract>(broker: &JetStream, durable: &str) -> stream::Stream {
    let Delivery::JetStream(name) = T::DELIVERY else {
        panic!("expected a durable dispatch route");
    };
    let subject = T::ROUTE.subject(1, Scope::Tenant(TENANT), 1).unwrap();
    let stream = broker
        .operations()
        .create_stream(stream::Config {
            storage: stream::StorageType::File,
            ..config(name, &subject)
        })
        .await
        .unwrap();
    stream
        .create_consumer(consumer::pull::Config {
            durable_name: Some(durable.into()),
            filter_subject: subject,
            ack_policy: consumer::AckPolicy::Explicit,
            deliver_policy: consumer::DeliverPolicy::All,
            ack_wait: Duration::from_secs(30),
            max_ack_pending: 1,
            max_deliver: -1,
            ..Default::default()
        })
        .await
        .unwrap();
    stream
}

#[tokio::test]
#[ignore = "requires a fresh Sales database, authenticated stock broker and confirmation file path"]
async fn publishes_saved_novamotion_dispatch() {
    let path = confirmation_path();
    let access = BrokerAccess::load(&["provisioner", "sales_dispatch_relay"]);
    let provisioner = access.connect("provisioner").await;
    assert_eq!(
        provisioner
            .operations()
            .query_account()
            .await
            .unwrap()
            .streams,
        0
    );
    let commands = provision::<ShipComplete>(&provisioner, "inventory-dispatch-v1").await;
    let results = provision::<StockPosted>(&provisioner, "sales-dispatch-v1").await;

    let db = database().await;
    assert!(db.list_collection_names().await.unwrap().is_empty());
    let orders = Store::open(db).await.unwrap();
    let store = DispatchStore::open(&orders).await.unwrap();
    // Reuses the actual order insert/confirm and exact-line fixture term binding.
    let saved = accept(&orders, &store, TENANT, ORGANIZATION).await;
    let request = saved.dispatch.intent.request;
    let confirmed = orders
        .get(scope(request), request.line.order_id)
        .await
        .unwrap()
        .unwrap();
    let confirmation = confirmed.confirmation.as_ref().unwrap();
    assert_eq!(
        confirmation.message_id,
        saved.dispatch.intent.confirmation_event_id
    );
    let confirmation_body = confirmation.envelope_json.as_bytes().to_vec();
    access.assert_token_free(&confirmation_body);
    access.assert_token_free(&saved.command_body);

    let view = serde_json::to_value(confirmed.view()).unwrap();
    assert_eq!(view["status"], "confirmed");
    assert_eq!(view["customer"]["code"], "ATLAS");
    assert_eq!(view["line"]["sku"], "NM-1000");
    assert_eq!(view["line"]["product_revision"], "A");
    assert_eq!(
        view["line"]["quantity"],
        json!({"value": "10", "unit": "EA"})
    );
    assert_eq!(view["currency"], "EUR");
    assert_eq!(
        view["line"]["unit_price"],
        json!({"amount": "2490", "currency": "EUR", "per": {"value": "1", "unit": "EA"}})
    );
    assert_eq!(
        view["total"],
        json!({"amount": "24900.00", "currency": "EUR"})
    );

    let relay = Relay::open(&store, TENANT, ORGANIZATION).await.unwrap();
    let publisher = access.connect("sales_dispatch_relay").await;
    assert_eq!(
        relay.publish_next(&publisher).await.unwrap(),
        Some(Published {
            sequence: 1,
            duplicate: false,
            marked: true,
        })
    );
    let acknowledged = store.by_line(request.line).await.unwrap().unwrap();
    assert!(!acknowledged.command_pending);
    assert!(
        acknowledged.posting().is_none(),
        "broker ACK cannot ship the line"
    );
    access.assert_token_free(&acknowledged.command_body);
    assert_eq!(acknowledged.command_body, saved.command_body);
    assert_eq!(relay.publish_next(&publisher).await.unwrap(), None);
    let wire = commands.get_raw_message(1).await.unwrap();
    access.assert_token_free(&wire.payload);
    assert_eq!(wire.payload.as_ref(), saved.command_body);
    let replay = publisher.replay::<ShipComplete>(&wire).await.unwrap();
    assert_eq!(replay.sequence, 2);
    assert!(!replay.duplicate);
    assert_eq!(commands.get_info().await.unwrap().state.messages, 2);
    assert_eq!(results.get_info().await.unwrap().state.messages, 0);

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .expect("fresh confirmation artifact")
        .write_all(&confirmation_body)
        .expect("write exact saved Sales confirmation");
}
