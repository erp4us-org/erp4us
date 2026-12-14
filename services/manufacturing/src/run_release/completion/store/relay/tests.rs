use super::*;
use crate::run_release::{
    Release,
    completion::{
        fact::ActorKind,
        store::{Outcome, tests::establish_fixture},
        tests::{command, measured, release},
    },
    store::tests::fixture_options,
};
use erp4us_messaging::{ConnectOptions, Connection, Contract, Delivery, stream};
use mongodb::{
    Client,
    event::{EventHandler, command::CommandEvent},
};
use std::{num::NonZeroU16, sync::Arc};
use tokio::sync::Notify;

async fn connect() -> JetStream {
    let port: NonZeroU16 = std::env::var("MANUFACTURING_COMPLETION_TEST_NATS_PORT")
        .expect("disposable loopback JetStream port")
        .parse()
        .unwrap();
    Connection::connect(
        &format!("nats://127.0.0.1:{port}"),
        ConnectOptions::new()
            .connection_timeout(READ_LIMIT)
            .max_reconnects(1)
            .ignore_discovered_servers(),
    )
    .await
    .unwrap()
    .jetstream(READ_LIMIT)
}

async fn record(store: &Store, fixture: Release, completion_command: u128) -> (Release, Saved) {
    let release = establish_fixture(store, fixture).await.release;
    let mut actuals = measured(&release);
    actuals.command = Uuid::from_u128(completion_command);
    let Outcome::Recorded(saved) = store
        .record(command(&release, actuals).unwrap(), ActorKind::User)
        .await
        .unwrap()
    else {
        panic!("expected a new completion");
    };
    (release, saved)
}

#[tokio::test]
#[ignore = "requires a dedicated loopback test replica set and empty JetStream"]
async fn relay_keeps_pending_until_ack_and_recovers_duplicate_after_restart() {
    let mut options = fixture_options().await;
    let client = Client::with_options(options.clone()).unwrap();
    let store = Store::open(client.default_database().unwrap())
        .await
        .unwrap();
    let jetstream = connect().await;
    assert_eq!(
        jetstream
            .operations()
            .query_account()
            .await
            .unwrap()
            .streams,
        0
    );

    let (original_release, original) = record(&store, release(), 9).await;
    let run = original.actuals.command.run.clone();
    let mut second = release();
    second.intent.run.line = Uuid::from_u128(21);
    second.intent.command = Uuid::from_u128(22);
    let (_, second) = record(&store, second, 19).await;
    let mut foreign_org = release();
    foreign_org.intent.run.organization = Uuid::from_u128(31);
    let (_, foreign_org) = record(&store, foreign_org, 9).await;
    let mut foreign_tenant = release();
    foreign_tenant.intent.run.tenant = Uuid::from_u128(41);
    let (_, foreign_tenant) = record(&store, foreign_tenant, 9).await;

    let relay = Relay::open(&store, run.tenant, run.organization)
        .await
        .unwrap();
    assert_eq!(
        relay.publish_next(&jetstream).await,
        Err(Failure::NotAcknowledged)
    );
    let (pending, event) = relay.next_pending().await.unwrap().unwrap();
    assert_eq!(pending, original);
    let subject = event.subject().unwrap();
    assert_eq!(
        subject,
        format!(
            "v1.business.{}.manufacturing.event.production-run.completion-recorded.v1",
            run.tenant
        )
    );

    let Delivery::JetStream(name) = fact::Recorded::DELIVERY else {
        panic!("expected a durable event");
    };
    let stream = jetstream
        .operations()
        .create_stream(stream::Config {
            name: name.into(),
            subjects: vec![subject.clone()],
            storage: stream::StorageType::Memory,
            max_message_size: 8 * 1024,
            max_messages: 3,
            max_age: Duration::from_secs(120),
            duplicate_window: Duration::from_secs(120),
            ..Default::default()
        })
        .await
        .unwrap();
    let corrupt = store
        .completions
        .update_one(
            doc! {"_id": run_key(&run)},
            doc! {"$set": {"outbox.envelope": "{}"}},
        )
        .await
        .unwrap();
    assert_eq!(corrupt.modified_count, 1);
    assert_eq!(
        relay.publish_next(&jetstream).await,
        Err(Failure::InvalidFact)
    );
    assert_eq!(stream.get_info().await.unwrap().state.messages, 0);
    let repaired = store
        .completions
        .update_one(
            doc! {"_id": run_key(&run)},
            doc! {"$set": {"outbox.envelope": &original.envelope}},
        )
        .await
        .unwrap();
    assert_eq!(repaired.modified_count, 1);

    // Send the selected event but discard the ACK before the relay can mark
    // the outbox, as when the publishing process ends after the broker write.
    let (_, event) = relay.next_pending().await.unwrap().unwrap();
    let _ = jetstream.publish(&event).await.unwrap();
    let wire = stream.get_raw_message(1).await.unwrap();
    assert_eq!(wire.subject.as_str(), subject);
    assert_eq!(wire.payload.as_ref(), original.envelope.as_bytes());
    assert_eq!(
        Envelope::<fact::Recorded>::decode(wire.subject.as_str(), &wire.headers, &wire.payload)
            .unwrap()
            .message_id,
        original.stamp.message
    );

    let replacement = Client::with_options(options.clone()).unwrap();
    let recovered = Store::open(replacement.default_database().unwrap())
        .await
        .unwrap();
    let relay = Relay::open(&recovered, run.tenant, run.organization)
        .await
        .unwrap();
    let replacement_jetstream = connect().await;
    assert_eq!(
        relay.publish_next(&replacement_jetstream).await.unwrap(),
        Some(Published {
            sequence: 1,
            duplicate: true,
            marked: true
        })
    );
    assert_eq!(stream.get_info().await.unwrap().state.messages, 1);
    assert_eq!(
        recovered.by_run(&run).await.unwrap().as_ref(),
        Some(&original)
    );
    assert_eq!(
        recovered
            .record(
                command(&original_release, measured(&original_release)).unwrap(),
                ActorKind::User
            )
            .await
            .unwrap(),
        Outcome::Replay(original)
    );

    // Request shutdown after the second ACK, as MongoDB starts marking the row.
    // The relay must finish that update before returning.
    let shutdown = Arc::new(Notify::new());
    let request_shutdown = shutdown.clone();
    options.command_event_handler = Some(EventHandler::async_callback(move |event| {
        let request_shutdown = request_shutdown.clone();
        Box::pin(async move {
            if matches!(event, CommandEvent::Started(event) if event.command_name == "update") {
                request_shutdown.notify_one();
                tokio::task::yield_now().await;
            }
        })
    }));
    let draining = Client::with_options(options).unwrap();
    let draining_store = Store::open(draining.default_database().unwrap())
        .await
        .unwrap();
    let draining_relay = Relay::open(&draining_store, run.tenant, run.organization)
        .await
        .unwrap();
    timeout(
        READ_LIMIT * 4,
        draining_relay.run(&replacement_jetstream, shutdown.notified()),
    )
    .await
    .expect("relay must stop after finishing its acknowledged update")
    .unwrap();
    let wire = stream.get_raw_message(2).await.unwrap();
    assert_eq!(wire.payload.as_ref(), second.envelope.as_bytes());
    assert_eq!(stream.get_info().await.unwrap().state.messages, 2);
    assert!(draining_relay.next_pending().await.unwrap().is_none());
    for foreign in [foreign_org, foreign_tenant] {
        let row = recovered
            .completions
            .find_one(doc! {"_id": run_key(&foreign.actuals.command.run), "outbox.pending": true})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(super::super::read(&row), Some(foreign));
    }
}
