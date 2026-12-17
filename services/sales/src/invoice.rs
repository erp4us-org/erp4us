use crate::{
    PageQuery, READ, Sales, command_rejection,
    domain::invoice::{Invoice, Issue},
    domain::payment::{Item, Payment, RecordPayment},
    letterhead, scope, storage,
    store::invoice::{PaymentResult, ResultOfIssue},
};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

pub(crate) const VIEW: &str = "sales.invoice.read";

pub(crate) fn router() -> Router<Sales> {
    Router::new()
        .route("/v1/sales/orders/{id}/invoices", post(issue))
        .route("/v1/sales/invoices", get(list))
        .route(
            "/v1/sales/invoices/{id}/payments",
            get(payments).post(record),
        )
        .route("/v1/sales/invoices/{id}", get(detail))
        .route("/v1/sales/invoices/by-number/{number}", get(by_number))
        .route("/v1/sales/invoices/{id}/pdf", get(pdf))
        .route("/v1/sales/invoices/{id}/xml", get(xml))
        .layer(DefaultBodyLimit::max(16 * 1024))
}

async fn xml(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<(HeaderMap, String), StatusCode> {
    let caller = scope(&app.auth, &headers, VIEW)?;
    let invoice = app
        .orders
        .invoice(caller, id)
        .await
        .map_err(storage)?
        .ok_or(StatusCode::NOT_FOUND)?
        .invoice;
    let seller = app
        .orders
        .printed_letterhead(caller, invoice.letterhead_revision)
        .await
        .map_err(storage)?
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let xml = crate::domain::einvoice::render(&invoice, &seller)
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let mut response = HeaderMap::new();
    response.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    response.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::try_from(format!(
            "attachment; filename=\"{}.xml\"",
            invoice.invoice_number
        ))
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
    );
    Ok((response, xml))
}

async fn pdf(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<(HeaderMap, Vec<u8>), StatusCode> {
    let caller = scope(&app.auth, &headers, VIEW)?;
    let invoice = app
        .orders
        .invoice(caller, id)
        .await
        .map_err(storage)?
        .ok_or(StatusCode::NOT_FOUND)?
        .invoice;
    let profile = app
        .orders
        .printed_letterhead(caller, invoice.letterhead_revision)
        .await
        .map_err(storage)?;
    let mut response = HeaderMap::new();
    response.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/pdf"),
    );
    response.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::try_from(format!(
            "inline; filename=\"{}.pdf\"",
            invoice.invoice_number
        ))
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
    );
    Ok((
        response,
        crate::domain::render_invoice(&invoice, profile.as_ref()),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    after: Option<Uuid>,
    limit: Option<u8>,
    #[serde(default)]
    unpaid: bool,
    #[serde(default)]
    overdue: bool,
}

#[derive(Serialize)]
struct Page {
    items: Vec<Item>,
    next_after: Option<Uuid>,
}

async fn list(
    State(app): State<Sales>,
    headers: HeaderMap,
    query: Result<Query<List>, QueryRejection>,
) -> Result<Json<Page>, StatusCode> {
    let caller = scope(&app.auth, &headers, VIEW)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let (after, limit) = PageQuery {
        after: query.after,
        limit: query.limit,
    }
    .bounds()?;
    let (items, next_after) = app
        .orders
        .items(
            caller,
            after,
            limit,
            OffsetDateTime::now_utc().date(),
            query.unpaid,
            query.overdue,
        )
        .await
        .map_err(storage)?;
    Ok(Json(Page { items, next_after }))
}

#[derive(Serialize)]
struct Ledger {
    item: Item,
    payments: Vec<Payment>,
}

async fn payments(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Ledger>, StatusCode> {
    let caller = scope(&app.auth, &headers, VIEW)?;
    let saved = app
        .orders
        .invoice(caller, id)
        .await
        .map_err(storage)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(Ledger {
        item: saved.item(OffsetDateTime::now_utc().date()),
        payments: saved.payments.into_iter().map(|p| p.entry).collect(),
    }))
}

async fn record(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<RecordPayment>, JsonRejection>,
) -> Result<Json<Payment>, StatusCode> {
    let caller = scope(&app.auth, &headers, "sales.payment.record")?;
    scope(&app.auth, &headers, VIEW)?;
    let Json(input) = body.map_err(command_rejection)?;
    if !input.valid(OffsetDateTime::now_utc().date()) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    match app
        .orders
        .record_payment(caller, id, input)
        .await
        .map_err(storage)?
    {
        PaymentResult::Saved(payment) => Ok(Json(payment)),
        PaymentResult::Conflict => Err(StatusCode::CONFLICT),
        PaymentResult::Missing => Err(StatusCode::NOT_FOUND),
    }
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

async fn by_number(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path(number): Path<String>,
) -> Result<Json<Invoice>, StatusCode> {
    let caller = scope(&app.auth, &headers, VIEW)?;
    app.orders
        .invoice_by_number(caller, &number)
        .await
        .map_err(storage)?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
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
