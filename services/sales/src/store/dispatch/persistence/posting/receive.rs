//! Sales pull adapter for the scoped, pre-created result durable.

use super::{DB_LIMIT, DispatchStore, PostingScope, ResultOutcome, ResultReject, StockPosted};
use erp4us_messaging::{AckKind, Contract, Delivery, JetStream, Scope, consumer, stream};
use futures_util::StreamExt;
use mongodb::{
    bson::{DateTime, Document, doc},
    options::{Acknowledgment, WriteConcern},
};
use std::time::Duration;
use tokio::time::timeout;
#[cfg(feature = "preview-execution-proof")]
use uuid::Uuid;

const DURABLE: &str = "sales-dispatch-v1";
const QUARANTINE: &str = "dispatch_result_quarantine";
const ACK_WAIT: Duration = Duration::from_secs(30);
const PULL_WAIT: Duration = Duration::from_secs(2);
const BROKER_LIMIT: Duration = Duration::from_secs(5);
const RETRY: [u64; 4] = [1, 2, 4, 8];

#[derive(Debug, PartialEq, Eq)]
enum Poll {
    Idle,
    Shipped,
    Replayed,
    Retry,
    Quarantined,
}

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    InvalidBinding,
    BrokerUnavailable,
    QuarantineUnavailable,
}

struct Receiver<'a> {
    store: &'a DispatchStore,
    allowed: PostingScope,
    stream_name: &'static str,
    consumer: consumer::PullConsumer,
}

fn binding(allowed: PostingScope) -> Result<(&'static str, String), Failure> {
    if allowed.tenant.is_nil() || allowed.organization.is_nil() {
        return Err(Failure::InvalidBinding);
    }
    let Delivery::JetStream(stream) = StockPosted::DELIVERY else {
        return Err(Failure::InvalidBinding);
    };
    let subject = StockPosted::ROUTE
        .subject(1, Scope::Tenant(allowed.tenant), 1)
        .map_err(|_| Failure::InvalidBinding)?;
    Ok((stream, subject))
}

fn check_binding(info: &consumer::Info, stream: &str, subject: &str) -> Result<(), Failure> {
    let config = &info.config;
    if info.stream_name != stream
        || info.name != DURABLE
        || config.durable_name.as_deref() != Some(DURABLE)
        || config.deliver_subject.is_some()
        || config.filter_subject != subject
        || !config.filter_subjects.is_empty()
        || config.ack_policy != consumer::AckPolicy::Explicit
        || config.deliver_policy != consumer::DeliverPolicy::All
        || config.ack_wait != ACK_WAIT
        || config.max_ack_pending != 1
        || config.max_deliver != -1
        || !config.backoff.is_empty()
        || config.headers_only
    {
        return Err(Failure::InvalidBinding);
    }
    Ok(())
}

impl<'a> Receiver<'a> {
    /// The reviewed worker connection must be allowed to pull only this
    /// durable. The owner receiver also validates the organization and result.
    async fn open(
        store: &'a DispatchStore,
        allowed: PostingScope,
        broker: &JetStream,
    ) -> Result<Self, Failure> {
        let (stream_name, expected) = binding(allowed)?;
        let consumer: consumer::PullConsumer = timeout(BROKER_LIMIT, async {
            let stream: stream::Stream<()> = broker
                .operations()
                .get_stream_no_info(stream_name)
                .await
                .ok()?;
            stream.get_consumer(DURABLE).await.ok()
        })
        .await
        .ok()
        .flatten()
        .ok_or(Failure::BrokerUnavailable)?;
        check_binding(consumer.cached_info(), stream_name, &expected)?;
        Ok(Self {
            store,
            allowed,
            stream_name,
            consumer,
        })
    }

    async fn poll(&mut self) -> Result<Poll, Failure> {
        let delivery = timeout(BROKER_LIMIT, async {
            let mut batch = self
                .consumer
                .batch()
                .max_messages(1)
                .expires(PULL_WAIT)
                .messages()
                .await
                .map_err(|_| Failure::BrokerUnavailable)?;
            batch
                .next()
                .await
                .transpose()
                .map_err(|_| Failure::BrokerUnavailable)
        })
        .await
        .map_err(|_| Failure::BrokerUnavailable)??;
        let Some(message) = delivery else {
            return Ok(Poll::Idle);
        };
        let info = message.info().map_err(|_| Failure::InvalidBinding)?;
        if info.stream != self.stream_name
            || info.consumer != DURABLE
            || info.stream_sequence == 0
            || info.delivered < 1
        {
            return Err(Failure::InvalidBinding);
        }
        let outcome = if info.delivered > 1 + RETRY.len() as i64 {
            // A failed quarantine write or terminal ACK must not give an
            // exhausted delivery a new chance to advance a shipment.
            Err(ResultReject::Unavailable)
        } else {
            match &message.headers {
                Some(headers) => {
                    self.store
                        .apply_result(
                            self.allowed,
                            message.subject.as_str(),
                            headers,
                            &message.payload,
                        )
                        .await
                }
                None => Err(ResultReject::InvalidResult),
            }
        };
        let reason = match outcome {
            Ok(effect) => {
                timeout(BROKER_LIMIT, message.double_ack())
                    .await
                    .map_err(|_| Failure::BrokerUnavailable)?
                    .map_err(|_| Failure::BrokerUnavailable)?;
                return Ok(match effect {
                    ResultOutcome::Shipped => Poll::Shipped,
                    ResultOutcome::Replay => Poll::Replayed,
                });
            }
            Err(ResultReject::Unavailable | ResultReject::DispatchNotFound) => {
                let delay = usize::try_from(info.delivered - 1)
                    .ok()
                    .and_then(|index| RETRY.get(index));
                if let Some(&seconds) = delay {
                    timeout(
                        BROKER_LIMIT,
                        message.ack_with(AckKind::Nak(Some(Duration::from_secs(seconds)))),
                    )
                    .await
                    .map_err(|_| Failure::BrokerUnavailable)?
                    .map_err(|_| Failure::BrokerUnavailable)?;
                    return Ok(Poll::Retry);
                }
                "dispatch-result-retry-exhausted"
            }
            Err(ResultReject::InvalidResult) => "invalid-dispatch-result",
            Err(ResultReject::Conflict) => "conflicting-dispatch-result",
        };
        self.quarantine(info.stream_sequence, info.delivered, reason)
            .await?;
        timeout(BROKER_LIMIT, message.ack_with(AckKind::Term))
            .await
            .map_err(|_| Failure::BrokerUnavailable)?
            .map_err(|_| Failure::BrokerUnavailable)?;
        Ok(Poll::Quarantined)
    }

    async fn quarantine(
        &self,
        sequence: u64,
        deliveries: i64,
        reason: &'static str,
    ) -> Result<(), Failure> {
        let key = doc! {
            "tenant_id": self.allowed.tenant.to_string(), "organization_id": self.allowed.organization.to_string(),
            "stream": self.stream_name, "durable": DURABLE, "sequence": sequence.to_string(),
        };
        let quarantine = self.store.db.collection::<Document>(QUARANTINE);
        timeout(DB_LIMIT, async {
            quarantine.update_one(doc! {"_id": key}, doc! {"$setOnInsert": {
                "schema_version": 1, "delivery_count": deliveries, "reason": reason, "recorded_at": DateTime::now(),
            }})
            .upsert(true)
            .write_concern(WriteConcern::builder().w(Acknowledgment::Majority).w_timeout(DB_LIMIT).build())
            .await
        }).await.map_err(|_| Failure::QuarantineUnavailable)?
            .map_err(|_| Failure::QuarantineUnavailable)?;
        Ok(())
    }
}

#[cfg(feature = "preview-execution-proof")]
fn preview_scope(organization: Uuid) -> PostingScope {
    PostingScope {
        tenant: crate::preview::TENANT,
        organization,
    }
}

#[cfg(feature = "preview-execution-proof")]
pub(crate) async fn provision(organization: Uuid) -> std::io::Result<()> {
    use std::io;

    let provision = |stage| {
        io::Error::other(format!(
            "Could not provision Sales result durable: {stage:?}"
        ))
    };
    let (stream_name, subject) = binding(preview_scope(organization)).map_err(provision)?;
    let broker = crate::preview::connect("provisioner").await?;
    timeout(BROKER_LIMIT, async {
        let stream = broker
            .operations()
            .get_stream(stream_name)
            .await
            .map_err(|_| Failure::BrokerUnavailable)?;
        if stream.cached_info().config.storage != stream::StorageType::File {
            return Err(Failure::InvalidBinding);
        }
        let durable = stream
            .get_or_create_consumer(
                DURABLE,
                consumer::pull::Config {
                    durable_name: Some(DURABLE.into()),
                    filter_subject: subject.clone(),
                    ack_policy: consumer::AckPolicy::Explicit,
                    deliver_policy: consumer::DeliverPolicy::All,
                    ack_wait: ACK_WAIT,
                    max_ack_pending: 1,
                    max_deliver: -1,
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| Failure::BrokerUnavailable)?;
        check_binding(durable.cached_info(), stream_name, &subject)
    })
    .await
    .map_err(|_| provision(Failure::BrokerUnavailable))?
    .map_err(provision)
}

#[cfg(feature = "preview-execution-proof")]
pub(in crate::store::dispatch) async fn run(
    store: &DispatchStore,
    organization: Uuid,
) -> std::io::Result<()> {
    use std::io;
    use tokio::time::sleep;

    let broker = crate::preview::connect("sales_dispatch").await?;
    let mut receiver = Receiver::open(store, preview_scope(organization), &broker)
        .await
        .map_err(|_| io::Error::other("Could not attach to Sales result durable"))?;
    let idle = Duration::from_millis(300);
    let mut backoff = idle;
    loop {
        match receiver.poll().await {
            Ok(Poll::Quarantined) => {
                backoff = idle;
                tracing::warn!("Sales dispatch result quarantined");
            }
            Ok(_) => backoff = idle,
            Err(stage) => {
                tracing::warn!(?stage, "Sales dispatch result not confirmed; backing off");
                sleep(backoff).await;
                backoff = (backoff * 2).min(BROKER_LIMIT);
            }
        }
    }
}

#[cfg(test)]
pub(in crate::store::dispatch::persistence) mod tests;
