use super::{RESERVE_STOCK, SETTLE_RESERVATION, acknowledge, admit_with_kind, body, bounded, id};
use crate::{
    query::{Inventory, authorize},
    warehouse::order_admission::{self, Kind, fulfillment},
};
use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, uri::Authority},
    routing::get,
};
use uuid::Uuid;

pub(super) fn routes(router: Router<Inventory>) -> Router<Inventory> {
    router
        .route(
            "/v1/inventory/order-admissions/{order_id}/{line_id}/fulfillment",
            get(position).put(admit),
        )
        .route(
            "/v1/inventory/order-admissions/{order_id}/{line_id}/fulfillment/{command_id}",
            get(entry).put(apply),
        )
}

async fn admit(
    State(state): State<Inventory>,
    Extension(peer): Extension<Option<Authority>>,
    headers: HeaderMap,
    Path((order, line)): Path<(Uuid, Uuid)>,
    payload: Result<Json<order_admission::Command>, JsonRejection>,
) -> Result<(StatusCode, Json<order_admission::Admission>), StatusCode> {
    admit_with_kind(state, peer, headers, order, line, payload, Kind::Partial).await
}

async fn position(
    State(state): State<Inventory>,
    headers: HeaderMap,
    Path((order, line)): Path<(Uuid, Uuid)>,
) -> Result<Json<fulfillment::Status>, StatusCode> {
    let scope = authorize(&state.auth, &headers, "inventory.reservation.read")?;
    bounded(fulfillment::get(&state.db, scope, id(order)?, id(line)?))
        .await
        .map(Json)
}

async fn entry(
    State(state): State<Inventory>,
    headers: HeaderMap,
    Path((order, line, command)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<fulfillment::Entry>, StatusCode> {
    let scope = authorize(&state.auth, &headers, "inventory.reservation.read")?;
    bounded(fulfillment::get_entry(
        &state.db,
        scope,
        id(order)?,
        id(line)?,
        id(command)?,
    ))
    .await
    .map(Json)
}

async fn apply(
    State(state): State<Inventory>,
    Extension(peer): Extension<Option<Authority>>,
    headers: HeaderMap,
    Path((order, line, command_id)): Path<(Uuid, Uuid, Uuid)>,
    payload: Result<Json<fulfillment::Command>, JsonRejection>,
) -> Result<(StatusCode, Json<fulfillment::Entry>), StatusCode> {
    // Dispatch posts physical stock and uses the existing settlement grant.
    let command = body(payload)?;
    let permission = match command.action {
        fulfillment::Action::Allocate => RESERVE_STOCK,
        fulfillment::Action::Dispatch => SETTLE_RESERVATION,
    };
    let scope = authorize(&state.auth, &headers, permission)?;
    if !command.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if peer.is_none() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    bounded(fulfillment::apply(
        &state.db,
        scope,
        id(order)?,
        id(line)?,
        id(command_id)?,
        command,
    ))
    .await
    .map(acknowledge)
}
