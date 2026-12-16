//! What a Sales order can ship and its shipments. Reads never write; a shipment is an explicit,
//! idempotent command.
use super::{Command, MAX_LINES, MAX_PIECES, OpenLine, Rejected, Shipment, ShippedQuantity};
use crate::{
    order_receipt::pieces,
    query::{Inventory, authorize, authorize_named},
    values::counted,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use erp4us_values::Quantity;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

const READ: &str = "inventory.reservation.read";
const SHIP: &str = "inventory.shipment.write";
/// A shipment names up to 50 lines.
const BODY_LIMIT: usize = 8 * 1024;
const DB_TIME: Duration = Duration::from_secs(8);

pub(crate) fn routes(router: Router<Inventory>) -> Router<Inventory> {
    router.route(
        "/v1/inventory/sales-orders/{order_id}/shipments",
        get(read_order)
            .post(ship)
            .layer(DefaultBodyLimit::max(BODY_LIMIT)),
    )
}

fn id(value: &str) -> Result<Uuid, StatusCode> {
    Uuid::try_parse(value)
        .ok()
        .filter(|id| !id.is_nil() && id.hyphenated().to_string() == value)
        .ok_or(StatusCode::BAD_REQUEST)
}

fn status(error: &mongodb::error::Error) -> StatusCode {
    match error.get_custom::<Rejected>() {
        Some(Rejected::NotFound) => StatusCode::NOT_FOUND,
        Some(Rejected::Conflict) => StatusCode::CONFLICT,
        Some(Rejected::OverShipment) => StatusCode::UNPROCESSABLE_ENTITY,
        Some(Rejected::Inconsistent) | None => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn bounded<T>(
    operation: impl Future<Output = mongodb::error::Result<T>>,
) -> Result<T, StatusCode> {
    tokio::time::timeout(DB_TIME, operation)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|error| status(&error))
}

#[derive(Debug, PartialEq, Serialize)]
struct ShipmentLineView {
    line_id: Uuid,
    sku: String,
    product_revision: Option<String>,
    quantity: Quantity,
    shipped_total: Quantity,
    ordered: Quantity,
}

/// A recorded shipment: its delivery note number and what left per line.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct ShipmentView {
    shipment_id: Uuid,
    sales_order_id: Uuid,
    delivery_note_number: String,
    shipped_at: String,
    shipped_by: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    shipped_by_name: Option<String>,
    lines: Vec<ShipmentLineView>,
}

impl ShipmentView {
    pub(super) fn of(shipment: &Shipment) -> Option<Self> {
        Some(Self {
            shipment_id: shipment.key.shipment_id,
            sales_order_id: shipment.sales_order_id,
            delivery_note_number: shipment.delivery_note_number.clone(),
            shipped_at: shipment.shipped_at.try_to_rfc3339_string().ok()?,
            shipped_by: shipment.actor_id,
            shipped_by_name: shipment.actor_name.clone(),
            lines: shipment
                .lines
                .iter()
                .map(|line| {
                    Some(ShipmentLineView {
                        line_id: line.line_id,
                        sku: line.sku.clone(),
                        product_revision: line.product_revision.clone(),
                        quantity: pieces(line.quantity)?,
                        shipped_total: pieces(line.shipped_total)?,
                        ordered: pieces(line.ordered)?,
                    })
                })
                .collect::<Option<_>>()?,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShipLine {
    line_id: String,
    quantity: Quantity,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ship {
    command_id: String,
    lines: Vec<ShipLine>,
}

impl Ship {
    fn lines(&self) -> Result<Vec<ShippedQuantity>, StatusCode> {
        if !(1..=MAX_LINES).contains(&self.lines.len()) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let mut lines: Vec<ShippedQuantity> = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            let line_id = id(&line.line_id)?;
            if lines.iter().any(|other| other.line_id == line_id) {
                return Err(StatusCode::BAD_REQUEST);
            }
            lines.push(ShippedQuantity {
                line_id,
                quantity: counted(&line.quantity, MAX_PIECES).ok_or(StatusCode::BAD_REQUEST)?,
            });
        }
        Ok(lines)
    }
}

async fn ship(
    State(state): State<Inventory>,
    headers: HeaderMap,
    Path(order_id): Path<String>,
    payload: Result<Json<Ship>, JsonRejection>,
) -> Result<(StatusCode, Json<ShipmentView>), StatusCode> {
    let (scope, actor_name) = authorize_named(&state.auth, &headers, SHIP)?;
    if scope.actor.is_nil() {
        return Err(StatusCode::FORBIDDEN);
    }
    let order_id = id(&order_id)?;
    let Json(request) = payload.map_err(|_| StatusCode::BAD_REQUEST)?;
    let command = Command {
        scope,
        order_id,
        shipment_id: id(&request.command_id)?,
        lines: request.lines()?,
        actor_name,
    };
    let (shipment, created) = bounded(super::ship(&state.db, &command)).await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(shipment)))
}

#[derive(Debug, PartialEq, Serialize)]
struct LineView {
    line_id: Uuid,
    sku: String,
    product_revision: Option<String>,
    ordered: Quantity,
    shipped: Quantity,
    /// Reserved for the line and ready to ship.
    ready: Quantity,
    /// Still waiting for stock.
    outstanding: Quantity,
}

/// What an order's lines can ship and what they shipped.
#[derive(Debug, PartialEq, Serialize)]
struct OrderShipments {
    sales_order_id: Uuid,
    lines: Vec<LineView>,
    shipments: Vec<ShipmentView>,
}

fn line_view(line: &OpenLine) -> Option<LineView> {
    Some(LineView {
        line_id: line.line_id,
        sku: line.sku.clone(),
        product_revision: line.product_revision.clone(),
        ordered: pieces(line.ordered())?,
        shipped: pieces(line.shipped)?,
        ready: pieces(line.reserved)?,
        outstanding: pieces(line.outstanding)?,
    })
}

async fn read_order(
    State(state): State<Inventory>,
    headers: HeaderMap,
    Path(order_id): Path<String>,
) -> Result<Json<OrderShipments>, StatusCode> {
    let scope = authorize(&state.auth, &headers, READ)?;
    let order_id = id(&order_id)?;
    let db = &state.db;
    let (rows, recorded) = bounded(async {
        let rows = super::order_rows(db, scope.tenant, scope.organization, order_id, None).await?;
        let recorded = super::of_order(db, scope, order_id).await?;
        Ok((rows, recorded))
    })
    .await?;
    if rows.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    let broken = StatusCode::SERVICE_UNAVAILABLE;
    let lines = rows
        .iter()
        .filter(|row| !row.contains_key("cancellation"))
        .map(|row| OpenLine::of(row).as_ref().and_then(line_view))
        .collect::<Option<Vec<_>>>()
        .ok_or(broken)?;
    let shipments = recorded
        .iter()
        .map(ShipmentView::of)
        .collect::<Option<Vec<_>>>()
        .ok_or(broken)?;
    Ok(Json(OrderShipments {
        sales_order_id: order_id,
        lines,
        shipments,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shipment_names_each_line_once_in_whole_pieces() {
        let parse = |value: serde_json::Value| {
            serde_json::from_value::<Ship>(value)
                .map_err(|_| StatusCode::BAD_REQUEST)
                .and_then(|ship| ship.lines())
        };
        let line = |quantity: &str| serde_json::json!({"line_id": Uuid::from_u128(6), "quantity": {"value": quantity, "unit": "EA"}});
        let command = |lines| serde_json::json!({"command_id": Uuid::from_u128(1), "lines": lines});
        assert_eq!(
            parse(command(serde_json::json!([line("2")]))).unwrap(),
            [ShippedQuantity {
                line_id: Uuid::from_u128(6),
                quantity: 2
            }]
        );
        for bad in [
            command(serde_json::json!([])),
            command(serde_json::json!([line("0")])),
            command(serde_json::json!([line("1.5")])),
            command(serde_json::json!([line("2"), line("1")])),
            serde_json::json!({"command_id": Uuid::from_u128(1), "lines": [line("1")], "tenant_id": "x"}),
        ] {
            assert_eq!(
                parse(bad.clone()).err(),
                Some(StatusCode::BAD_REQUEST),
                "{bad}"
            );
        }
    }
}
