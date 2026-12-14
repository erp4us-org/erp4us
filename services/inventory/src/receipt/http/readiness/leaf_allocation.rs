use super::{Api, UNAVAILABLE, id, scope, status};
use crate::receipt::{
    Reject,
    mongo::{Failure, LeafAllocation, LeafSnapshot, Unresolved},
};
use crate::values::count_unit;
use axum::{
    Json,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderMap, StatusCode},
};
use serde::Serialize;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

pub(super) const PATH: &str = "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/{plan_id}/current-leaf-allocation";

type Selection = Path<(String, String, String)>;

pub(super) async fn lookup(
    State(state): State<Api>,
    headers: HeaderMap,
    path: Result<Selection, PathRejection>,
) -> Result<Json<View>, StatusCode> {
    let scope = scope(&state, &headers)?;
    let Path((order, line, plan)) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let (order, line, plan) = (id(&order)?, id(&line)?, id(&plan)?);
    let snapshot = state
        .store
        .observe_leaf_allocation(scope, order, line, plan)
        .await
        .map_err(|error| match error {
            Failure::Rejected(Reject::UnverifiedDestination) => StatusCode::FORBIDDEN,
            _ => status(error),
        })?;
    Ok(Json(View::new(order, line, plan, snapshot)?))
}

#[derive(Serialize)]
pub(super) struct View {
    order_id: Uuid,
    line_id: Uuid,
    plan_id: Uuid,
    sku: String,
    product_revision: String,
    unit: &'static str,
    observed_at: String,
    allocation: AllocationView,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum AllocationView {
    Observed { leaves: Vec<LeafView> },
    Unavailable { reason: Reason },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    MissingStructure,
    NotWaiting,
    ExecutionStarted,
}

#[derive(Serialize)]
struct LeafView {
    sku: String,
    required_pieces: String,
    held_pieces: String,
    missing_pieces: String,
}

impl View {
    fn new(
        order_id: Uuid,
        line_id: Uuid,
        plan_id: Uuid,
        snapshot: LeafSnapshot,
    ) -> Result<Self, StatusCode> {
        let allocation = match snapshot.allocation {
            LeafAllocation::Observed(rows) => AllocationView::Observed {
                leaves: rows
                    .into_iter()
                    .map(|(sku, row)| LeafView {
                        sku,
                        required_pieces: row.required.to_string(),
                        held_pieces: row.held.to_string(),
                        missing_pieces: row.missing.to_string(),
                    })
                    .collect(),
            },
            LeafAllocation::Unavailable(reason) => AllocationView::Unavailable {
                reason: match reason {
                    Unresolved::MissingStructure => Reason::MissingStructure,
                    Unresolved::NotWaiting => Reason::NotWaiting,
                    Unresolved::ExecutionStarted => Reason::ExecutionStarted,
                },
            },
        };
        Ok(Self {
            order_id,
            line_id,
            plan_id,
            sku: snapshot.sku,
            product_revision: snapshot.product_revision,
            unit: count_unit(),
            observed_at: snapshot
                .observed_at
                .format(&Rfc3339)
                .map_err(|_| UNAVAILABLE)?,
            allocation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netting::readiness::InputEvidence;
    use serde_json::{Value, json};
    use time::OffsetDateTime;

    #[test]
    fn serializes_observed_and_unavailable_evidence() {
        let expected: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/examples/inventory/novamotion-current-leaf-allocation-v1.json"
        )))
        .unwrap();
        let view = |allocation| {
            let key = |name| id(expected[name].as_str().unwrap()).unwrap();
            let snapshot = LeafSnapshot {
                observed_at: OffsetDateTime::parse("2026-11-28T09:00:00Z", &Rfc3339).unwrap(),
                sku: "NM-1000".into(),
                product_revision: "A".into(),
                allocation,
            };
            serde_json::to_value(
                View::new(key("order_id"), key("line_id"), key("plan_id"), snapshot).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            view(LeafAllocation::Observed(vec![(
                "NM-ENDPLATE".into(),
                InputEvidence {
                    required: 20,
                    held: 14,
                    missing: 6,
                },
            )])),
            expected
        );
        for (reason, name) in [
            (Unresolved::MissingStructure, "missing_structure"),
            (Unresolved::NotWaiting, "not_waiting"),
            (Unresolved::ExecutionStarted, "execution_started"),
        ] {
            assert_eq!(
                view(LeafAllocation::Unavailable(reason))["allocation"],
                json!({"state": "unavailable", "reason": name})
            );
        }
    }
}
