use super::{
    CODE, DEADLINE, canonical_id,
    store::{Fact, RETENTION, Store},
};
use erp4us_identity::Scope;
use erp4us_messaging::{AckKind, ConnectOptions, Connection, JetStream, consumer, stream};
use erp4us_notifications::{
    Binding, Category, Channel, Details, ParameterValue, Producer, Severity,
};
use futures_util::StreamExt;
use mongodb::bson::DateTime;
use sha2::{Digest, Sha256};
use std::{env, io, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    sync::watch,
    time::{Instant, sleep, timeout},
};

const STREAM: &str = "ERP4US_BUSINESS_EVENTS_V1";
const DURABLE: &str = "workspace-shortage-v1";
const ACK_WAIT: Duration = Duration::from_secs(30);
const RETRY_DELAY: Duration = Duration::from_secs(5);

struct InventoryShortage;

impl Producer for InventoryShortage {
    const DOMAIN: &'static str = "inventory";
    const CHANNEL: Channel = Channel::Business;

    fn accepts(details: &Details) -> bool {
        details.code == CODE
            && details.category == Category::BusinessAlert
            && details.severity == Severity::Warning
            && details.entity.kind == "material-plan"
            && matches!(details.entity.ids.as_slice(), [_, _, plan] if *plan == details.deduplication_key)
            && matches!(details.parameters.as_slice(), [parameter]
                if parameter.name == "uncovered-materials"
                && matches!(parameter.value, ParameterValue::Count(1..=256)))
    }
}

pub(super) struct Config {
    pub producer: Scope,
    url: String,
    password: String,
}

impl Config {
    pub fn load() -> io::Result<Option<Self>> {
        const TENANT: &str = "REGISTRY_SHORTAGE_TENANT_ID";
        const ORGANIZATION: &str = "REGISTRY_SHORTAGE_ORGANIZATION_ID";
        const ACTOR: &str = "REGISTRY_SHORTAGE_PRODUCER_ACTOR_ID";
        fn id(key: &str, value: &str) -> io::Result<uuid::Uuid> {
            canonical_id(value).map_err(|_| io::Error::other(format!("Invalid {key}")))
        }
        // Keep broker settings present even when empty; connection failures are handled
        // by the worker without taking down Registry HTTP.
        fn required(key: &str) -> io::Result<String> {
            env::var(key).map_err(|_| io::Error::other(format!("{key} is required")))
        }
        let tenant = match env::var(TENANT) {
            Ok(value) => id(TENANT, &value)?,
            Err(env::VarError::NotPresent) => return Ok(None),
            Err(_) => return Err(io::Error::other("Invalid REGISTRY_SHORTAGE_TENANT_ID")),
        };
        Ok(Some(Self {
            producer: Scope {
                tenant,
                organization: id(ORGANIZATION, &required(ORGANIZATION)?)?,
                actor: id(ACTOR, &required(ACTOR)?)?,
            },
            url: required("REGISTRY_SHORTAGE_NATS_URL")?,
            password: required("REGISTRY_SHORTAGE_NATS_PASSWORD")?,
        }))
    }
}

pub(super) async fn run(config: Config, store: Store, health: watch::Sender<Option<Instant>>) {
    let Ok(binding) = Binding::<InventoryShortage>::new(config.producer) else {
        tracing::error!(event = "workspace_shortage_binding_invalid");
        return;
    };
    loop {
        let failure = match store.initialize().await {
            Ok(()) => consume(&config, &binding, &store, &health).await,
            Err(_) => "initialize-store",
        };
        health.send_replace(None);
        tracing::warn!(
            event = "workspace_shortage_receiver_unavailable",
            stage = failure
        );
        sleep(RETRY_DELAY).await;
    }
}

async fn consume(
    config: &Config,
    binding: &Binding<InventoryShortage>,
    store: &Store,
    health: &watch::Sender<Option<Instant>>,
) -> &'static str {
    let connection = timeout(
        DEADLINE,
        Connection::connect(
            &config.url,
            ConnectOptions::with_user_and_password(
                "registry_shortage_inbox".into(),
                config.password.clone(),
            )
            .custom_inbox_prefix("_INBOX.registry_shortage_inbox")
            .connection_timeout(DEADLINE)
            .ignore_discovered_servers(),
        ),
    )
    .await;
    let Ok(Ok(connection)) = connection else {
        return "connect";
    };
    let jetstream = connection.jetstream(DEADLINE);
    let result = receive(&jetstream, binding, config.producer, store, health).await;
    health.send_replace(None);
    let _ = timeout(DEADLINE, connection.drain()).await;
    match result {
        Err(stage) => stage,
        Ok(()) => "receive-ended",
    }
}

fn check(info: &consumer::Info, subject: &str) -> Result<(), &'static str> {
    let config = &info.config;
    if info.stream_name != STREAM
        || info.name != DURABLE
        || config.durable_name.as_deref() != Some(DURABLE)
        || config.deliver_subject.is_some()
        || config.filter_subject != subject
        || !config.filter_subjects.is_empty()
        || config.deliver_policy != consumer::DeliverPolicy::All
        || config.ack_policy != consumer::AckPolicy::Explicit
        || config.ack_wait != ACK_WAIT
        || config.max_ack_pending != 1
        || config.max_deliver != -1
        || config.replay_policy != consumer::ReplayPolicy::Instant
        || config.inactive_threshold != Duration::ZERO
        || config.headers_only
        || !config.backoff.is_empty()
    {
        return Err("durable-policy");
    }
    Ok(())
}

async fn receive(
    jetstream: &JetStream,
    binding: &Binding<InventoryShortage>,
    scope: Scope,
    store: &Store,
    health: &watch::Sender<Option<Instant>>,
) -> Result<(), &'static str> {
    let stream: stream::Stream<()> = jetstream
        .operations()
        .get_stream_no_info(STREAM)
        .await
        .map_err(|_| "stream")?;
    let mut durable: consumer::PullConsumer =
        stream.get_consumer(DURABLE).await.map_err(|_| "durable")?;
    check(durable.cached_info(), binding.subject())?;
    loop {
        let delivery = timeout(DEADLINE, async {
            let mut batch = durable
                .batch()
                .max_messages(1)
                .expires(Duration::from_secs(1))
                .messages()
                .await
                .map_err(|_| "pull")?;
            batch.next().await.transpose().map_err(|_| "delivery")
        })
        .await
        .map_err(|_| "pull-timeout")??;
        if let Some(message) = delivery {
            health.send_replace(None);
            let info = message.info().map_err(|_| "delivery-metadata")?;
            if info.stream != STREAM
                || info.consumer != DURABLE
                || info.stream_sequence == 0
                || info.delivered < 1
            {
                return Err("delivery-binding");
            }
            let outcome = project(binding, scope, store, &message, info.stream_sequence).await;
            let retry = outcome.is_err();
            timeout(DEADLINE, async {
                match outcome {
                    Ok(AckKind::Ack) => message.double_ack().await,
                    Ok(kind) => message.ack_with(kind).await,
                    Err(_) => message.ack_with(AckKind::Nak(Some(RETRY_DELAY))).await,
                }
            })
            .await
            .map_err(|_| "ack-timeout")?
            .map_err(|_| "ack")?;
            if retry {
                tracing::warn!(event = "workspace_shortage_persistence_retry");
            }
        } else {
            let info = durable.info().await.map_err(|_| "durable-info")?;
            check(info, binding.subject())?;
            let caught_up = info.num_pending == 0 && info.num_ack_pending == 0;
            health.send_replace(caught_up.then(Instant::now));
        }
    }
}

fn fact(
    binding: &Binding<InventoryShortage>,
    scope: Scope,
    message: &erp4us_messaging::Message,
) -> Result<Option<Fact>, &'static str> {
    let headers = message.headers.as_ref().ok_or("invalid-wire")?;
    let event = binding
        .decode(message.subject.as_str(), headers, &message.payload)
        .map_err(|_| "invalid-binding-or-wire")?;
    let occurred = OffsetDateTime::parse(&event.timestamp, &Rfc3339).map_err(|_| "invalid-time")?;
    let millis = i64::try_from(occurred.unix_timestamp_nanos().div_euclid(1_000_000))
        .map_err(|_| "invalid-time")?;
    let time = DateTime::from_millis(millis);
    let now = DateTime::now();
    if time > now.saturating_add_duration(Duration::from_secs(300)) {
        return Err("future-occurrence");
    }
    let expires_at = time.saturating_add_duration(RETENTION);
    if expires_at <= now {
        return Ok(None);
    }
    let details = event.payload.details();
    let [order, line, plan] = details.entity.ids.as_slice() else {
        return Err("invalid-entity");
    };
    let [parameter] = details.parameters.as_slice() else {
        return Err("invalid-parameter");
    };
    let ParameterValue::Count(uncovered_materials) = parameter.value else {
        return Err("invalid-parameter");
    };
    Ok(Some(Fact {
        tenant_id: scope.tenant.to_string(),
        organization_id: scope.organization.to_string(),
        message_id: event.message_id.to_string(),
        correlation_id: event.correlation_id.to_string(),
        causation_id: event.causation_id.map(|id| id.to_string()),
        occurred_at: event.timestamp,
        expires_at,
        order_id: order.to_string(),
        line_id: line.to_string(),
        plan_id: plan.to_string(),
        uncovered_materials,
        body_sha256: hex::encode(Sha256::digest(&message.payload)),
    }))
}

async fn project(
    binding: &Binding<InventoryShortage>,
    scope: Scope,
    store: &Store,
    message: &erp4us_messaging::Message,
    sequence: u64,
) -> mongodb::error::Result<AckKind> {
    let reason = match fact(binding, scope, message) {
        Ok(Some(fact)) if store.persist(scope, &fact).await? => return Ok(AckKind::Ack),
        Ok(Some(_)) => "conflicting-identity",
        Ok(None) => return Ok(AckKind::Ack),
        Err(reason) => reason,
    };
    store.quarantine(scope, sequence, reason).await?;
    tracing::warn!(event = "workspace_shortage_quarantined", reason);
    Ok(AckKind::Term)
}
