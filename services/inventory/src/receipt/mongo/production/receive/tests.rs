use super::*;
use erp4us_messaging::{ConnectOptions, Connection, Envelope};
use std::num::NonZeroU16;
use uuid::Uuid;

#[test]
fn delay_is_bounded_before_quarantining_an_exhausted_delivery() {
    for (count, seconds) in (1..=4).zip([1, 2, 4, 8]) {
        assert_eq!(retry_delay(count), Some(Duration::from_secs(seconds)));
    }
    for invalid in [0, 5, i64::MAX, i64::MIN] {
        assert_eq!(retry_delay(invalid), None);
    }
}

async fn connect(port: NonZeroU16) -> JetStream {
    Connection::connect(
        &format!("nats://127.0.0.1:{port}"),
        ConnectOptions::new()
            .connection_timeout(BROKER_LIMIT)
            .max_reconnects(1)
            .ignore_discovered_servers(),
    )
    .await
    .unwrap()
    .jetstream(BROKER_LIMIT)
}

pub(in crate::receipt::mongo) async fn post_and_replay(
    store: &Store,
    reopened: &Store,
    allowed: Organization,
    final_event: &Envelope<CompletionRecorded>,
) -> JetStream {
    let port = std::env::var("INVENTORY_PRODUCTION_TEST_NATS_PORT")
        .expect("disposable loopback JetStream port")
        .parse()
        .unwrap();
    let jetstream = connect(port).await;
    assert_eq!(
        jetstream
            .operations()
            .query_account()
            .await
            .unwrap()
            .streams,
        0
    );
    let (stream_name, subject) = binding(allowed).unwrap();
    use crate::dispatch::fact::StockPosted;
    let dispatch_result = StockPosted::ROUTE
        .subject(1, Scope::Tenant(allowed.tenant), 1)
        .unwrap();
    let stream = jetstream
        .operations()
        .create_stream(stream::Config {
            name: stream_name.into(),
            subjects: vec![subject.clone(), dispatch_result],
            storage: stream::StorageType::Memory,
            max_messages: 8,
            max_message_size: 8192,
            max_age: Duration::from_secs(120),
            duplicate_window: Duration::from_secs(120),
            ..Default::default()
        })
        .await
        .unwrap();
    stream
        .create_consumer(consumer::pull::Config {
            durable_name: Some(DURABLE.into()),
            filter_subject: subject,
            ack_policy: consumer::AckPolicy::Explicit,
            deliver_policy: consumer::DeliverPolicy::All,
            ack_wait: ACK_WAIT,
            max_ack_pending: 1,
            max_deliver: -1,
            ..Default::default()
        })
        .await
        .unwrap();
    let wrong_tenant = Organization {
        tenant: Uuid::new_v4(),
        ..allowed
    };
    assert!(matches!(
        Receiver::open(store, wrong_tenant, &jetstream).await,
        Err(Failure::InvalidBinding)
    ));

    let mut receiver = Receiver::open(store, allowed, &jetstream).await.unwrap();
    let body = serde_json::to_vec(final_event).unwrap();
    let mut foreign: Envelope<CompletionRecorded> = serde_json::from_slice(&body).unwrap();
    foreign.message_id = Uuid::new_v4();
    foreign.correlation_id = foreign.message_id;
    foreign.organization_id = Some(Uuid::new_v4());
    let foreign_ack = jetstream.publish(&foreign).await.unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Quarantined));
    let quarantine = store.majority_read(QUARANTINE);
    let reference = quarantine.find_one(doc! {"_id": {
        "tenantId": allowed.tenant.to_string(), "organizationId": allowed.organization.to_string(),
        "stream": stream_name, "durable": DURABLE, "sequence": foreign_ack.sequence.to_string(),
    }}).await.unwrap().unwrap();
    assert_eq!(reference.get_str("reason"), Ok("invalid-completion"));
    assert_eq!(reference.len(), 5);

    let posting_selector = doc! {
        "_id.tenantId": allowed.tenant.to_string(), "_id.organizationId": allowed.organization.to_string(),
        "messageId": final_event.message_id.to_string(),
    };
    let postings = store.majority_read(super::super::POSTINGS);
    let original = jetstream.publish(final_event).await.unwrap();
    assert!(
        postings
            .find_one(posting_selector.clone())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(receiver.poll().await, Ok(Poll::Posted));
    let stored = postings
        .find_one(posting_selector.clone())
        .await
        .unwrap()
        .unwrap();
    let durable: consumer::PullConsumer = stream.get_consumer(DURABLE).await.unwrap();
    assert_eq!(
        durable.cached_info().ack_floor.stream_sequence,
        original.sequence
    );
    let wire = stream.get_raw_message(original.sequence).await.unwrap();
    let replay = jetstream.replay::<CompletionRecorded>(&wire).await.unwrap();
    assert_ne!(replay.sequence, original.sequence);
    let replacement = connect(port).await;
    let mut receiver = Receiver::open(reopened, allowed, &replacement)
        .await
        .unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Replayed));
    let durable: consumer::PullConsumer = stream.get_consumer(DURABLE).await.unwrap();
    assert_eq!(
        durable.cached_info().ack_floor.stream_sequence,
        replay.sequence
    );
    assert_eq!(
        postings.find_one(posting_selector).await.unwrap(),
        Some(stored)
    );

    let mut missing: Envelope<CompletionRecorded> = serde_json::from_slice(&body).unwrap();
    missing.message_id = Uuid::new_v4();
    missing.correlation_id = missing.message_id;
    missing.payload.order_id = Uuid::new_v4();
    missing.payload.plan_id = Uuid::new_v4();
    missing.payload.completion_id = Uuid::new_v4();
    missing.payload.run_id = Uuid::new_v4();
    let missing_body = serde_json::to_vec(&missing).unwrap();
    assert_eq!(
        reopened
            .post_production_proof(serde_json::from_slice(&missing_body).unwrap())
            .await,
        Err(StoreFailure::Rejected(Reject::NotFound))
    );
    let _ = jetstream.publish(&missing).await.unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Retry));
    let durable: consumer::PullConsumer = stream.get_consumer(DURABLE).await.unwrap();
    assert_eq!(
        durable.cached_info().ack_floor.stream_sequence,
        replay.sequence
    );
    assert_eq!(quarantine.count_documents(doc! {}).await.unwrap(), 1);
    replacement
}
