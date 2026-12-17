use crate::{
    READ, Sales, command_rejection,
    domain::invoice::{Invoice, Issue},
    letterhead, scope, storage,
    store::invoice::ResultOfIssue,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use uuid::Uuid;

pub(crate) const VIEW: &str = "sales.invoice.read";

pub(crate) fn router() -> Router<Sales> {
    Router::new()
        .route("/v1/sales/orders/{id}/invoices", post(issue))
        .route("/v1/sales/invoices/{id}", get(detail))
        .layer(DefaultBodyLimit::max(16 * 1024))
}

async fn issue(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path(order): Path<Uuid>,
    input: Result<Json<Issue>, JsonRejection>,
) -> Result<(StatusCode, Json<Invoice>), StatusCode> {
    let caller = scope(&app.auth, &headers, "sales.invoice.issue")?;
    scope(&app.auth, &headers, READ)?;
    let Json(input) = input.map_err(command_rejection)?;
    if order.is_nil() || !input.valid() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let result = if let Some(old) = app
        .orders
        .invoice(caller, input.command_id)
        .await
        .map_err(storage)?
    {
        old.replay(caller, order, &input)
    } else {
        let revision = letterhead::current(&headers, caller, &app.orders).await?;
        app.orders
            .issue(caller, order, &input, revision)
            .await
            .map_err(storage)?
    };
    match result {
        ResultOfIssue::Created(value) => Ok((StatusCode::CREATED, Json(*value))),
        ResultOfIssue::Replay(value) => Ok((StatusCode::OK, Json(*value))),
        ResultOfIssue::Conflict => Err(StatusCode::CONFLICT),
        ResultOfIssue::Missing => Err(StatusCode::NOT_FOUND),
        ResultOfIssue::Invalid => Err(StatusCode::UNPROCESSABLE_ENTITY),
    }
}

async fn detail(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Invoice>, StatusCode> {
    let caller = scope(&app.auth, &headers, VIEW)?;
    app.orders
        .invoice(caller, id)
        .await
        .map_err(storage)?
        .map(|saved| Json(saved.invoice))
        .ok_or(StatusCode::NOT_FOUND)
}
