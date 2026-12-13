use super::*;
use crate::production_wire::posting::{
    bind,
    tests::{fixture, stock},
};
use erp4us_messaging::HeaderMap;
use serde_json::Value;
use std::collections::BTreeMap;

#[test]
fn checked_posting_encodes_the_exact_owner_fixture_and_no_internal_fields() {
    let (cause, plan) = fixture();
    let run = bind(&cause, &plan).unwrap();
    let mut current = BTreeMap::from([(run.output.clone(), stock(0, 0, 0))]);
    for (item, &pieces) in &run.inputs {
        current.insert(item.clone(), stock(pieces, 0, pieces));
    }
    let posting = run.effect(&current, &BTreeMap::new()).unwrap();
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../../../contracts/examples/nats/inventory-production-run-stock-posted-v1.json"
    ))
    .unwrap();
    let body = &sample["envelope"];
    let at = OffsetDateTime::parse(body["timestamp"].as_str().unwrap(), &Rfc3339).unwrap();
    let stamp = Stamp {
        posting: Uuid::parse_str(body["payload"]["postingId"].as_str().unwrap()).unwrap(),
        message: Uuid::parse_str(body["messageId"].as_str().unwrap()).unwrap(),
        at: DateTime::from_millis(at.unix_timestamp() * 1000),
    };
    let bytes = encode(&posting, stamp).unwrap();
    let encoded: Value = serde_json::from_str(&bytes).unwrap();
    assert_eq!(&encoded, body);
    assert_eq!(encode(&posting, stamp).unwrap(), bytes);
    let mut headers = HeaderMap::new();
    for (name, value) in sample["headers"].as_object().unwrap() {
        headers.insert(name.as_str(), value.as_str().unwrap());
    }
    let subject = sample["subject"].as_str().unwrap();
    let result = Envelope::<StockPosted>::decode(subject, &headers, bytes.as_bytes()).unwrap();
    assert_eq!(result.causation_id, Some(cause.message_id));
    assert_eq!(result.correlation_id, cause.correlation_id);
    let mut wrong = headers;
    wrong.insert("Erp4us-Causation-Id", stamp.posting.to_string());
    assert!(Envelope::<StockPosted>::decode(subject, &wrong, bytes.as_bytes()).is_err());

    for invalid_stamp in [
        Stamp {
            message: cause.message_id,
            ..stamp
        },
        Stamp {
            posting: cause.payload.completion_id,
            ..stamp
        },
        Stamp {
            posting: stamp.message,
            ..stamp
        },
        Stamp {
            at: DateTime::from_millis(i64::MAX),
            ..stamp
        },
    ] {
        assert!(encode(&posting, invalid_stamp).is_err());
    }
}
