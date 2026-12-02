use super::*;
use erp4us_messaging::{ConnectOptions, Connection, Envelope};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::num::NonZeroU16;
use uuid::Uuid;

mod acl;

#[derive(Deserialize)]
pub(in crate::receipt::mongo) struct Access {
    port: String,
    passwords: BTreeMap<String, String>,
}

impl Access {
    pub(in crate::receipt::mongo) fn from_environment() -> Self {
        let access = std::env::var("ERP4US_STOCK_BROKER_TEST_ACCESS")
            .expect("disposable authenticated stock broker");
        serde_json::from_str(&access).expect("parse stock broker test access")
    }

    pub(in crate::receipt::mongo) async fn connect(&self, role: &str) -> JetStream {
        let port: NonZeroU16 = self.port.parse().unwrap();
        Connection::connect(
            &format!("nats://127.0.0.1:{port}"),
            ConnectOptions::with_user_and_password(role.into(), self.passwords[role].clone())
                .custom_inbox_prefix(format!("_INBOX.{role}"))
                .connection_timeout(BROKER_LIMIT)
                .ignore_discovered_servers()
                .max_reconnects(1),
        )
        .await
        .unwrap()
        .jetstream(Duration::from_secs(2))
    }
}

#[test]
fn delay_is_bounded_before_quarantining_an_exhausted_delivery() {
    for (count, seconds) in (1..=4).zip([1, 2, 4, 8]) {
        assert_eq!(retry_delay(count), Some(Duration::from_secs(seconds)));
    }
    for invalid in [0, 5, i64::MAX, i64::MIN] {
        assert_eq!(retry_delay(invalid), None);
    }
    for count in 1..=5 {
        assert_eq!(
            PostingAccess::for_delivery(count),
            PostingAccess::NewOrReplay
        );
    }
    assert_eq!(PostingAccess::for_delivery(6), PostingAccess::ReplayOnly);
}

#[test]
fn live_durable_must_match_the_exact_filter_and_unlimited_broker_delivery() {
    let allowed = Organization {
        tenant: uuid::uuid!("ddcae139-c1e8-47d2-8b48-349cb6f30ce5"),
        organization: uuid::uuid!("3e793fb5-75a7-45f6-8f66-45a58fcec674"),
    };
    for (intake, stream, durable, suffix) in [
        (
            Intake::Production,
            "ERP4US_BUSINESS_EVENTS_V1",
            "inventory-production-v1",
            "manufacturing.event.production-run.completion-recorded.v1",
        ),
        (
            Intake::Dispatch,
            "ERP4US_BUSINESS_COMMANDS_V1",
            "inventory-dispatch-v1",
            "inventory.command.dispatch.ship-complete.v1",
        ),
    ] {
        let expected = format!("v1.business.{}.{suffix}", allowed.tenant);
        assert_eq!(intake.binding(allowed), Ok((stream, expected.clone())));
        assert_eq!(intake.durable(), durable);
        let mut config = consumer::Config {
            durable_name: Some(durable.into()),
            filter_subject: expected.clone(),
            ack_policy: consumer::AckPolicy::Explicit,
            ack_wait: ACK_WAIT,
            max_ack_pending: 1,
            max_deliver: -1,
            ..Default::default()
        };
        assert_eq!(intake.check_config(&config, &expected), Ok(()));
        config.max_deliver = 5;
        assert_eq!(
            intake.check_config(&config, &expected),
            Err(Failure::InvalidBinding)
        );
        config.max_deliver = -1;
        config.filter_subject = format!("v1.business.*.{suffix}");
        assert_eq!(
            intake.check_config(&config, &expected),
            Err(Failure::InvalidBinding)
        );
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
    let intake = Intake::Production;
    let (stream_name, _) = intake.binding(allowed).unwrap();
    let durable_name = intake.durable();
    use crate::dispatch::fact::StockPosted;
    let dispatch_result = StockPosted::ROUTE
        .subject(1, Scope::Tenant(allowed.tenant), 1)
        .unwrap();
    let stream = fixture_durable(&jetstream, allowed, intake, vec![dispatch_result]).await;
    let wrong_tenant = Organization {
        tenant: Uuid::new_v4(),
        ..allowed
    };
    assert!(matches!(
        Receiver::open(store, wrong_tenant, intake, &jetstream).await,
        Err(Failure::InvalidBinding)
    ));

    let mut receiver = Receiver::open(store, allowed, intake, &jetstream)
        .await
        .unwrap();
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
        "stream": stream_name, "durable": durable_name, "sequence": foreign_ack.sequence.to_string(),
    }}).await.unwrap().unwrap();
    assert_eq!(reference.get_str("reason"), Ok("invalid-delivery"));
    assert_eq!(reference.len(), 5);

    let posting_selector = doc! {
        "_id.tenantId": allowed.tenant.to_string(), "_id.organizationId": allowed.organization.to_string(),
        "messageId": final_event.message_id.to_string(),
    };
    let postings = store.majority_read(crate::receipt::mongo::production::POSTINGS);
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
    let durable: consumer::PullConsumer = stream.get_consumer(durable_name).await.unwrap();
    assert_eq!(
        durable.cached_info().ack_floor.stream_sequence,
        original.sequence
    );
    let wire = stream.get_raw_message(original.sequence).await.unwrap();
    let replay = jetstream.replay::<CompletionRecorded>(&wire).await.unwrap();
    assert_ne!(replay.sequence, original.sequence);
    let replacement = connect(port).await;
    let mut receiver = Receiver::open(reopened, allowed, intake, &replacement)
        .await
        .unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Replayed));
    let durable: consumer::PullConsumer = stream.get_consumer(durable_name).await.unwrap();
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
    let durable: consumer::PullConsumer = stream.get_consumer(durable_name).await.unwrap();
    assert_eq!(
        durable.cached_info().ack_floor.stream_sequence,
        replay.sequence
    );
    assert_eq!(quarantine.count_documents(doc! {}).await.unwrap(), 1);
    replacement
}

pub(in crate::receipt::mongo) async fn dispatch_replay(
    store: &Store,
    allowed: Organization,
    jetstream: &JetStream,
    original: &[u8],
    changed: &[u8],
) {
    let intake = Intake::Dispatch;
    let (stream_name, _) = intake.binding(allowed).unwrap();
    let stream = fixture_durable(jetstream, allowed, intake, Vec::new()).await;
    let mut receiver = Receiver::open(store, allowed, intake, jetstream)
        .await
        .unwrap();
    let mut conflict: Value = serde_json::from_slice(changed).unwrap();
    let new_message = Uuid::new_v4();
    conflict["messageId"] = json!(new_message);
    conflict["correlationId"] = json!(new_message);
    let conflict: Envelope<dispatch::ShipComplete> = serde_json::from_value(conflict).unwrap();
    let denied = jetstream.publish(&conflict).await.unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Quarantined));
    let quarantine = store.majority_read(QUARANTINE);
    let reference = quarantine.find_one(doc! {"_id": {
        "tenantId": allowed.tenant.to_string(), "organizationId": allowed.organization.to_string(),
        "stream": stream_name, "durable": intake.durable(), "sequence": denied.sequence.to_string(),
    }}).await.unwrap().unwrap();
    assert_eq!(reference.get_str("reason"), Ok("stock-posting-denied"));
    let saved: Envelope<dispatch::ShipComplete> = serde_json::from_slice(original).unwrap();
    let replay = jetstream.publish(&saved).await.unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Replayed));
    let durable: consumer::PullConsumer = stream.get_consumer(intake.durable()).await.unwrap();
    assert_eq!(
        durable.cached_info().ack_floor.stream_sequence,
        replay.sequence
    );
}

async fn fixture_durable(
    jetstream: &JetStream,
    allowed: Organization,
    intake: Intake,
    mut subjects: Vec<String>,
) -> stream::Stream {
    let (stream_name, subject) = intake.binding(allowed).unwrap();
    subjects.push(subject.clone());
    let stream = jetstream
        .operations()
        .create_stream(stream::Config {
            name: stream_name.into(),
            subjects,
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
            durable_name: Some(intake.durable().into()),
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
    stream
}
