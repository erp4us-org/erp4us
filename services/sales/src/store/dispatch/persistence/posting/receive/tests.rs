use super::*;
use crate::store::dispatch::persistence::{Accepted, tests::posting::result};
use erp4us_messaging::Envelope;
use uuid::Uuid;

mod joined;

pub(in crate::store::dispatch::persistence) async fn prove_result_delivery(
    store: &DispatchStore,
    broker: &JetStream,
    saved: &Accepted,
) {
    let request = saved.dispatch.intent.request;
    let allowed = PostingScope {
        tenant: request.line.tenant_id,
        organization: request.line.organization_id,
    };
    let (stream_name, subject) = binding(allowed).unwrap();
    let stream = broker
        .operations()
        .create_stream(stream::Config {
            name: stream_name.into(),
            subjects: vec![subject.clone()],
            storage: stream::StorageType::Memory,
            max_messages: 8,
            max_message_size: 8 * 1024,
            max_age: Duration::from_secs(120),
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
    let wrong_tenant = PostingScope {
        tenant: Uuid::new_v4(),
        ..allowed
    };
    assert!(matches!(
        Receiver::open(store, wrong_tenant, broker).await,
        Err(Failure::InvalidBinding)
    ));

    let mut worker = Receiver::open(store, allowed, broker).await.unwrap();
    let pending = store.by_line(request.line).await.unwrap().unwrap();
    assert!(!pending.command_pending);
    assert!(pending.posting().is_none());
    let posting_id = Uuid::new_v4();
    let fact: Envelope<StockPosted> =
        serde_json::from_value(result(saved, Uuid::new_v4(), posting_id)).unwrap();
    let first = broker.publish(&fact).await.unwrap();
    assert!(
        store
            .by_line(request.line)
            .await
            .unwrap()
            .unwrap()
            .posting()
            .is_none()
    );
    assert_eq!(worker.poll().await, Ok(Poll::Shipped));
    let shipped = store.by_line(request.line).await.unwrap().unwrap();
    assert_eq!(
        shipped.posting(),
        Some((posting_id, fact.timestamp.as_str()))
    );
    assert_eq!(pending.command_body, shipped.command_body);
    assert!(!shipped.command_pending);
    assert_acknowledged(&stream, first.sequence).await;

    let wire = stream.get_raw_message(first.sequence).await.unwrap();
    let replay = broker.replay::<StockPosted>(&wire).await.unwrap();
    let mut worker = Receiver::open(store, allowed, broker).await.unwrap();
    assert_eq!(worker.poll().await, Ok(Poll::Replayed));
    assert_acknowledged(&stream, replay.sequence).await;

    let conflict: Envelope<StockPosted> =
        serde_json::from_value(result(saved, Uuid::new_v4(), Uuid::new_v4())).unwrap();
    let denied = broker.publish(&conflict).await.unwrap();
    assert_eq!(worker.poll().await, Ok(Poll::Quarantined));
    let row = store.db.collection::<Document>(QUARANTINE)
        .find_one(doc! {"_id": {
            "tenant_id": allowed.tenant.to_string(), "organization_id": allowed.organization.to_string(),
            "stream": stream_name, "durable": DURABLE, "sequence": denied.sequence.to_string(),
        }}).read_concern(mongodb::options::ReadConcern::majority()).await.unwrap().unwrap();
    assert_eq!(row.get_str("reason"), Ok("conflicting-dispatch-result"));
    assert_eq!(row.len(), 5);
    assert_eq!(store.by_line(request.line).await.unwrap(), Some(shipped));
}

async fn assert_acknowledged(stream: &stream::Stream, sequence: u64) {
    let durable: consumer::PullConsumer = stream.get_consumer(DURABLE).await.unwrap();
    assert_eq!(durable.cached_info().ack_floor.stream_sequence, sequence);
}
