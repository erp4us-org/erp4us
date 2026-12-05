use super::{Api, LOOKUP_TIMEOUT, before, bounded, purchase_identity};
use crate::{
    material_plan::{canonical_uuid, sku},
    purchase_batch::ReceiptSourceLine,
    supplier_confirmation::{DeliveryEvidence, Target},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn routes() -> Router<Api> {
    Router::new().route(
        "/v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/expected-supply",
        get(read),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    sku: String,
}

#[derive(Serialize)]
struct Evidence {
    plan_id: Uuid,
    batch_id: Uuid,
    sku: String,
    issued_at: String,
    observed_at: String,
    balance_status: BalanceStatus,
    outstanding_pieces: Option<()>,
    lines: Vec<LineEvidence>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum BalanceStatus {
    Unavailable,
}

#[derive(Serialize)]
struct LineEvidence {
    #[serde(flatten)]
    source: ReceiptSourceLine,
    delivery: DeliveryEvidence,
}

async fn read(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(plan): Path<String>,
    query: Result<Query<Selection>, QueryRejection>,
) -> Result<Json<Evidence>, StatusCode> {
    let identity = purchase_identity(&api.auth, &headers, false)?;
    let plan_id = canonical_uuid(&plan).ok_or(StatusCode::BAD_REQUEST)?;
    let Query(selection) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    if !sku(&selection.sku) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let scope = identity.into();
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    bounded(&api.operations.clone(), deadline, async move {
        let batch = api.terms.purchases().get(scope, plan_id).await?;
        let mut lines = Vec::new();
        for source in batch
            .receipt_source()?
            .lines
            .into_iter()
            .filter(|line| line.sku == selection.sku)
        {
            before(deadline)?;
            let target = Target {
                plan_id,
                purchase_order_id: source.purchase_order_id,
                purchase_line_id: source.purchase_line_id,
            };
            let delivery = api
                .terms
                .confirmations()
                .delivery_evidence(scope, target, &source.ordered_pieces, batch.issued_at())
                .await?;
            lines.push(LineEvidence { source, delivery });
        }
        let timestamp = |value: DateTime| {
            value
                .try_to_rfc3339_string()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
        };
        Ok(Json(Evidence {
            plan_id,
            batch_id: batch.batch_id(),
            sku: selection.sku,
            issued_at: timestamp(batch.issued_at())?,
            observed_at: timestamp(DateTime::now())?,
            balance_status: BalanceStatus::Unavailable,
            outstanding_pieces: None,
            lines,
        }))
    })
    .await
}
