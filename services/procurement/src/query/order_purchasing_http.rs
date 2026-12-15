//! What a Sales order is missing, the purchase proposal for it, and the purchase orders raised
//! for it. Reads never write; drafts, issue and cancellation are explicit commands.
use super::{
    Api, ISSUE_PURCHASE_PERMISSION, LOOKUP_TIMEOUT, READ_PARTNERS_PERMISSION, SAVE_TIMEOUT,
    authorize, before, bounded, purchase_identity,
};
use crate::{
    Scope,
    budget_policy::JsonObject,
    material_plan::{canonical_id, canonical_uuid},
    order_purchasing::{
        Availability, Proposal, UnresolvedPart, availability, owners, propose,
        store::{Change, Failure, MAX_PAGE, PurchaseOrder, Selection, State as OrderState},
    },
};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, FromRequest, Path, Query, Request, State, rejection::QueryRejection,
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    routing::{get, post},
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;

const DRAFT_PERMISSION: &str = "procurement.purchase-order.draft.write";
const ARTICLE_READ_PERMISSION: &str = "master-data.article.read";
const INVENTORY_READ_PERMISSION: &str = "inventory.reservation.read";
const BODY_LIMIT: usize = 2 * 1024;
const MAX_REASON: usize = 500;

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route(
            "/v1/procurement/sales-orders/{order_id}/availability",
            get(read_availability),
        )
        .route(
            "/v1/procurement/sales-orders/{order_id}/purchase-proposal",
            get(read_proposal),
        )
        .route(
            "/v1/procurement/sales-orders/{order_id}/purchase-orders",
            post(create_drafts).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route("/v1/procurement/order-purchase-orders", get(list))
        .route(
            "/v1/procurement/order-purchase-orders/{id}",
            get(read_order),
        )
        .route(
            "/v1/procurement/order-purchase-orders/{id}/issue",
            post(issue).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route(
            "/v1/procurement/order-purchase-orders/{id}/cancellation",
            post(cancel).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
}

impl From<Failure> for StatusCode {
    fn from(error: Failure) -> Self {
        match error {
            Failure::Invalid => Self::BAD_REQUEST,
            Failure::NotFound => Self::NOT_FOUND,
            Failure::Conflict => Self::CONFLICT,
            Failure::Unavailable => Self::SERVICE_UNAVAILABLE,
        }
    }
}

/// Business dates of purchase orders are UTC calendar days.
fn today() -> Date {
    Timestamp::now().to_zoned_datetime(TimeZone::UTC).date()
}

fn id(value: &str) -> Result<Uuid, StatusCode> {
    canonical_uuid(value).ok_or(StatusCode::BAD_REQUEST)
}

fn bearer(headers: &HeaderMap) -> Result<HeaderValue, StatusCode> {
    headers
        .get(header::AUTHORIZATION)
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)
}

/// The caller must be allowed to read what the answer is made of, in each owner.
fn reader(api: &Api, headers: &HeaderMap, proposal: bool) -> Result<Scope, StatusCode> {
    let identity = purchase_identity(&api.auth, headers, false)?;
    authorize(&api.auth, headers, INVENTORY_READ_PERMISSION)?;
    if proposal {
        authorize(&api.auth, headers, ARTICLE_READ_PERMISSION)?;
        authorize(&api.auth, headers, READ_PARTNERS_PERMISSION)?;
    }
    Ok(identity.into())
}

async fn current_availability(
    api: &Api,
    bearer: &HeaderValue,
    scope: Scope,
    order_id: Uuid,
) -> Result<
    (
        Availability,
        std::collections::HashMap<crate::order_purchasing::Part, crate::order_purchasing::OnOrder>,
    ),
    StatusCode,
> {
    let coverage = api.inventory.coverage(bearer, scope, order_id).await?;
    let on_order = api.order_purchases.on_order(scope, order_id).await?;
    let view = availability(&coverage, &on_order).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok((view, on_order))
}

async fn current_proposal(
    bearer: &HeaderValue,
    view: &Availability,
    scope: Scope,
    deadline: Instant,
) -> Result<Proposal, StatusCode> {
    let mut skus: Vec<String> = view
        .parts
        .iter()
        .filter(|part| part.missing.0 > 0)
        .map(|part| part.part.sku.clone())
        .collect();
    skus.sort();
    skus.dedup();
    let facts = owners::articles(bearer, scope, skus.into_iter()).await?;
    before(deadline)?;
    let suppliers = owners::suppliers(
        bearer,
        scope,
        facts
            .values()
            .flatten()
            .filter_map(|facts| facts.preferred_supplier)
            .map(|supplier| supplier.partner_id),
    )
    .await?;
    propose(view, &facts, &suppliers, today()).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn read_availability(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(order_id): Path<String>,
) -> Result<Json<Availability>, StatusCode> {
    let scope = reader(&api, &headers, false)?;
    let order_id = id(&order_id)?;
    let bearer = bearer(&headers)?;
    bounded(
        &api.operations.clone(),
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            let (view, _) = current_availability(&api, &bearer, scope, order_id).await?;
            Ok(Json(view))
        },
    )
    .await
}

async fn read_proposal(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(order_id): Path<String>,
) -> Result<Json<Proposal>, StatusCode> {
    let scope = reader(&api, &headers, true)?;
    let order_id = id(&order_id)?;
    let bearer = bearer(&headers)?;
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    bounded(&api.operations.clone(), deadline, async move {
        let (view, _) = current_availability(&api, &bearer, scope, order_id).await?;
        before(deadline)?;
        Ok(Json(
            current_proposal(&bearer, &view, scope, deadline).await?,
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateDrafts {
    #[serde(with = "canonical_id")]
    command_id: Uuid,
}

#[derive(Serialize)]
struct CreatedDrafts {
    sales_order_id: Uuid,
    command_id: Uuid,
    purchase_orders: Vec<PurchaseOrder>,
    unresolved: Vec<UnresolvedPart>,
}

async fn body<T: for<'de> Deserialize<'de>>(api: &Api, request: Request) -> Result<T, StatusCode> {
    let Json(JsonObject(command)) = Json::<JsonObject<T>>::from_request(request, api)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(command)
}

async fn create_drafts(
    State(api): State<Api>,
    Path(order_id): Path<String>,
    request: Request,
) -> Result<(StatusCode, Json<CreatedDrafts>), StatusCode> {
    let headers = request.headers().clone();
    let identity = purchase_identity(&api.auth, &headers, false)?;
    authorize(&api.auth, &headers, DRAFT_PERMISSION)?;
    let scope = reader(&api, &headers, true)?;
    let order_id = id(&order_id)?;
    let bearer = bearer(&headers)?;
    let command: CreateDrafts = body(&api, request).await?;
    let actor = identity.actor;
    let deadline = Instant::now() + SAVE_TIMEOUT;
    bounded(&api.operations.clone(), deadline, async move {
        let created = match api
            .order_purchases
            .created(scope, actor, order_id, command.command_id)
            .await?
        {
            Some(created) => created,
            None => {
                let (view, basis) = current_availability(&api, &bearer, scope, order_id).await?;
                before(deadline)?;
                let proposal = current_proposal(&bearer, &view, scope, deadline).await?;
                before(deadline)?;
                api.order_purchases
                    .create_drafts(
                        api.terms.guard(),
                        scope,
                        actor,
                        order_id,
                        command.command_id,
                        basis,
                        (proposal.purchase_orders, proposal.unresolved),
                        deadline,
                    )
                    .await?
            }
        };
        let today = today();
        let mut purchase_orders = Vec::with_capacity(created.purchase_order_ids.len());
        for id in &created.purchase_order_ids {
            purchase_orders.push(api.order_purchases.get(scope, *id, today).await?);
        }
        let status = if created.replay {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        };
        Ok((
            status,
            Json(CreatedDrafts {
                sales_order_id: order_id,
                command_id: command.command_id,
                purchase_orders,
                unresolved: created.unresolved,
            }),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    sales_order_id: Option<String>,
    supplier_id: Option<String>,
    state: Option<OrderState>,
    overdue: Option<bool>,
    after: Option<String>,
    limit: Option<usize>,
}

#[derive(Serialize)]
struct Page {
    items: Vec<PurchaseOrder>,
    next_cursor: Option<Uuid>,
}

async fn list(
    State(api): State<Api>,
    headers: HeaderMap,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Page>, StatusCode> {
    let scope: Scope = purchase_identity(&api.auth, &headers, false)?.into();
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let limit = query.limit.unwrap_or(20);
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let selection = Selection {
        sales_order_id: query.sales_order_id.as_deref().map(id).transpose()?,
        supplier_id: query.supplier_id.as_deref().map(id).transpose()?,
        state: query.state,
        overdue: query.overdue.unwrap_or(false),
        after: query.after.as_deref().map(id).transpose()?,
        limit,
    };
    bounded(
        &api.operations.clone(),
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            let mut items = api.order_purchases.list(scope, &selection, today()).await?;
            let more = items.len() > limit;
            items.truncate(limit);
            let next_cursor = items
                .last()
                .filter(|_| more)
                .map(|order| order.purchase_order_id);
            Ok(Json(Page { items, next_cursor }))
        },
    )
    .await
}

async fn read_order(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(order): Path<String>,
) -> Result<Json<PurchaseOrder>, StatusCode> {
    let scope: Scope = purchase_identity(&api.auth, &headers, false)?.into();
    let order = id(&order)?;
    bounded(
        &api.operations.clone(),
        Instant::now() + LOOKUP_TIMEOUT,
        async move { Ok(Json(api.order_purchases.get(scope, order, today()).await?)) },
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Issue {
    #[serde(with = "canonical_id")]
    command_id: Uuid,
    expected_revision: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    #[serde(with = "canonical_id")]
    command_id: Uuid,
    expected_revision: i32,
    reason: String,
}

fn valid_reason(reason: &str) -> bool {
    (1..=MAX_REASON).contains(&reason.chars().count())
        && reason.trim() == reason
        && !reason.chars().any(char::is_control)
}

async fn change(
    api: Api,
    path: String,
    request: Request,
    cancel: bool,
) -> Result<Json<PurchaseOrder>, StatusCode> {
    let identity = purchase_identity(&api.auth, request.headers(), true)?;
    authorize(&api.auth, request.headers(), ISSUE_PURCHASE_PERMISSION)?;
    let order = id(&path)?;
    let (command_id, expected_revision, change) = if cancel {
        let command: Cancel = body(&api, request).await?;
        if !valid_reason(&command.reason) {
            return Err(StatusCode::BAD_REQUEST);
        }
        (
            command.command_id,
            command.expected_revision,
            Change::Cancel(command.reason),
        )
    } else {
        let command: Issue = body(&api, request).await?;
        (command.command_id, command.expected_revision, Change::Issue)
    };
    if expected_revision < 1 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let scope: Scope = identity.into();
    let deadline = Instant::now() + SAVE_TIMEOUT;
    bounded(&api.operations.clone(), deadline, async move {
        let order = api
            .order_purchases
            .change(
                api.terms.guard(),
                api.terms.purchases(),
                scope,
                identity.actor,
                order,
                command_id,
                expected_revision,
                change,
                today(),
                deadline,
            )
            .await?;
        Ok(Json(order))
    })
    .await
}

async fn issue(
    State(api): State<Api>,
    Path(order): Path<String>,
    request: Request,
) -> Result<Json<PurchaseOrder>, StatusCode> {
    change(api, order, request, false).await
}

async fn cancel(
    State(api): State<Api>,
    Path(order): Path<String>,
    request: Request,
) -> Result<Json<PurchaseOrder>, StatusCode> {
    change(api, order, request, true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancellation_reason_is_plain_bounded_text() {
        assert!(valid_reason("Customer withdrew the order"));
        for invalid in ["", " padded", "line\nbreak", &"x".repeat(MAX_REASON + 1)] {
            assert!(!valid_reason(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn list_queries_are_strict() {
        let parse = |query: &str| {
            Query::<ListQuery>::try_from_uri(&format!("/x?{query}").parse().unwrap()).is_ok()
        };
        assert!(parse("overdue=true&state=issued&limit=5"));
        assert!(!parse("state=received"));
        assert!(!parse("tenant_id=x"));
        assert!(!parse("overdue=yes"));
    }
}
