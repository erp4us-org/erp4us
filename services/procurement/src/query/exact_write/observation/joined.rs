use super::{INBOX, Observer, Scope};
use crate::{
    consumer::exact_receipt_ack, drafts::Store, exact_handoff_broker::connect,
    supplier_quotes::exact_order::receipt::Posted,
};
use erp4us_messaging::{AckKind, Contract, Delivery, consumer};
use futures_util::StreamExt;
use mongodb::{
    Client, Database,
    bson::{Document, doc},
};
use serde_json::Value;
use std::time::Duration;
use tokio::time::timeout;
use uuid::Uuid;

const DURABLE: &str = "procurement-purchase-receipts-v2";

async fn durable(scope: Scope) -> consumer::PullConsumer {
    let subject = Posted::ROUTE
        .subject(1, erp4us_messaging::Scope::Tenant(scope.tenant_id), 2)
        .unwrap();
    let Delivery::JetStream(name) = Posted::DELIVERY else {
        panic!("expected JetStream")
    };
    let broker = connect("procurement_exact_receipts").await;
    let stream = broker
        .jetstream(Duration::from_secs(3))
        .operations()
        .get_stream_no_info(name)
        .await
        .unwrap();
    let durable: consumer::PullConsumer = stream.get_consumer(DURABLE).await.unwrap();
    let info = durable.cached_info();
    assert_eq!(
        (info.stream_name.as_str(), info.name.as_str()),
        (name, DURABLE)
    );
    assert_eq!(info.config.filter_subject, subject);
    assert!(info.config.filter_subjects.is_empty());
    assert_eq!(info.config.ack_policy, consumer::AckPolicy::Explicit);
    assert_eq!(info.config.deliver_policy, consumer::DeliverPolicy::All);
    assert_eq!(info.config.ack_wait, Duration::from_secs(3));
    assert_eq!(info.config.max_ack_pending, 1);
    assert_eq!(info.config.max_deliver, -1);
    durable
}

#[derive(Clone, Copy)]
enum DeliveryCheck {
    CommitWithoutAck,
    Confirm,
    Terminate(&'static str),
}

async fn deliver(
    durable: &consumer::PullConsumer,
    observer: &Observer,
    store: &Store,
    scope: Scope,
    expected: (u64, i64, DeliveryCheck),
) {
    let mut pull = durable
        .batch()
        .max_messages(1)
        .expires(Duration::from_secs(10))
        .messages()
        .await
        .unwrap();
    let message = timeout(Duration::from_secs(12), pull.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let info = message.info().unwrap();
    let (sequence, delivered, check) = expected;
    assert_eq!(
        (info.stream_sequence, info.delivered),
        (sequence, delivered)
    );
    let ack = exact_receipt_ack(
        observer,
        store,
        scope,
        sequence,
        delivered,
        &message.message,
    )
    .await;
    match (check, ack) {
        (DeliveryCheck::CommitWithoutAck, AckKind::Ack) => {}
        (DeliveryCheck::Confirm, AckKind::Ack) => message.double_ack().await.unwrap(),
        (DeliveryCheck::Terminate(reason), AckKind::Term) => {
            let record = store
                .database()
                .collection::<Document>("material_plan_quarantine")
                .find_one(doc! {"_id": format!("{}:{sequence}", info.stream)})
                .await
                .unwrap()
                .expect("safe reference persisted before termination");
            assert_eq!(record.get_str("reason"), Ok(reason));
            assert_eq!(record.len(), 5);
            message.ack_with(AckKind::Term).await.unwrap();
        }
        (_, ack) => panic!("unexpected receipt ACK for stream sequence {sequence}: {ack:?}"),
    }
}

pub(in super::super) async fn observe(
    db: &Database,
    uri: &str,
    scope: Scope,
    plan: Uuid,
    issued: &[Value],
) {
    use DeliveryCheck::{CommitWithoutAck, Confirm, Terminate};
    let [pack, weight, not_received] = issued else {
        panic!("expected three scoped issued orders")
    };
    let read = async |observer: &Observer, line: &Value| {
        let id = |field: &str| line[field].as_str().unwrap().parse().unwrap();
        observer
            .read(scope, plan, id("order"), id("line"))
            .await
            .unwrap()
    };
    let observer = Observer::open(db).await.unwrap();
    let initial_durable = durable(scope).await;
    let store = Store::new(db.clone());
    assert_eq!(read(&observer, pack).await, None);
    deliver(
        &initial_durable,
        &observer,
        &store,
        scope,
        (6, 1, CommitWithoutAck),
    )
    .await;
    assert_eq!(read(&observer, pack).await, Some((1, 12_000_000)));
    drop(initial_durable);
    drop(observer);

    let reopened = Client::with_uri_str(uri)
        .await
        .unwrap()
        .default_database()
        .unwrap();
    let observer = Observer::open(&reopened).await.unwrap();
    let resumed = durable(scope).await;
    let store = Store::new(reopened.clone());
    deliver(&resumed, &observer, &store, scope, (6, 2, Confirm)).await;
    drop(resumed);

    let resumed = durable(scope).await;
    deliver(&resumed, &observer, &store, scope, (7, 1, Confirm)).await; // explicit broker replay
    for sequence in 8..=11 {
        deliver(
            &resumed,
            &observer,
            &store,
            scope,
            (sequence, 1, Terminate("invalid-exact-receipt")),
        )
        .await;
        assert_eq!(read(&observer, pack).await, Some((1, 12_000_000)));
    }
    deliver(&resumed, &observer, &store, scope, (12, 1, Confirm)).await;
    assert_eq!(read(&observer, pack).await, Some((2, 24_000_000)));
    deliver(&resumed, &observer, &store, scope, (13, 1, Confirm)).await;
    assert_eq!(read(&observer, weight).await, Some((1, 50_000)));
    deliver(&resumed, &observer, &store, scope, (14, 1, Confirm)).await;
    assert_eq!(read(&observer, weight).await, None, "known gap is unknown");
    drop(resumed);

    let resumed = durable(scope).await;
    deliver(&resumed, &observer, &store, scope, (15, 1, Confirm)).await;
    assert_eq!(read(&observer, weight).await, Some((3, 125_000)));
    assert_eq!(read(&observer, not_received).await, None);
    deliver(
        &resumed,
        &observer,
        &store,
        scope,
        (16, 1, Terminate("conflicting-exact-receipt")),
    )
    .await;
    assert_eq!(
        read(&observer, pack).await,
        None,
        "conflicting sequence blocks the line"
    );
    assert_eq!(read(&observer, weight).await, Some((3, 125_000)));
    assert_eq!(
        reopened
            .collection::<Document>(INBOX)
            .count_documents(doc! {})
            .await
            .unwrap(),
        5
    );
}
