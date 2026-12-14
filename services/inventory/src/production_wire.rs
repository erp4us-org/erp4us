//! Independent validation of the proposed Manufacturing intake contract.
//! The caller must already have a reviewed publisher principal and exact
//! subscription policy. Decoding a source string does not authorize posting.

use crate::netting::{Item, positive};
use crate::values::count_unit;
use erp4us_messaging::{Contract, Delivery, Envelope, Error, HeaderMap, Kind, Layer, Route, Scope};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub(crate) mod posting;

pub(crate) const MAX_BODY_BYTES: usize = 7 * 1024;

/// Business attribution only. The consuming adapter must separately verify its
/// publisher, exact subscription and authorized tenant/organization.
pub(crate) fn owner_context(
    event: &Envelope<CompletionRecorded>,
) -> Option<erp4us_identity::Scope> {
    let tenant = event.tenant_id.filter(|id| !id.is_nil())?;
    let organization = event.organization_id.filter(|id| !id.is_nil())?;
    let actor = parse_id(&event.actor.as_ref()?.id)?;
    if event.source_service != "erp4us.manufacturing"
        || event.message_id != event.correlation_id
        || [event.payload.completion_id, event.payload.run_id].contains(&event.message_id)
        || event.causation_id.is_some()
        || !OffsetDateTime::parse(&event.timestamp, &Rfc3339)
            .is_ok_and(|clock| clock.offset().is_utc())
    {
        return None;
    }
    Some(erp4us_identity::Scope {
        tenant,
        organization,
        actor,
    })
}

fn parse_id(value: &str) -> Option<Uuid> {
    Uuid::try_parse(value)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == value)
}

fn canonical_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
    let raw = String::deserialize(deserializer)?;
    parse_id(&raw).ok_or_else(|| serde::de::Error::custom("invalid canonical event ID"))
}

fn explicit_revision<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    sku: String,
    #[serde(deserialize_with = "explicit_revision")]
    revision: Option<String>,
    pieces: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CompletionRecorded {
    #[serde(deserialize_with = "canonical_id")]
    pub(crate) completion_id: Uuid,
    #[serde(deserialize_with = "canonical_id")]
    pub(crate) run_id: Uuid,
    #[serde(deserialize_with = "canonical_id")]
    pub(crate) order_id: Uuid,
    #[serde(deserialize_with = "canonical_id")]
    pub(crate) line_id: Uuid,
    #[serde(deserialize_with = "canonical_id")]
    pub(crate) plan_id: Uuid,
    pub(crate) sku: String,
    pub(crate) revision: String,
    unit: String,
    output_pieces: String,
    inputs: Vec<Input>,
}

impl Contract for CompletionRecorded {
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
        let invalid = || Error::InvalidEnvelope("Manufacturing completion payload");
        if self.completion_id == self.run_id
            || [
                self.completion_id,
                self.run_id,
                self.order_id,
                self.line_id,
                self.plan_id,
            ]
            .iter()
            .any(Uuid::is_nil)
            || !assembly.valid()
            || self.unit != count_unit()
            || positive(&self.output_pieces).is_none()
            || !(1..=32).contains(&self.inputs.len())
        {
            return Err(invalid());
        }
        let mut previous = None;
        for input in &self.inputs {
            let item = Item {
                sku: input.sku.clone(),
                revision: input.revision.clone(),
            };
            if item == assembly
                || !item.valid()
                || positive(&input.pieces).is_none()
                || previous.as_ref().is_some_and(|prior| prior >= &item)
            {
                return Err(invalid());
            }
            previous = Some(item);
        }
        Ok(())
    }
}

pub(crate) fn decode(
    tenant: Uuid,
    organization: Uuid,
    subject: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Option<Envelope<CompletionRecorded>> {
    if tenant.is_nil()
        || organization.is_nil()
        || body.len() > MAX_BODY_BYTES
        || CompletionRecorded::ROUTE
            .subject(1, Scope::Tenant(tenant), 1)
            .ok()?
            != subject
    {
        return None;
    }
    let event = Envelope::<CompletionRecorded>::decode(subject, headers, body).ok()?;
    let scope = owner_context(&event)?;
    if scope.tenant != tenant || scope.organization != organization {
        return None;
    }
    // Typed envelope optional fields normalize null and UUID spelling. Reject
    // noncanonical representations and raw actor data beyond the wire fields.
    let raw: Value = serde_json::from_slice(body).ok()?;
    let fields = raw.as_object()?;
    for (field, value) in [
        ("messageId", event.message_id),
        ("correlationId", event.correlation_id),
        ("tenantId", tenant),
        ("organizationId", organization),
    ] {
        if parse_id(fields.get(field)?.as_str()?) != Some(value) {
            return None;
        }
    }
    if fields.contains_key("causationId") || fields.get("actor")?.as_object()?.len() != 2 {
        return None;
    }
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Example {
        tenant: Uuid,
        organization: Uuid,
        subject: String,
        headers: HeaderMap,
        body: Value,
    }

    impl Example {
        fn read() -> Self {
            let mut record: Value = serde_json::from_str(include_str!(
                "../../../contracts/examples/nats/manufacturing-production-run-completion-recorded-v1.json"
            )).unwrap();
            let mut headers = HeaderMap::new();
            for (key, value) in record["headers"].as_object().unwrap() {
                headers.insert(key.as_str(), value.as_str().unwrap());
            }
            let body = record["envelope"].take();
            Self {
                tenant: parse_id(body["tenantId"].as_str().unwrap()).unwrap(),
                organization: parse_id(body["organizationId"].as_str().unwrap()).unwrap(),
                subject: record["subject"].as_str().unwrap().into(),
                headers,
                body,
            }
        }

        fn decode(&self, message: &Value) -> Option<Envelope<CompletionRecorded>> {
            decode(
                self.tenant,
                self.organization,
                &self.subject,
                &self.headers,
                &serde_json::to_vec(message).unwrap(),
            )
        }
    }

    #[test]
    fn real_wire_example_decodes_and_transport_replay_preserves_the_same_fact() {
        let mut sample = Example::read();
        let first = sample.decode(&sample.body).unwrap();
        assert_eq!(first.payload.sku, "NM-1100");
        assert_eq!(first.payload.output_pieces, "10");
        assert_eq!(first.payload.inputs[0].sku, "NM-ENDPLATE");
        assert_eq!(first.payload.inputs[0].pieces, "20");
        sample.headers.insert(
            "Nats-Msg-Id",
            format!("replay-52-{}", first.message_id).as_str(),
        );
        let replay = sample.decode(&sample.body).unwrap();
        assert_eq!(first.message_id, replay.message_id);
        assert_eq!(first.payload, replay.payload);
    }

    #[test]
    fn refuses_wrong_scope_source_and_even_self_consistent_unreviewed_versions() {
        let mut sample = Example::read();
        let body = serde_json::to_vec(&sample.body).unwrap();
        for (tenant, organization, subject) in [
            (Uuid::new_v4(), sample.organization, sample.subject.clone()),
            (sample.tenant, Uuid::new_v4(), sample.subject.clone()),
            (
                sample.tenant,
                sample.organization,
                sample.subject.replace(".v1", ".v2"),
            ),
        ] {
            assert!(decode(tenant, organization, &subject, &sample.headers, &body).is_none());
        }
        for (key, header, invalid) in [
            ("sourceService", "Erp4us-Source", "erp4us.inventory"),
            ("schemaVersion", "Erp4us-Schema-Version", "1.1.0"),
        ] {
            let mut changed = sample.body.clone();
            let restore = changed[key].as_str().unwrap().to_owned();
            changed[key] = json!(invalid);
            sample.headers.insert(header, invalid);
            assert!(sample.decode(&changed).is_none());
            sample.headers.insert(header, restore.as_str());
        }
        assert!(
            decode(
                sample.tenant,
                sample.organization,
                &sample.subject,
                &sample.headers,
                &vec![b' '; MAX_BODY_BYTES + 1]
            )
            .is_none()
        );
    }

    #[test]
    fn refuses_duplicate_or_reordered_inputs_and_foreign_claims_inside_the_fact() {
        let sample = Example::read();
        for (key, value) in [
            ("outputPieces", json!("0")),
            ("warehouseId", json!(Uuid::new_v4())),
            ("stockPosted", json!(true)),
            ("unit", json!("KG")),
            (
                "planId",
                json!(
                    sample.body["payload"]["planId"]
                        .as_str()
                        .unwrap()
                        .to_uppercase()
                ),
            ),
        ] {
            let mut changed = sample.body.clone();
            changed["payload"][key] = value;
            assert!(sample.decode(&changed).is_none());
        }
        let mut changed = sample.body.clone();
        changed["actor"]["displayName"] = json!("Not a wire field");
        assert!(sample.decode(&changed).is_none());
        let mut changed = sample.body.clone();
        changed["causationId"] = Value::Null;
        assert!(sample.decode(&changed).is_none());
        let mut changed = sample.body.clone();
        changed["payload"]["inputs"]
            .as_array_mut()
            .unwrap()
            .swap(0, 1);
        assert!(sample.decode(&changed).is_none());
        let mut changed = sample.body.clone();
        let inputs = changed["payload"]["inputs"].as_array_mut().unwrap();
        let mut duplicate = inputs[0].clone();
        duplicate["pieces"] = json!("19");
        inputs.insert(1, duplicate);
        assert!(sample.decode(&changed).is_none());
    }
}
