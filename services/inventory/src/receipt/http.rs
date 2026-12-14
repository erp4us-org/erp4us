//! HTTP routes for tests and the explicit synthetic receiving proof.

use super::{
    Bin, Binding, Organization, PurchaseLine, Reject, SalesLine,
    application::{Failure, Line, Owner, Receiving},
    mongo::{self, Allocation, Intent, Post, Prepare, Saved, Store},
    source::{READ_PERMISSION, verified_scope},
};
use crate::values::count_unit;
use crate::warehouse::purchase_receipt::CountState;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use erp4us_identity::Auth;
use mongodb::bson::DateTime;
use serde::{Deserialize, Deserializer, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

mod checkpoint;
#[cfg(any(test, feature = "preview-execution-proof"))]
pub(super) mod readiness;

const RECEIPTS: &str = "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipts";
const INTENT: &str = "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipts/intent";
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

#[derive(Clone)]
struct Api {
    store: Store,
    auth: Auth,
    peer: Owner,
    automation: Option<crate::preview::Warehouse>,
}

impl Api {
    async fn sales_line(
        &self,
        scope: erp4us_identity::Scope,
        line: Line,
    ) -> Result<SalesLine, Rejection> {
        let sales = SalesLine {
            scope: Organization {
                tenant: scope.tenant,
                organization: scope.organization,
            },
            order: line.order,
            line: line.line,
        };
        if let Some(warehouse) = self.automation {
            if (scope.tenant, scope.organization) != (warehouse.tenant, warehouse.organization) {
                return Err(StatusCode::FORBIDDEN.into());
            }
            if self.store.plan_destination(sales).await?.1 != warehouse.id {
                return Err(StatusCode::NOT_FOUND.into());
            }
        } else if scope.organization == crate::preview::AUTOMATION_WAREHOUSE.organization {
            return Err(StatusCode::FORBIDDEN.into());
        }
        Ok(sales)
    }
}

pub(super) fn router(
    store: Store,
    auth: Auth,
    peer: Owner,
    automation: Option<crate::preview::Warehouse>,
) -> Router {
    Router::new()
        .route(RECEIPTS, get(allocation).post(confirm))
        .route(INTENT, get(reopen).post(prepare))
        .merge(checkpoint::routes())
        .layer(DefaultBodyLimit::max(1024))
        .layer(middleware::from_fn(private_response))
        .with_state(Api {
            store,
            auth,
            peer,
            automation,
        })
}

async fn private_response(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if response.status() == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}

#[derive(Deserialize)]
struct ReceiptPath {
    order_id: String,
    line_id: String,
    purchase_order_id: String,
    purchase_line_id: String,
}

impl ReceiptPath {
    fn parse(&self) -> Result<Line, Rejection> {
        Ok(Line {
            order: id(&self.order_id)?,
            line: id(&self.line_id)?,
            purchase: PurchaseLine {
                order: id(&self.purchase_order_id)?,
                line: id(&self.purchase_line_id)?,
            },
        })
    }
}

fn id(value: &str) -> Result<Uuid, StatusCode> {
    Uuid::try_parse(value)
        .ok()
        .filter(|parsed| !parsed.is_nil() && parsed.to_string() == value)
        .ok_or(StatusCode::BAD_REQUEST)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareBody {
    pieces: String,
    #[serde(deserialize_with = "explicit_acknowledgment")]
    acknowledged_receipt_id: Option<String>,
    #[serde(default, deserialize_with = "explicit_destination")]
    destination: Option<BinInput>,
}

fn explicit_acknowledgment<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmBody {
    receipt_id: String,
    pieces: String,
    effective_accepted_at: Option<String>,
    #[serde(default, deserialize_with = "explicit_destination")]
    destination: Option<BinInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BinInput {
    warehouse_id: String,
    location_id: String,
}

impl TryFrom<BinInput> for Bin {
    type Error = StatusCode;

    fn try_from(input: BinInput) -> Result<Self, Self::Error> {
        Ok(Self {
            warehouse_id: id(&input.warehouse_id)?,
            location_id: id(&input.location_id)?,
        })
    }
}

fn explicit_destination<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<BinInput>, D::Error> {
    BinInput::deserialize(deserializer).map(Some)
}

fn acceptance_time(value: &str) -> Result<DateTime, StatusCode> {
    let bad_request = StatusCode::BAD_REQUEST;
    if value
        .split_once('.')
        .is_some_and(|(_, fraction)| fraction.bytes().take_while(u8::is_ascii_digit).count() > 3)
    {
        return Err(bad_request);
    }
    let instant = OffsetDateTime::parse(value, &Rfc3339).map_err(|_| bad_request)?;
    let nanos = instant.unix_timestamp_nanos();
    // The parser represents leap seconds with a sub-millisecond stand-in.
    if nanos % 1_000_000 != 0 {
        return Err(bad_request);
    }
    let millis = i64::try_from(nanos / 1_000_000).map_err(|_| bad_request)?;
    let accepted = DateTime::from_millis(millis);
    utc_timestamp(accepted).map_err(|_| bad_request)?;
    Ok(accepted)
}

async fn body<T: serde::de::DeserializeOwned>(
    request: Request,
    state: &Api,
) -> Result<T, Rejection> {
    Json::<T>::from_request(request, state)
        .await
        .map(|Json(value)| value)
        .map_err(|failure| {
            if failure.status() == StatusCode::PAYLOAD_TOO_LARGE {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            }
            .into()
        })
}

async fn prepare(
    State(state): State<Api>,
    Path(path): Path<ReceiptPath>,
    request: Request,
) -> Result<(StatusCode, Json<IntentView>), Rejection> {
    let receiving = Receiving::authorize(&state.store, &state.auth, request.headers())?;
    let line = path.parse()?;
    state.sales_line(receiving.scope(), line).await?;
    let input: PrepareBody = body(request, &state).await?;
    let ack = input
        .acknowledged_receipt_id
        .as_deref()
        .map(id)
        .transpose()?;
    let (status, intent) = match receiving
        .prepare(
            line,
            ack,
            &input.pieces,
            input.destination.map(Bin::try_from).transpose()?,
            state.peer,
        )
        .await?
    {
        Prepare::Created(intent) => (StatusCode::CREATED, intent),
        Prepare::Replay(intent) => (StatusCode::OK, intent),
    };
    Ok((status, Json(IntentView::try_from(intent)?)))
}

async fn reopen(
    State(state): State<Api>,
    Path(path): Path<ReceiptPath>,
    headers: HeaderMap,
) -> Result<Json<IntentView>, Rejection> {
    let receiving = Receiving::authorize(&state.store, &state.auth, &headers)?;
    let line = path.parse()?;
    state.sales_line(receiving.scope(), line).await?;
    let intent = receiving.reopen(line).await?.ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(IntentView::try_from(intent)?))
}

async fn confirm(
    State(state): State<Api>,
    Path(path): Path<ReceiptPath>,
    request: Request,
) -> Result<(StatusCode, Json<ReceiptView>), Rejection> {
    let receiving = Receiving::authorize(&state.store, &state.auth, request.headers())?;
    let line = path.parse()?;
    state.sales_line(receiving.scope(), line).await?;
    let input: ConfirmBody = body(request, &state).await?;
    let effective_accepted_at = input
        .effective_accepted_at
        .as_deref()
        .map(acceptance_time)
        .transpose()?;
    let (status, receipt) = match receiving
        .confirm(
            line,
            id(&input.receipt_id)?,
            &input.pieces,
            effective_accepted_at,
            input.destination.map(Bin::try_from).transpose()?,
            state.peer,
        )
        .await?
    {
        Post::Created(receipt) => (StatusCode::CREATED, receipt),
        Post::Replay(receipt) => (StatusCode::OK, receipt),
    };
    Ok((status, Json(ReceiptView::try_from(receipt)?)))
}

async fn allocation(
    State(state): State<Api>,
    Path(path): Path<ReceiptPath>,
    headers: HeaderMap,
) -> Result<Json<AllocationView>, Rejection> {
    let scope = verified_scope(&state.auth, &headers, READ_PERMISSION)?;
    let line = path.parse()?;
    let sales = state.sales_line(scope, line).await?;
    let (plan, _) = state.store.plan_destination(sales).await?;
    let (binding, allocation) = state
        .store
        .allocation_snapshot(sales, plan, line.purchase)
        .await?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(AllocationView::from_snapshot(&binding, allocation)))
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
enum IntentView {
    Prepared {
        receipt_id: Uuid,
        pieces: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        destination: Option<Bin>,
    },
    Confirmed {
        receipt: Box<ReceiptView>,
    },
}

impl TryFrom<Intent> for IntentView {
    type Error = Rejection;

    fn try_from(intent: Intent) -> Result<Self, Self::Error> {
        if let Some(receipt) = intent.confirmed {
            Ok(Self::Confirmed {
                receipt: Box::new(ReceiptView::try_from(*receipt)?),
            })
        } else {
            Ok(Self::Prepared {
                receipt_id: intent.command.receipt_id,
                pieces: intent.command.pieces.to_string(),
                destination: intent.command.bin,
            })
        }
    }
}

#[derive(Serialize)]
struct ReceiptView {
    receipt_id: Uuid,
    pieces: String,
    posted_at: String,
    allocation_after: AllocationView,
    #[serde(skip_serializing_if = "Option::is_none")]
    destination: Option<Bin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bin_stock: Option<BinStockView>,
}

#[derive(Serialize)]
struct BinStockView {
    before: Option<BinBalanceView>,
    after: BinBalanceView,
}

#[derive(Serialize)]
struct BinBalanceView {
    physical: String,
    reserved: String,
    available: String,
    stock_revision: i32,
}

impl From<CountState> for BinBalanceView {
    fn from(state: CountState) -> Self {
        Self {
            physical: state.physical.to_string(),
            reserved: state.reserved.to_string(),
            available: (state.physical - state.reserved).to_string(),
            stock_revision: state.stock_revision,
        }
    }
}

impl TryFrom<Saved> for ReceiptView {
    type Error = Rejection;

    fn try_from(receipt: Saved) -> Result<Self, Self::Error> {
        let allocation = Allocation::from_effect(&receipt.effect);
        Ok(Self {
            receipt_id: receipt.effect.command.receipt_id,
            pieces: receipt.effect.command.pieces.to_string(),
            posted_at: utc_timestamp(receipt.posted_at)?,
            allocation_after: AllocationView::from_snapshot(
                &receipt.effect.line.binding,
                allocation,
            ),
            destination: receipt.effect.command.bin,
            bin_stock: receipt.bin_stock.map(|stock| BinStockView {
                before: stock.before.map(BinBalanceView::from),
                after: BinBalanceView::from(stock.after),
            }),
        })
    }
}

fn utc_timestamp(timestamp: DateTime) -> Result<String, StatusCode> {
    let millis = i128::from(timestamp.timestamp_millis());
    let instant =
        OffsetDateTime::from_unix_timestamp_nanos(millis * 1_000_000).map_err(|_| UNAVAILABLE)?;
    instant.format(&Rfc3339).map_err(|_| UNAVAILABLE)
}

#[derive(Serialize)]
struct AllocationView {
    plan_id: Uuid,
    purchase_order_id: Uuid,
    purchase_line_id: Uuid,
    sku: String,
    revision: Option<String>,
    unit: &'static str,
    through_receipt_sequence: i32,
    receipt_allocated_pieces: String,
    line_open_pieces: String,
    plan_held_pieces: String,
    plan_remaining_shortage_pieces: String,
}

impl AllocationView {
    fn from_snapshot(binding: &Binding, allocation: Allocation) -> Self {
        let row = &binding.row.key;
        Self {
            plan_id: row.plan,
            purchase_order_id: binding.purchase.order,
            purchase_line_id: binding.purchase.line,
            sku: row.stock.item.sku.clone(),
            revision: row.stock.item.revision.clone(),
            unit: count_unit(),
            through_receipt_sequence: allocation.sequence,
            receipt_allocated_pieces: allocation.allocated.to_string(),
            line_open_pieces: allocation.open.to_string(),
            plan_held_pieces: allocation.held.to_string(),
            plan_remaining_shortage_pieces: allocation.shortage.to_string(),
        }
    }
}

enum Rejection {
    Status(StatusCode),
    Conflict(&'static str),
}

impl From<StatusCode> for Rejection {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}

impl From<Failure> for Rejection {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Request(error) => Self::from(error),
            Failure::Storage(error) => Self::from(error),
            Failure::Owner(status) => Self::from(status),
        }
    }
}

impl From<mongo::Failure> for Rejection {
    fn from(failure: mongo::Failure) -> Self {
        match failure {
            mongo::Failure::Rejected(error) => Self::from(error),
            mongo::Failure::Unavailable => Self::from(UNAVAILABLE),
        }
    }
}

impl From<Reject> for Rejection {
    fn from(error: Reject) -> Self {
        match error {
            Reject::InvalidCommand => Self::from(StatusCode::BAD_REQUEST),
            Reject::NotFound | Reject::ActorMismatch => Self::from(StatusCode::NOT_FOUND),
            Reject::IntentNotCurrent => Self::Conflict("receipt_intent_not_current"),
            Reject::IntentChanged => Self::Conflict("receipt_intent_changed"),
            Reject::OverReceipt => Self::Conflict("over_receipt"),
            Reject::PlanIneligible => Self::Conflict("plan_ineligible"),
            Reject::DestinationUnavailable => Self::Conflict("receipt_destination_unavailable"),
            Reject::InvalidSource | Reject::UnverifiedDestination | Reject::InvalidState => {
                Self::from(UNAVAILABLE)
            }
        }
    }
}

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ErrorView {
            code: &'static str,
        }
        match self {
            Self::Status(status) => status.into_response(),
            Self::Conflict(code) => {
                (StatusCode::CONFLICT, Json(ErrorView { code })).into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn acceptance_time_is_normalized_without_rounding_or_inventing_an_offset() {
        let utc = acceptance_time("2026-11-27T15:00:00.123Z").unwrap();
        assert_eq!(
            utc,
            acceptance_time("2026-11-27T16:00:00.123+01:00").unwrap()
        );
        assert_eq!(utc_timestamp(utc).unwrap(), "2026-11-27T15:00:00.123Z");
        for invalid in [
            "2026-11-27",
            "2026-11-27T15:00:00",
            "2026-11-27T15:00:00.1234Z",
            "2016-12-31T23:59:60Z",
        ] {
            assert_eq!(acceptance_time(invalid), Err(StatusCode::BAD_REQUEST));
        }
    }

    #[test]
    fn accepts_only_the_explicit_intent_and_confirm_fields() {
        assert!(
            serde_json::from_value::<PrepareBody>(
                json!({"pieces": "6", "acknowledged_receipt_id": null})
            )
            .unwrap()
            .acknowledged_receipt_id
            .is_none()
        );
        for data in [
            json!({"pieces": "6"}),
            json!({"pieces": 6, "acknowledged_receipt_id": null}),
            json!({"pieces": "6", "acknowledged_receipt_id": null, "warehouse_id": "x"}),
        ] {
            assert!(serde_json::from_value::<PrepareBody>(data).is_err());
        }
        assert!(
            serde_json::from_value::<ConfirmBody>(
                json!({"receipt_id": Uuid::new_v4(), "pieces": "6", "actor_id": "x"})
            )
            .is_err()
        );
        let canonical = Uuid::from_u128(0xabc);
        assert!(id(&canonical.to_string()).is_ok());
        assert!(id(&canonical.to_string().to_uppercase()).is_err());
        assert!(id(&canonical.simple().to_string()).is_err());
        assert!(id(&Uuid::nil().to_string()).is_err());
        assert_eq!(
            serde_json::to_value(IntentView::Prepared {
                receipt_id: canonical,
                pieces: "6".to_owned(),
                destination: None,
            })
            .unwrap(),
            json!({"state": "prepared", "receipt_id": canonical, "pieces": "6"})
        );
    }
}
