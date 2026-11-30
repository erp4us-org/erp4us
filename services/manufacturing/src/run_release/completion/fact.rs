//! Test-only producer codec. The stored envelope attests to actuals, not
//! Inventory posting. Only the owner-side completion transaction can create it.

use super::{AcceptedActuals, Item, MAX_INPUTS, MAX_PIECES};
use erp4us_messaging::{
    Actor, Contract, Delivery, Envelope, Error, Kind, Layer, Route, Scope, Version,
};
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const SOURCE: &str = "erp4us.manufacturing";
const BODY_LIMIT: usize = 7 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::run_release) enum ActorKind {
    User,
    Service,
    Agent,
}

impl ActorKind {
    fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Service => "service",
            Self::Agent => "agent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::run_release) struct Stamp {
    pub(in crate::run_release) completion: Uuid,
    pub(super) message: Uuid,
    pub(in crate::run_release) at: DateTime,
    pub(super) actor_kind: ActorKind, // Reviewed binding for the verified actor.
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    sku: String,
    #[serde(deserialize_with = "revision")]
    revision: Option<String>,
    pieces: String,
}

fn revision<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Recorded {
    completion_id: Uuid,
    run_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
    plan_id: Uuid,
    sku: String,
    revision: String,
    unit: String,
    output_pieces: String,
    inputs: Vec<Input>,
}

fn checked_pieces(raw: &str) -> bool {
    !raw.starts_with('0')
        && (1..=7).contains(&raw.len())
        && raw.bytes().all(|b| b.is_ascii_digit())
        && raw
            .parse::<i32>()
            .is_ok_and(|number| (1..=MAX_PIECES).contains(&number))
}

fn invalid() -> Error {
    Error::InvalidEnvelope("Manufacturing completion measurements")
}

impl Contract for Recorded {
    const ROUTE: Route<'static> = Route {
        layer: Layer::Business,
        domain: "manufacturing",
        kind: Kind::Event,
        resource: "production-run",
        action: "completion-recorded",
    };
    const SCHEMA_VERSION: &'static str = "1.0.0";
    const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
    const SCHEMA_SUPPORT: &'static str = "=1.0.0";
    const DELIVERY: Delivery = Delivery::JetStream("ERP4US_BUSINESS_EVENTS_V1");

    fn validate(&self) -> Result<(), Error> {
        let assembly = Item {
            sku: self.sku.clone(),
            revision: Some(self.revision.clone()),
        };
        if [
            self.completion_id,
            self.run_id,
            self.order_id,
            self.line_id,
            self.plan_id,
        ]
        .iter()
        .any(Uuid::is_nil)
            || self.completion_id == self.run_id
            || self.unit != "EA"
            || !assembly.valid()
            || !checked_pieces(&self.output_pieces)
            || !(1..=MAX_INPUTS).contains(&self.inputs.len())
        {
            return Err(invalid());
        }
        let mut previous = None;
        for input in &self.inputs {
            let key = Item {
                sku: input.sku.clone(),
                revision: input.revision.clone(),
            };
            if key == assembly
                || !key.valid()
                || !checked_pieces(&input.pieces)
                || previous.as_ref().is_some_and(|old| old >= &key)
            {
                return Err(invalid());
            }
            previous = Some(key);
        }
        Ok(())
    }
}

fn measured(actuals: &AcceptedActuals, completion: Uuid) -> Result<Recorded, Error> {
    let command = &actuals.command;
    let run = &command.run;
    Ok(Recorded {
        completion_id: completion,
        run_id: command.released_run,
        order_id: run.order,
        line_id: run.line,
        plan_id: actuals.plan,
        sku: run.assembly.sku.clone(),
        revision: run.assembly.revision.clone().ok_or_else(invalid)?,
        unit: "EA".into(),
        output_pieces: command.actuals.output.to_string(),
        inputs: command
            .actuals
            .inputs
            .iter()
            .map(|(key, pieces)| Input {
                sku: key.sku.clone(),
                revision: key.revision.clone(),
                pieces: pieces.to_string(),
            })
            .collect(),
    })
}

fn timestamp(at: DateTime) -> Result<String, Error> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(at.timestamp_millis()) * 1_000_000)
        .ok()
        .and_then(|clock| clock.format(&Rfc3339).ok())
        .ok_or_else(invalid)
}

fn validate_binding(
    actuals: &AcceptedActuals,
    stamp: Stamp,
    event: &Envelope<Recorded>,
) -> Result<(), Error> {
    event.validate()?;
    let command = &actuals.command;
    if stamp.message == stamp.completion
        || stamp.message == command.released_run
        || event.message_id != stamp.message
        || event.correlation_id != stamp.message
        || event.causation_id.is_some()
        || event.traceparent.is_some()
        || event.tracestate.is_some()
        || event.source_service != SOURCE
        || event.timestamp != timestamp(stamp.at)?
        || event.tenant_id != Some(command.run.tenant)
        || event.organization_id != Some(command.run.organization)
        || !event.actor.as_ref().is_some_and(|actor| {
            actor.id == command.actor.to_string() && actor.kind == stamp.actor_kind.label()
        })
        || event.payload != measured(actuals, stamp.completion)?
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn encode(actuals: &AcceptedActuals, stamp: Stamp) -> Result<String, Error> {
    let command = &actuals.command;
    let event = Envelope {
        message_id: stamp.message,
        message_type: Recorded::ROUTE.subject(1, Scope::Tenant(command.run.tenant), 1)?,
        protocol_version: Version::new(1, 0, 0),
        schema_version: Version::new(1, 0, 0),
        service_version: Version::parse(env!("CARGO_PKG_VERSION")).map_err(|_| invalid())?,
        timestamp: timestamp(stamp.at)?,
        source_service: SOURCE.into(),
        tenant_id: Some(command.run.tenant),
        organization_id: Some(command.run.organization),
        actor: Some(Actor {
            id: command.actor.to_string(),
            kind: stamp.actor_kind.label().into(),
        }),
        correlation_id: stamp.message,
        causation_id: None,
        traceparent: None,
        tracestate: None,
        payload: measured(actuals, stamp.completion)?,
    };
    validate_binding(actuals, stamp, &event)?;
    serde_json::to_string(&event)
        .ok()
        .filter(|body| body.len() <= BODY_LIMIT)
        .ok_or_else(invalid)
}

/// Verify the original outbox bytes against the adjacent committed audit.
/// Do not regenerate a new envelope, timestamp, or message ID during replay.
pub(super) fn decode(
    actuals: &AcceptedActuals,
    stamp: Stamp,
    body: &str,
) -> Result<Envelope<Recorded>, Error> {
    if body.len() > BODY_LIMIT {
        return Err(invalid());
    }
    let event: Envelope<Recorded> = serde_json::from_str(body).map_err(|_| invalid())?;
    validate_binding(actuals, stamp, &event)?;
    // The shared JetStream publisher serializes this same typed envelope.
    // Prove that its encoding is byte-for-byte identical to the stored body.
    if serde_json::to_vec(&event).is_ok_and(|canonical| canonical == body.as_bytes()) {
        Ok(event)
    } else {
        Err(invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_release::completion::tests::{
        command, measured as fixture_measurements, release,
    };

    #[test]
    fn the_proposed_wire_example_is_valid_with_the_shared_transport() {
        let example: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../contracts/examples/nats/manufacturing-production-run-completion-recorded-v1.json"
        )).unwrap();
        let event: Envelope<Recorded> =
            serde_json::from_value(example["envelope"].clone()).unwrap();
        event.validate().unwrap();
        assert_eq!(event.message_id, event.correlation_id);
        assert_eq!(event.payload.output_pieces, "10");
        assert_eq!(event.payload.inputs[0].pieces, "20");
    }

    #[test]
    fn persisted_measurements_bind_the_original_wire_bytes_and_scope() {
        let release = release();
        let accepted = command(&release, fixture_measurements(&release))
            .unwrap()
            .accept(&release)
            .unwrap();
        let stamp = Stamp {
            completion: Uuid::from_u128(11),
            message: Uuid::from_u128(12),
            at: DateTime::from_millis(1_800_000_000_000),
            actor_kind: ActorKind::User,
        };
        let body = encode(&accepted, stamp).unwrap();
        assert!(decode(&accepted, stamp, &body).is_ok());
        let event: Envelope<Recorded> = serde_json::from_str(&body).unwrap();
        assert_eq!(event.actor.unwrap().id, accepted.command.actor.to_string());
        let mut changed: Envelope<Recorded> = serde_json::from_str(&body).unwrap();
        changed.organization_id = Some(Uuid::from_u128(13));
        assert!(decode(&accepted, stamp, &serde_json::to_string(&changed).unwrap()).is_err());
        changed.organization_id = Some(accepted.command.run.organization);
        changed.payload.inputs[0].pieces = "19".into();
        assert!(decode(&accepted, stamp, &serde_json::to_string(&changed).unwrap()).is_err());
        let with_null_parent = body.replacen('{', "{\"causationId\":null,", 1);
        assert!(decode(&accepted, stamp, &with_null_parent).is_err());
        assert!(
            decode(
                &accepted,
                Stamp {
                    actor_kind: ActorKind::Agent,
                    ..stamp
                },
                &body
            )
            .is_err()
        );
        assert!(
            encode(
                &accepted,
                Stamp {
                    message: stamp.completion,
                    ..stamp
                }
            )
            .is_err()
        );
    }
}
