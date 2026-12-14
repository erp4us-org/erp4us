use super::{
    Api, READ_PERMISSION, ReceiptPath, Rejection, UNAVAILABLE, utc_timestamp, verified_scope,
};
use crate::receipt::{
    application,
    mongo::{Checkpoint, ReceiptHistory, Saved},
};
use crate::values::count_unit;
use axum::{
    Json, Router,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use serde::Serialize;
use uuid::Uuid;

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route(
            "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipts/checkpoint",
            get(read),
        )
        .route(
            "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipts/timing",
            get(timing),
        )
}

#[derive(Serialize)]
struct View {
    tenant_id: Uuid,
    organization_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
    plan_id: Uuid,
    purchase_order_id: Uuid,
    purchase_line_id: Uuid,
    sku: String,
    revision: Option<String>,
    unit: &'static str,
    accepted_pieces: String,
    through_receipt_sequence: i32,
    observed_at: String,
    completeness: &'static str,
}

async fn read(
    State(api): State<Api>,
    Path(path): Path<ReceiptPath>,
    headers: HeaderMap,
) -> Result<Json<View>, Rejection> {
    let line = path.parse()?;
    api.sales_line(verified_scope(&api.auth, &headers, READ_PERMISSION)?, line)
        .await?;
    let snapshot = application::checkpoint(&api.store, &api.auth, &headers, line, api.peer).await?;
    Ok(Json(View::try_from(snapshot)?))
}

impl TryFrom<Checkpoint> for View {
    type Error = Rejection;

    fn try_from(snapshot: Checkpoint) -> Result<Self, Self::Error> {
        let binding = snapshot.binding;
        let row = binding.row.key;
        Ok(Self {
            tenant_id: row.sales.scope.tenant,
            organization_id: row.sales.scope.organization,
            order_id: row.sales.order,
            line_id: row.sales.line,
            plan_id: row.plan,
            purchase_order_id: binding.purchase.order,
            purchase_line_id: binding.purchase.line,
            sku: row.stock.item.sku,
            revision: row.stock.item.revision,
            unit: count_unit(),
            accepted_pieces: snapshot.accepted.to_string(),
            through_receipt_sequence: snapshot.sequence,
            observed_at: snapshot
                .observed_at
                .try_to_rfc3339_string()
                .map_err(|_| UNAVAILABLE)?,
            completeness: "complete",
        })
    }
}

#[derive(Serialize)]
struct TimingView {
    checkpoint: View,
    source: &'static str,
    corrections: &'static str,
    record_completeness: &'static str,
    effective_time_completeness: &'static str,
    receipts: Vec<TimingEntry>,
}

#[derive(Serialize)]
struct TimingEntry {
    receipt_id: Uuid,
    sequence: i32,
    pieces: String,
    posted_at: String,
    effective_accepted_at: Option<String>,
    effective_time_source: &'static str,
}

impl TryFrom<Saved> for TimingEntry {
    type Error = Rejection;

    fn try_from(saved: Saved) -> Result<Self, Self::Error> {
        let effective_accepted_at = saved.effective_accepted_at.map(utc_timestamp).transpose()?;
        Ok(Self {
            receipt_id: saved.effect.command.receipt_id,
            sequence: saved.effect.line.sequence,
            pieces: saved.effect.command.pieces.to_string(),
            posted_at: utc_timestamp(saved.posted_at)?,
            effective_time_source: if effective_accepted_at.is_some() {
                "receiver_attested"
            } else {
                "unknown"
            },
            effective_accepted_at,
        })
    }
}

async fn timing(
    State(api): State<Api>,
    Path(path): Path<ReceiptPath>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Result<Json<TimingView>, Rejection> {
    if query.is_some() {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    let line = path.parse()?;
    api.sales_line(verified_scope(&api.auth, &headers, READ_PERMISSION)?, line)
        .await?;
    let timing = application::timing(&api.store, &api.auth, &headers, line, api.peer).await?;
    let (record_completeness, effective_time_completeness, receipts) = match timing.history {
        ReceiptHistory::LimitExceeded => ("limit_exceeded", "unavailable", Vec::new()),
        ReceiptHistory::Complete(receipts) => {
            let completeness = if receipts.is_empty() {
                "no_receipts"
            } else if receipts
                .iter()
                .any(|receipt| receipt.effective_accepted_at.is_none())
            {
                "incomplete"
            } else {
                "complete"
            };
            let entries = receipts
                .into_iter()
                .map(TimingEntry::try_from)
                .collect::<Result<_, _>>()?;
            ("complete", completeness, entries)
        }
    };
    Ok(Json(TimingView {
        checkpoint: View::try_from(timing.checkpoint)?,
        source: "inventory_confirmed_purchase_receipts",
        corrections: "unsupported",
        record_completeness,
        effective_time_completeness,
        receipts,
    }))
}
