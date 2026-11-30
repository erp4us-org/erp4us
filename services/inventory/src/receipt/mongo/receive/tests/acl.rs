//! A separate authenticated broker fixture exercises permissions only.
//! It never starts a runtime worker or posts physical stock.

use super::*;
use crate::dispatch::fact::StockPosted;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Access {
    port: String,
    passwords: BTreeMap<String, String>,
}

impl Access {
    async fn connect(&self, role: &str) -> JetStream {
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

fn envelope<T: Contract>(fixture: &str) -> Envelope<T> {
    let fixture: Value = serde_json::from_str(fixture).unwrap();
    serde_json::from_value(fixture["envelope"].clone()).unwrap()
}

async fn pull_and_confirm(
    worker: &JetStream,
    stream_name: &str,
    durable_name: &str,
    expected_subject: &str,
) {
    let stream: stream::Stream<()> = worker
        .operations()
        .get_stream_no_info(stream_name)
        .await
        .unwrap();
    let durable: consumer::PullConsumer = stream.get_consumer(durable_name).await.unwrap();
    let mut messages = durable
        .batch()
        .max_messages(1)
        .expires(PULL_WAIT)
        .messages()
        .await
        .unwrap();
    let delivery = timeout(BROKER_LIMIT, messages.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(delivery.subject.as_str(), expected_subject);
    timeout(BROKER_LIMIT, delivery.double_ack())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable authenticated loopback stock broker"]
async fn stock_roles_only_publish_and_pull_their_exact_routes() {
    let access: Access = serde_json::from_str(
        &std::env::var("INVENTORY_STOCK_BROKER_TEST_ACCESS")
            .expect("disposable authenticated stock broker"),
    )
    .unwrap();
    let admin = access.connect("provisioner").await;
    assert_eq!(admin.operations().query_account().await.unwrap().streams, 0);
    let completion: Envelope<CompletionRecorded> = envelope(include_str!(
        "../../../../../../../contracts/examples/nats/manufacturing-production-run-completion-recorded-v1.json"
    ));
    let command: Envelope<dispatch::ShipComplete> = envelope(include_str!(
        "../../../../../../../contracts/examples/nats/inventory-dispatch-ship-complete-v1.json"
    ));
    let result: Envelope<StockPosted> = envelope(include_str!(
        "../../../../../../../contracts/examples/nats/inventory-dispatch-stock-posted-v1.json"
    ));
    let allowed = Organization {
        tenant: completion.tenant_id.unwrap(),
        organization: completion.organization_id.unwrap(),
    };
    let mut foreign: Envelope<CompletionRecorded> =
        serde_json::from_slice(&serde_json::to_vec(&completion).unwrap()).unwrap();
    foreign.tenant_id = Some(Uuid::new_v4());
    foreign.message_type = foreign.subject().unwrap();
    foreign.message_id = Uuid::new_v4();
    foreign.correlation_id = foreign.message_id;

    let (event_stream, _) = Intake::Production.binding(allowed).unwrap();
    let (command_stream, _) = Intake::Dispatch.binding(allowed).unwrap();
    let events = fixture_durable(
        &admin,
        allowed,
        Intake::Production,
        vec![foreign.message_type.clone(), result.message_type.clone()],
    )
    .await;
    let commands = fixture_durable(&admin, allowed, Intake::Dispatch, Vec::new()).await;
    events
        .create_consumer(consumer::pull::Config {
            durable_name: Some("sales-dispatch-v1".into()),
            filter_subject: result.message_type.clone(),
            ack_policy: consumer::AckPolicy::Explicit,
            ack_wait: ACK_WAIT,
            max_ack_pending: 1,
            ..Default::default()
        })
        .await
        .unwrap();

    let manufacturing = access.connect("manufacturing_completion_relay").await;
    let sales = access.connect("sales_dispatch_relay").await;
    let inventory = access.connect("inventory_dispatch_relay").await;
    // The foreign subject is served by the stream, so failed publication
    // cannot be explained by the absence of a matching stream.
    assert!(manufacturing.publish(&foreign).await.is_err());
    assert!(sales.publish(&completion).await.is_err());
    assert!(inventory.publish(&command).await.is_err());
    assert_eq!(events.get_info().await.unwrap().state.messages, 0);
    assert_eq!(commands.get_info().await.unwrap().state.messages, 0);

    manufacturing.publish(&completion).await.unwrap();
    sales.publish(&command).await.unwrap();
    inventory.publish(&result).await.unwrap();
    let production_worker = access.connect("inventory_production").await;
    let dispatch_worker = access.connect("inventory_dispatch").await;
    let sales_worker = access.connect("sales_dispatch").await;
    pull_and_confirm(
        &production_worker,
        event_stream,
        Intake::Production.durable(),
        &completion.message_type,
    )
    .await;
    pull_and_confirm(
        &dispatch_worker,
        command_stream,
        Intake::Dispatch.durable(),
        &command.message_type,
    )
    .await;
    pull_and_confirm(
        &sales_worker,
        event_stream,
        "sales-dispatch-v1",
        &result.message_type,
    )
    .await;

    let event_stream: stream::Stream<()> = production_worker
        .operations()
        .get_stream_no_info(event_stream)
        .await
        .unwrap();
    assert!(
        event_stream
            .get_consumer::<consumer::pull::Config>("sales-dispatch-v1")
            .await
            .is_err()
    );
    assert!(event_stream.get_raw_message(1).await.is_err());
    assert_eq!(events.get_info().await.unwrap().state.messages, 2);
    assert_eq!(commands.get_info().await.unwrap().state.messages, 1);
}
