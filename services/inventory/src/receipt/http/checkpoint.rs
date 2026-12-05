use super::{Api, ReceiptPath, Rejection, UNAVAILABLE};
use crate::receipt::application;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::get,
};
use serde::Serialize;
use uuid::Uuid;

pub(super) fn routes() -> Router<Api> {
    Router::new().route(
        "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipts/checkpoint",
        get(read),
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
    let snapshot =
        application::checkpoint(&api.store, &api.auth, &headers, path.parse()?, api.peer).await?;
    let binding = snapshot.binding;
    let row = binding.row.key;
    Ok(Json(View {
        tenant_id: row.sales.scope.tenant,
        organization_id: row.sales.scope.organization,
        order_id: row.sales.order,
        line_id: row.sales.line,
        plan_id: row.plan,
        purchase_order_id: binding.purchase.order,
        purchase_line_id: binding.purchase.line,
        sku: row.stock.item.sku,
        revision: row.stock.item.revision,
        unit: "EA",
        accepted_pieces: snapshot.accepted.to_string(),
        through_receipt_sequence: snapshot.sequence,
        observed_at: snapshot
            .observed_at
            .try_to_rfc3339_string()
            .map_err(|_| UNAVAILABLE)?,
        completeness: "complete",
    }))
}
