use crate::{
    Scope,
    material_plan::{canonical_id, pieces as positive_pieces},
    owner_http,
    purchase_batch::{Batch, ConfirmationLine},
};
use axum::http::HeaderValue;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, time::Duration};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

pub(super) mod assessment;

const PREVIEW_OWNER: (&str, u16) = ("inventory", 8093);
const MAX_RESPONSE_BYTES: usize = 32 * 1024;
const MAX_RECEIPTS: usize = 50;
const OWNER_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Timing {
    checkpoint: Checkpoint,
    source: Source,
    corrections: Corrections,
    record_completeness: Complete,
    effective_time_completeness: EffectiveCompleteness,
    receipts: Vec<Receipt>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    #[serde(with = "canonical_id")]
    tenant_id: Uuid,
    #[serde(with = "canonical_id")]
    organization_id: Uuid,
    #[serde(with = "canonical_id")]
    order_id: Uuid,
    #[serde(with = "canonical_id")]
    line_id: Uuid,
    #[serde(with = "canonical_id")]
    plan_id: Uuid,
    #[serde(with = "canonical_id")]
    purchase_order_id: Uuid,
    #[serde(with = "canonical_id")]
    purchase_line_id: Uuid,
    sku: String,
    #[serde(deserialize_with = "Option::deserialize")]
    revision: Option<String>,
    unit: String,
    accepted_pieces: String,
    through_receipt_sequence: usize,
    observed_at: String,
    completeness: Complete,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    #[serde(with = "canonical_id")]
    receipt_id: Uuid,
    sequence: usize,
    pieces: String,
    posted_at: String,
    #[serde(deserialize_with = "Option::deserialize")]
    effective_accepted_at: Option<String>,
    effective_time_source: EffectiveSource,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    InventoryConfirmedPurchaseReceipts,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Corrections {
    Unsupported,
}

// Only complete posting snapshots are eligible. The owner's limit_exceeded
// response deliberately fails decoding, so no partial checkpoint can escape.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Complete {
    Complete,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum EffectiveCompleteness {
    Complete,
    Incomplete,
    NoReceipts,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum EffectiveSource {
    ReceiverAttested,
    Unknown,
}

pub(super) async fn read(
    bearer: &HeaderValue,
    scope: Scope,
    batch: &Batch,
    line: &ConfirmationLine,
    deadline: Instant,
) -> Option<Timing> {
    let (order, sales_line) = batch.source_sales_line().ok()?;
    let path = format!(
        "/v1/inventory/reservations/{order}/{sales_line}/material-plan/purchase-orders/{}/lines/{}/receipts/timing",
        line.purchase_order_id, line.purchase_line_id
    );
    // Leave room to return the Procurement evidence if Inventory is unavailable.
    let owner_deadline = (Instant::now() + OWNER_TIMEOUT).min(deadline - Duration::from_millis(50));
    if Instant::now() >= owner_deadline {
        return None;
    }
    let started = DateTime::now();
    let body = timeout_at(
        owner_deadline,
        owner_http::get(PREVIEW_OWNER, bearer, scope, path, MAX_RESPONSE_BYTES),
    )
    .await
    .ok()?
    .ok()??;
    let evidence: Timing = serde_json::from_slice(&body).ok()?;
    evidence.validated(scope, batch, line, started..=DateTime::now())
}

impl Checkpoint {
    fn matches(&self, scope: Scope, batch: &Batch, line: &ConfirmationLine) -> Option<DateTime> {
        if (self.tenant_id, self.organization_id) != (scope.tenant_id, scope.organization_id)
            || (self.order_id, self.line_id) != batch.source_sales_line().ok()?
            || self.plan_id != batch.plan_id()
            || (self.purchase_order_id, self.purchase_line_id)
                != (line.purchase_order_id, line.purchase_line_id)
            || self.sku != line.sku
            || self.revision != line.revision
            || self.unit != line.unit
        {
            return None;
        }
        utc(&self.observed_at)
    }
}

impl Timing {
    fn validated(
        self,
        scope: Scope,
        batch: &Batch,
        line: &ConfirmationLine,
        observed_window: std::ops::RangeInclusive<DateTime>,
    ) -> Option<Self> {
        let observed = self.checkpoint.matches(scope, batch, line)?;
        if !observed_window.contains(&observed) {
            return None;
        }
        self.reconcile(line, batch.issued_at()..=observed)?;
        Some(self)
    }

    fn reconcile(
        &self,
        line: &ConfirmationLine,
        posting_window: std::ops::RangeInclusive<DateTime>,
    ) -> Option<()> {
        let count = self.receipts.len();
        if count > MAX_RECEIPTS || count != self.checkpoint.through_receipt_sequence {
            return None;
        }
        let ordered = pieces(&line.ordered_pieces)?;
        let accepted = pieces(&self.checkpoint.accepted_pieces)?;
        let mut ids = HashSet::with_capacity(count);
        let mut total = 0u32;
        let mut missing_effective = false;
        for (index, receipt) in self.receipts.iter().enumerate() {
            let quantity = pieces(&receipt.pieces)?;
            let posted = utc(&receipt.posted_at)?;
            if receipt.sequence != index + 1
                || !ids.insert(receipt.receipt_id)
                || quantity == 0
                || !posting_window.contains(&posted)
            {
                return None;
            }
            match (
                &receipt.effective_time_source,
                &receipt.effective_accepted_at,
            ) {
                (EffectiveSource::Unknown, None) => missing_effective = true,
                (EffectiveSource::ReceiverAttested, Some(value)) if utc(value)? <= posted => {}
                _ => return None,
            }
            total = total.checked_add(quantity)?;
        }
        let completeness = if count == 0 {
            EffectiveCompleteness::NoReceipts
        } else if missing_effective {
            EffectiveCompleteness::Incomplete
        } else {
            EffectiveCompleteness::Complete
        };
        (total == accepted
            && accepted <= ordered
            && self.effective_time_completeness == completeness)
            .then_some(())
    }
}

fn pieces(value: &str) -> Option<u32> {
    if value == "0" || positive_pieces(value) {
        return value.parse().ok();
    }
    None
}

fn utc(value: &str) -> Option<DateTime> {
    if !(value.ends_with('Z') || value.ends_with("+00:00"))
        || value.get(17..19)?.parse::<u8>().ok()? >= 60
        || value.split_once('.').is_some_and(|(_, fraction)| {
            fraction.bytes().take_while(u8::is_ascii_digit).count() > 3
        })
    {
        return None;
    }
    DateTime::parse_rfc3339_str(value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::purchase_store::tests::receipt_fixture;
    use mongodb::bson::from_document;
    use serde_json::{Value, json};

    #[test]
    fn validates_exact_current_snapshot_and_preserves_distinct_posting_and_acceptance() {
        let (scope, plan, issued) = receipt_fixture();
        let batch: Batch = from_document(issued.get_document("batch").unwrap().clone()).unwrap();
        let source = batch
            .receipt_source()
            .unwrap()
            .lines
            .into_iter()
            .find(|row| row.sku == "NM-ENDPLATE")
            .unwrap();
        let line = batch
            .issued_line(source.purchase_order_id, source.purchase_line_id)
            .unwrap()
            .unwrap();
        let (order, sales_line) = batch.source_sales_line().unwrap();
        let posted = batch.issued_at().try_to_rfc3339_string().unwrap();
        let post = batch.issued_at().timestamp_millis();
        let timestamp = |millis| {
            DateTime::from_millis(millis)
                .try_to_rfc3339_string()
                .unwrap()
        };
        let friday = "2026-03-20T15:00:00Z";
        let monday = "2026-03-23T09:00:00Z";
        let fixture = json!({
            "checkpoint": {
                "tenant_id": scope.tenant_id, "organization_id": scope.organization_id,
                "order_id": order, "line_id": sales_line, "plan_id": plan,
                "purchase_order_id": line.purchase_order_id, "purchase_line_id": line.purchase_line_id,
                "sku": line.sku, "revision": line.revision, "unit": line.unit,
                "accepted_pieces": "10", "through_receipt_sequence": 2,
                "observed_at": timestamp(post + 20), "completeness": "complete"
            },
            "source": "inventory_confirmed_purchase_receipts", "corrections": "unsupported",
            "record_completeness": "complete", "effective_time_completeness": "complete",
            "receipts": [
                {"receipt_id": Uuid::new_v4(), "sequence": 1, "pieces": "4", "posted_at": posted,
                 "effective_accepted_at": monday, "effective_time_source": "receiver_attested"},
                {"receipt_id": Uuid::new_v4(), "sequence": 2, "pieces": "6", "posted_at": posted,
                 "effective_accepted_at": friday, "effective_time_source": "receiver_attested"},
            ]
        });
        let validate = |value: Value| {
            serde_json::from_value::<Timing>(value).ok()?.validated(
                scope,
                &batch,
                &line,
                DateTime::from_millis(post + 10)..=DateTime::from_millis(post + 30),
            )
        };
        assert_eq!(
            serde_json::to_value(validate(fixture.clone()).unwrap()).unwrap(),
            fixture
        );
        let explain = |timing: Option<&Timing>, promise| {
            serde_json::to_value(assessment::Assessment::observe(
                timing,
                &line.ordered_pieces,
                promise,
                "Europe/Berlin".into(),
                &assessment::business_zone("Europe/Berlin").unwrap(),
            ))
            .unwrap()
        };
        let complete = explain(validate(fixture.clone()).as_ref(), Some("2026-03-20"));
        assert_eq!(complete["posted_fulfillment_ratio"]["numerator_ea"], 10);
        assert_eq!(complete["on_time_observed_ratio"]["numerator_ea"], 6);
        assert_eq!(
            complete["on_time_observed_ratio"]["denominator_ea"],
            line.ordered_pieces.parse::<u32>().unwrap()
        );
        assert_eq!(complete["late_observed_ea"], 4);
        assert_eq!(complete["timing_evidence"], "complete");

        // A synthetic observation at the business boundary isolates the exclusive comparison.
        let mut partial: Timing = serde_json::from_value(fixture.clone()).unwrap();
        partial.receipts.remove(0);
        partial.checkpoint.accepted_pieces = "6".into();
        partial.checkpoint.through_receipt_sequence = 1;
        partial.checkpoint.observed_at = "2026-03-20T22:59:59.999Z".into();
        partial.receipts[0].sequence = 1;
        partial.receipts[0].posted_at = partial.checkpoint.observed_at.clone();
        let before = explain(Some(&partial), Some("2026-03-20"));
        assert_eq!(before["posting_fulfillment"], "partial");
        assert_eq!(before["promise_window"], "not_yet_due");
        assert_eq!(before["on_time_observed_ratio"]["numerator_ea"], 6);
        let cutoff = "2026-03-20T23:00:00Z";
        partial.checkpoint.observed_at = cutoff.into();
        partial.receipts[0].posted_at = cutoff.into();
        partial.receipts[0].effective_accepted_at = Some(cutoff.into());
        let at = explain(Some(&partial), Some("2026-03-20"));
        assert_eq!(at["posting_fulfillment"], "partial");
        assert_eq!(at["promise_window"], "deadline_passed");
        assert_eq!(at["on_time_observed_ratio"]["numerator_ea"], 0);
        assert_eq!(at["late_observed_ea"], 6);
        let unrecorded = explain(Some(&partial), None);
        assert_eq!(unrecorded["timing_evidence"], "original_promise_unrecorded");
        assert_eq!(unrecorded["posting_fulfillment"], "partial");
        assert!(unrecorded["on_time_observed_ratio"].is_null());
        for field in [
            "tenant_id",
            "organization_id",
            "order_id",
            "line_id",
            "plan_id",
            "purchase_order_id",
            "purchase_line_id",
        ] {
            let mut foreign = fixture.clone();
            foreign["checkpoint"][field] = json!(Uuid::new_v4());
            assert!(validate(foreign).is_none(), "{field}");
        }
        for (pointer, value) in [
            ("/checkpoint/sku", json!("NM-OTHER")),
            ("/checkpoint/revision", json!("B")),
            ("/checkpoint/unit", json!("BOX")),
            ("/checkpoint/observed_at", json!(timestamp(post + 9))),
            ("/checkpoint/observed_at", json!(timestamp(post + 31))),
            ("/checkpoint/through_receipt_sequence", json!(3)),
            ("/checkpoint/accepted_pieces", json!("010")),
            ("/checkpoint/accepted_pieces", json!("9")),
            ("/checkpoint/completeness", json!("incomplete")),
            ("/source", json!("another_owner")),
            ("/corrections", json!("supported")),
            ("/record_completeness", json!("limit_exceeded")),
            ("/effective_time_completeness", json!("incomplete")),
            (
                "/receipts/0/receipt_id",
                fixture["receipts"][1]["receipt_id"].clone(),
            ),
            ("/receipts/0/sequence", json!(2)),
            ("/receipts/0/pieces", json!("0")),
            ("/receipts/0/pieces", json!("1000001")),
            ("/receipts/0/posted_at", json!(timestamp(post + 21))),
            ("/receipts/0/posted_at", json!(timestamp(post - 1))),
            ("/receipts/0/effective_time_source", json!("unknown")),
            (
                "/receipts/0/effective_accepted_at",
                json!(timestamp(post + 1)),
            ),
            ("/receipts/0/effective_accepted_at", Value::Null),
        ] {
            let mut invalid = fixture.clone();
            *invalid.pointer_mut(pointer).unwrap() = value;
            let rejected = validate(invalid);
            assert!(rejected.is_none(), "{pointer}");
            let result = explain(rejected.as_ref(), Some("2026-03-20"));
            assert_eq!(result["timing_evidence"], "receipt_source_unavailable");
            assert!(result["posted_fulfillment_ratio"].is_null());
        }
        let mut excess = fixture.clone();
        excess["checkpoint"]["accepted_pieces"] = json!("13");
        excess["receipts"][1]["pieces"] = json!("9");
        assert!(validate(excess).is_none());
        let mut over_limit = fixture.clone();
        over_limit["checkpoint"]["through_receipt_sequence"] = json!(51);
        over_limit["receipts"] = json!(vec![fixture["receipts"][0].clone(); 51]);
        assert!(validate(over_limit).is_none());

        let mut legacy = fixture.clone();
        legacy["receipts"][0]["effective_accepted_at"] = Value::Null;
        legacy["receipts"][0]["effective_time_source"] = json!("unknown");
        legacy["effective_time_completeness"] = json!("incomplete");
        assert_eq!(
            serde_json::to_value(validate(legacy.clone()).unwrap()).unwrap(),
            legacy
        );
        let unknown_acceptance = explain(validate(legacy.clone()).as_ref(), Some("2026-03-20"));
        assert_eq!(unknown_acceptance["timing_evidence"], "incomplete");
        assert_eq!(
            unknown_acceptance["posted_fulfillment_ratio"]["numerator_ea"],
            10
        );
        assert!(unknown_acceptance["on_time_observed_ratio"].is_null());
        assert!(unknown_acceptance["late_observed_ea"].is_null());
        legacy["receipts"][0]
            .as_object_mut()
            .unwrap()
            .remove("effective_accepted_at");
        assert!(validate(legacy).is_none());

        let mut empty = fixture;
        empty["receipts"] = json!([]);
        empty["checkpoint"]["accepted_pieces"] = json!("0");
        empty["checkpoint"]["through_receipt_sequence"] = json!(0);
        empty["effective_time_completeness"] = json!("no_receipts");
        assert!(validate(empty).is_some());
    }
}
