//! Pull adapter. The caller must supply the already authorized
//! connection for the exact pre-created durable. The wire actor is attribution.

use super::{
    DB_LIMIT, Failure as StoreFailure, Organization, Reject, SCHEMA, Store, dispatch::Outcome,
    majority_write, production::ResultOfPosting,
};
use crate::{dispatch, production_wire::CompletionRecorded};
use erp4us_messaging::{
    AckKind, Contract, Delivery, HeaderMap, JetStream, Scope, consumer, stream,
};
use futures_util::StreamExt;
use mongodb::bson::{DateTime, Document, doc};
use std::time::Duration;
use tokio::time::timeout;

const QUARANTINE: &str = "stock_delivery_quarantine";
const ACK_WAIT: Duration = Duration::from_secs(30);
const PULL_WAIT: Duration = Duration::from_secs(2);
const BROKER_LIMIT: Duration = Duration::from_secs(5);
const RETRY_DELAYS: [u64; 4] = [1, 2, 4, 8];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PostingAccess {
    NewOrReplay,
    ReplayOnly,
}

impl PostingAccess {
    fn for_delivery(deliveries: i64) -> Self {
        if deliveries > 1 + RETRY_DELAYS.len() as i64 {
            Self::ReplayOnly
        } else {
            Self::NewOrReplay
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::receipt) enum Poll {
    Idle,
    Posted,
    Replayed,
    Retry,
    Quarantined,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::receipt) enum Failure {
    InvalidBinding,
    BrokerUnavailable,
    QuarantineUnavailable,
}

pub(in crate::receipt) struct Receiver<'a> {
    store: &'a Store,
    allowed: Organization,
    intake: Intake,
    stream_name: &'static str,
    consumer: consumer::PullConsumer,
}

#[derive(Clone, Copy)]
pub(in crate::receipt) enum Intake {
    Production,
    Dispatch,
}

impl Intake {
    fn durable(self) -> &'static str {
        match self {
            Self::Production => "inventory-production-v1",
            Self::Dispatch => "inventory-dispatch-v1",
        }
    }

    fn binding(self, scope: Organization) -> Result<(&'static str, String), Failure> {
        match self {
            Self::Production => binding::<CompletionRecorded>(scope),
            Self::Dispatch => binding::<dispatch::ShipComplete>(scope),
        }
    }

    fn check_config(self, config: &consumer::Config, subject: &str) -> Result<(), Failure> {
        if config.durable_name.as_deref() != Some(self.durable())
            || config.filter_subject != subject
            || !config.filter_subjects.is_empty()
            || config.deliver_subject.is_some()
            || config.ack_policy != consumer::AckPolicy::Explicit
            || config.deliver_policy != consumer::DeliverPolicy::All
            || config.replay_policy != consumer::ReplayPolicy::Instant
            || config.ack_wait != ACK_WAIT
            || config.max_ack_pending != 1
            || config.max_deliver != -1
            || !config.inactive_threshold.is_zero()
            || !config.backoff.is_empty()
        {
            return Err(Failure::InvalidBinding);
        }
        Ok(())
    }

    #[cfg(feature = "preview-execution-proof")]
    pub(in crate::receipt) async fn provision(
        self,
        scope: Organization,
        jetstream: &JetStream,
    ) -> Result<(), Failure> {
        let (stream_name, subject) = self.binding(scope)?;
        timeout(BROKER_LIMIT, async {
            let stream = jetstream
                .operations()
                .get_stream(stream_name)
                .await
                .map_err(|_| Failure::BrokerUnavailable)?;
            if stream.cached_info().config.storage != stream::StorageType::File {
                return Err(Failure::InvalidBinding);
            }
            let durable = self.durable();
            let consumer = stream
                .get_or_create_consumer(
                    durable,
                    consumer::pull::Config {
                        durable_name: Some(durable.into()),
                        filter_subject: subject.clone(),
                        deliver_policy: consumer::DeliverPolicy::All,
                        ack_policy: consumer::AckPolicy::Explicit,
                        ack_wait: ACK_WAIT,
                        max_ack_pending: 1,
                        max_deliver: -1,
                        ..Default::default()
                    },
                )
                .await
                .map_err(|_| Failure::BrokerUnavailable)?;
            self.check_config(&consumer.cached_info().config, &subject)
        })
        .await
        .map_err(|_| Failure::BrokerUnavailable)?
    }

    async fn post(
        self,
        store: &Store,
        allowed: Organization,
        subject: &str,
        headers: &HeaderMap,
        body: &[u8],
        posting_access: PostingAccess,
    ) -> Result<Poll, StoreFailure> {
        match self {
            Self::Production => store
                .post_production_delivery(allowed, subject, headers, body, posting_access)
                .await
                .map(|result| match result {
                    ResultOfPosting::Created(_) => Poll::Posted,
                    ResultOfPosting::Replay(_) => Poll::Replayed,
                }),
            Self::Dispatch => {
                let allowed = dispatch::Organization {
                    tenant: allowed.tenant,
                    organization: allowed.organization,
                };
                store
                    .post_dispatch_delivery(allowed, subject, headers, body, posting_access)
                    .await
                    .map(|result| match result {
                        Outcome::Posted(_) => Poll::Posted,
                        Outcome::Replay(_) => Poll::Replayed,
                    })
            }
        }
    }
}

fn binding<T: Contract>(scope: Organization) -> Result<(&'static str, String), Failure> {
    if scope.tenant.is_nil() || scope.organization.is_nil() {
        return Err(Failure::InvalidBinding);
    }
    let Delivery::JetStream(stream) = T::DELIVERY else {
        return Err(Failure::InvalidBinding);
    };
    let subject = T::ROUTE
        .subject(1, Scope::Tenant(scope.tenant), 1)
        .map_err(|_| Failure::InvalidBinding)?;
    Ok((stream, subject))
}

impl<'a> Receiver<'a> {
    pub(in crate::receipt) async fn open(
        store: &'a Store,
        allowed: Organization,
        intake: Intake,
        jetstream: &JetStream,
    ) -> Result<Self, Failure> {
        let (stream_name, subject) = intake.binding(allowed)?;
        let durable = intake.durable();
        let consumer: consumer::PullConsumer = timeout(BROKER_LIMIT, async {
            let stream: stream::Stream<()> = jetstream
                .operations()
                .get_stream_no_info(stream_name)
                .await
                .ok()?;
            stream.get_consumer(durable).await.ok()
        })
        .await
        .ok()
        .flatten()
        .ok_or(Failure::BrokerUnavailable)?;
        intake.check_config(&consumer.cached_info().config, &subject)?;
        Ok(Self {
            store,
            allowed,
            intake,
            stream_name,
            consumer,
        })
    }

    pub(in crate::receipt) async fn poll(&mut self) -> Result<Poll, Failure> {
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
            || info.consumer != self.intake.durable()
            || info.stream_sequence == 0
            || info.delivered < 1
        {
            return Err(Failure::InvalidBinding);
        }
        let terminate = || async {
            timeout(BROKER_LIMIT, message.ack_with(AckKind::Term))
                .await
                .map_err(|_| Failure::BrokerUnavailable)?
                .map_err(|_| Failure::BrokerUnavailable)?;
            Ok(Poll::Quarantined)
        };
        let key = self.quarantine_key(info.stream_sequence);
        if self.is_quarantined(&key).await? {
            return terminate().await;
        }
        let result = match &message.headers {
            Some(headers) => {
                self.intake
                    .post(
                        self.store,
                        self.allowed,
                        message.subject.as_str(),
                        headers,
                        &message.payload,
                        PostingAccess::for_delivery(info.delivered),
                    )
                    .await
            }
            None => Err(StoreFailure::Rejected(Reject::InvalidSource)),
        };
        let reason = match result {
            Ok(posting) => {
                timeout(BROKER_LIMIT, message.double_ack())
                    .await
                    .map_err(|_| Failure::BrokerUnavailable)?
                    .map_err(|_| Failure::BrokerUnavailable)?;
                return Ok(posting);
            }
            Err(StoreFailure::Unavailable | StoreFailure::Rejected(Reject::NotFound)) => {
                if let Some(seconds) = retry_delay(info.delivered) {
                    timeout(BROKER_LIMIT, message.ack_with(AckKind::Nak(Some(seconds))))
                        .await
                        .map_err(|_| Failure::BrokerUnavailable)?
                        .map_err(|_| Failure::BrokerUnavailable)?;
                    return Ok(Poll::Retry);
                }
                "posting-retry-exhausted"
            }
            Err(StoreFailure::Rejected(Reject::InvalidSource)) => "invalid-delivery",
            Err(StoreFailure::Rejected(_)) => "stock-posting-denied",
        };
        self.quarantine(key, info.delivered, reason).await?;
        terminate().await
    }

    fn quarantine_key(&self, sequence: u64) -> Document {
        doc! {
            "tenantId": self.allowed.tenant.to_string(), "organizationId": self.allowed.organization.to_string(),
            "stream": self.stream_name, "durable": self.intake.durable(), "sequence": sequence.to_string(),
        }
    }

    async fn is_quarantined(&self, key: &Document) -> Result<bool, Failure> {
        let collection = self.store.majority_read(QUARANTINE);
        timeout(
            DB_LIMIT,
            collection
                .find_one(doc! {"_id": key})
                .projection(doc! {"_id": 1}),
        )
        .await
        .map_err(|_| Failure::QuarantineUnavailable)?
        .map(|found| found.is_some())
        .map_err(|_| Failure::QuarantineUnavailable)
    }

    async fn quarantine(
        &self,
        key: Document,
        deliveries: i64,
        reason: &'static str,
    ) -> Result<(), Failure> {
        timeout(DB_LIMIT, self.store.db.collection::<Document>(QUARANTINE)
            .update_one(doc! {"_id": key}, doc! {"$setOnInsert": {
                "schemaVersion": SCHEMA, "deliveryCount": deliveries, "reason": reason, "recordedAt": DateTime::now(),
            }})
            .upsert(true).write_concern(majority_write()))
            .await.map_err(|_| Failure::QuarantineUnavailable)?
            .map_err(|_| Failure::QuarantineUnavailable)?;
        Ok(())
    }
}

fn retry_delay(deliveries: i64) -> Option<Duration> {
    let index = usize::try_from(deliveries.checked_sub(1)?).ok()?;
    RETRY_DELAYS.get(index).copied().map(Duration::from_secs)
}

#[cfg(test)]
pub(in crate::receipt::mongo) mod tests;
