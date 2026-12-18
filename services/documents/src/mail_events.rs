//! Events of company mail, for the process chronicle and other consumers.
//!
//! `documents.event.mail.{received,matched,assigned,done,deleted}.v1` carry the mail, the
//! records it belongs to and where each came from, in a provenance shape (`sourceKind: mail`,
//! `mailId`, `matchSource`). Each event is appended to the mail's own outbox in the same write
//! as the change; `documents relay` publishes them in order with the persisted message ID and
//! marks one sent only after the broker acknowledged it. Mail text never leaves in an event.
use crate::{mail::Purpose, mail_match::MailReference};
use erp4us_messaging::{
    Actor, ConnectOptions, Connection, Contract, Delivery, Envelope, Error, JetStream, Kind, Layer,
    Route, TenantScope, Version,
};
use mongodb::{
    Collection,
    bson::{self, DateTime, Document, doc},
};
use serde::{Deserialize, Serialize};
use std::{io, time::Duration};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const STREAM: &str = "ERP4US_BUSINESS_EVENTS_V1";
const SOURCE: &str = "erp4us.documents";
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(5);

/// One record the mail belongs to, with how it was found.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct EventReference {
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) number: Option<String>,
    pub(crate) source: String,
    pub(crate) confidence: String,
}

/// Where a fact came from, in the shape the process chronicle reads for every source.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Provenance {
    /// Always `mail` here; other sources are documents, bills of material or a person's input.
    pub(crate) source_kind: String,
    pub(crate) mail_id: Uuid,
    /// How the strongest reference was found: thread, number, sender, person, e_invoice or sent.
    #[serde(default)]
    pub(crate) match_source: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct EventWork {
    pub(crate) state: String,
    pub(crate) priority: String,
    pub(crate) purpose: Purpose,
}

/// The payload of every mail event.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MailFact {
    pub(crate) mail_id: Uuid,
    pub(crate) direction: String,
    #[serde(default)]
    pub(crate) mailbox_id: Option<String>,
    pub(crate) message_id: String,
    pub(crate) references: Vec<EventReference>,
    #[serde(default)]
    pub(crate) work: Option<EventWork>,
    pub(crate) provenance: Provenance,
}

impl MailFact {
    fn valid(&self) -> bool {
        !self.mail_id.is_nil()
            && self.provenance.mail_id == self.mail_id
            && self.provenance.source_kind == "mail"
            && matches!(self.direction.as_str(), "inbound" | "outbound")
            && (1..=260).contains(&self.message_id.len())
            && self.references.len() <= 40
            && self
                .references
                .iter()
                .all(|reference| crate::model::valid_kind(&reference.kind))
    }
}

pub(crate) fn event_references(references: &[MailReference]) -> Vec<EventReference> {
    let name = |value: serde_json::Result<serde_json::Value>| {
        value
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    references
        .iter()
        .map(|reference| EventReference {
            kind: reference.kind.clone(),
            id: reference.id,
            number: reference.number.clone(),
            source: name(serde_json::to_value(reference.source)),
            confidence: name(serde_json::to_value(reference.confidence)),
        })
        .collect()
}

macro_rules! mail_event {
    ($name:ident, $action:literal) => {
        #[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
        #[serde(transparent)]
        pub(crate) struct $name(pub(crate) MailFact);

        impl Contract for $name {
            const ROUTE: Route<'static> = Route {
                layer: Layer::Business,
                domain: "documents",
                kind: Kind::Event,
                resource: "mail",
                action: $action,
            };
            const SCHEMA_VERSION: &'static str = "1.0.0";
            const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
            const SCHEMA_SUPPORT: &'static str = "=1.0.0";
            const DELIVERY: Delivery = Delivery::JetStream(STREAM);

            fn validate(&self) -> Result<(), Error> {
                if self.0.valid() {
                    Ok(())
                } else {
                    Err(Error::InvalidEnvelope(concat!("mail ", $action)))
                }
            }
        }
    };
}

mail_event!(MailReceived, "received");
mail_event!(MailMatched, "matched");
mail_event!(MailAssigned, "assigned");
mail_event!(MailDone, "done");
mail_event!(MailDeleted, "deleted");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Received,
    Matched,
    Assigned,
    Done,
    Deleted,
}

/// One event in a mail's outbox.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutboxEvent {
    pub(crate) message_id: String,
    pub(crate) action: String,
    pub(crate) envelope_json: String,
    pub(crate) pending: bool,
}

fn envelope<T: Contract>(
    payload: T,
    tenant: Uuid,
    organization: Uuid,
    actor: Option<Uuid>,
) -> Result<Envelope<T>, Error> {
    Envelope::tenant(
        payload,
        TenantScope {
            tenant_id: tenant,
            organization_id: Some(organization),
            actor: actor.map_or_else(|| Actor::service("documents"), Actor::user),
        },
        Version::new(1, 0, 0),
        SOURCE,
        Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| Error::InvalidContract)?,
    )
}

/// The outbox entry for `action`, or `None` (logged) if the fact does not validate; the change
/// itself is never refused for its event.
pub(crate) fn outbox(
    action: Action,
    fact: MailFact,
    tenant: Uuid,
    organization: Uuid,
    actor: Option<Uuid>,
) -> Option<OutboxEvent> {
    fn entry<T: Contract>(name: &str, event: Result<Envelope<T>, Error>) -> Option<OutboxEvent> {
        let event = event.ok()?;
        Some(OutboxEvent {
            message_id: event.message_id.to_string(),
            action: name.into(),
            envelope_json: serde_json::to_string(&event).ok()?,
            pending: true,
        })
    }
    let built = match action {
        Action::Received => entry(
            "received",
            envelope(MailReceived(fact), tenant, organization, actor),
        ),
        Action::Matched => entry(
            "matched",
            envelope(MailMatched(fact), tenant, organization, actor),
        ),
        Action::Assigned => entry(
            "assigned",
            envelope(MailAssigned(fact), tenant, organization, actor),
        ),
        Action::Done => entry(
            "done",
            envelope(MailDone(fact), tenant, organization, actor),
        ),
        Action::Deleted => entry(
            "deleted",
            envelope(MailDeleted(fact), tenant, organization, actor),
        ),
    };
    if built.is_none() {
        tracing::warn!("A mail event could not be built");
    }
    built
}

pub(crate) fn to_bson(event: &OutboxEvent) -> Option<Document> {
    bson::to_raw_document_buf(event)
        .ok()
        .and_then(|raw| Document::try_from(raw.as_ref()).ok())
}

async fn publish(jetstream: &JetStream, event: &OutboxEvent) -> Result<(), Error> {
    fn decode<T: Contract>(json: &str) -> Result<Envelope<T>, Error> {
        let event: Envelope<T> = serde_json::from_str(json).map_err(Error::Deserialize)?;
        event.validate()?;
        Ok(event)
    }
    let json = event.envelope_json.as_str();
    match event.action.as_str() {
        "received" => jetstream
            .publish(&decode::<MailReceived>(json)?)
            .await
            .map(drop),
        "matched" => jetstream
            .publish(&decode::<MailMatched>(json)?)
            .await
            .map(drop),
        "assigned" => jetstream
            .publish(&decode::<MailAssigned>(json)?)
            .await
            .map(drop),
        "done" => jetstream
            .publish(&decode::<MailDone>(json)?)
            .await
            .map(drop),
        "deleted" => jetstream
            .publish(&decode::<MailDeleted>(json)?)
            .await
            .map(drop),
        _ => Err(Error::InvalidEnvelope("documents mail event")),
    }
}

#[derive(Deserialize)]
struct Pending {
    #[serde(rename = "_id")]
    id: String,
    events: Vec<OutboxEvent>,
}

/// Publishes the mail outbox of every company; each event goes to its own tenant's subject.
pub(crate) async fn relay(messages: Collection<Document>) -> io::Result<()> {
    let password = std::env::var("NATS_PASSWORD")
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::other("Missing NATS_PASSWORD"))?;
    let url = std::env::var("NATS_URL")
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::other("Missing NATS_URL"))?;
    let options = ConnectOptions::with_user_and_password("documents_relay".into(), password)
        .custom_inbox_prefix("_INBOX.documents-relay")
        .connection_timeout(Duration::from_secs(3))
        .retry_on_initial_connect();
    let broker = Connection::connect(&url, options)
        .await
        .map_err(|_| io::Error::other("Documents broker unavailable"))?;
    let jetstream = broker.jetstream(PUBLISH_TIMEOUT);
    let pending = messages.clone_with_type::<Pending>();
    let idle = Duration::from_millis(500);
    let mut backoff = idle;
    loop {
        let result: Result<bool, &'static str> = async {
            let Some(mail) = pending
                .find_one(doc! { "events.pending": true })
                .projection(doc! { "_id": 1, "events": 1 })
                .sort(doc! { "created_at": 1 })
                .await
                .map_err(|_| "read")?
            else {
                return Ok(false);
            };
            let Some(event) = mail.events.iter().find(|event| event.pending) else {
                return Ok(false);
            };
            timeout(PUBLISH_TIMEOUT, publish(&jetstream, event))
                .await
                .map_err(|_| "timeout")?
                .map_err(|_| "publish")?;
            messages
                .update_one(
                    doc! {
                        "_id": &mail.id,
                        "events": { "$elemMatch": { "messageId": &event.message_id, "pending": true } },
                    },
                    doc! { "$set": { "events.$.pending": false, "events.$.publishedAt": DateTime::now() } },
                )
                .await
                .map_err(|_| "mark")?;
            Ok(true)
        }
        .await;
        match result {
            Ok(true) => backoff = idle,
            Ok(false) => {
                backoff = idle;
                sleep(idle).await;
            }
            Err(stage) => {
                tracing::warn!(stage, "Documents mail outbox pending; backing off");
                sleep(backoff).await;
                backoff = (backoff * 2).min(PUBLISH_TIMEOUT);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail_match::{Confidence, Source};

    #[test]
    fn builds_a_tenant_event_with_provenance() {
        let (tenant, organization, mail) =
            (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let fact = MailFact {
            mail_id: mail,
            direction: "inbound".into(),
            mailbox_id: Some("default".into()),
            message_id: "ab-4711@supplier.example".into(),
            references: event_references(&[MailReference {
                kind: "order-purchase-order".into(),
                id: Some(Uuid::from_u128(7)),
                number: Some("PO-00000007".into()),
                source: Source::Thread,
                confidence: Confidence::High,
            }]),
            work: None,
            provenance: Provenance {
                source_kind: "mail".into(),
                mail_id: mail,
                match_source: Some("thread".into()),
            },
        };
        let event =
            outbox(Action::Matched, fact.clone(), tenant, organization, None).expect("event");
        let envelope: Envelope<MailMatched> =
            serde_json::from_str(&event.envelope_json).expect("envelope");
        assert_eq!(
            envelope.message_type,
            format!("v1.business.{tenant}.documents.event.mail.matched.v1")
        );
        assert_eq!(envelope.organization_id, Some(organization));
        assert_eq!(envelope.payload.0.references[0].source, "thread");
        let json: serde_json::Value = serde_json::from_str(&event.envelope_json).expect("json");
        assert_eq!(json["payload"]["provenance"]["sourceKind"], "mail");
        let broken = MailFact {
            provenance: Provenance {
                mail_id: Uuid::from_u128(9),
                ..fact.provenance.clone()
            },
            ..fact
        };
        assert!(outbox(Action::Done, broken, tenant, organization, None).is_none());
    }
}
