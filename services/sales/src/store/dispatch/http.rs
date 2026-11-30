//! Unmounted HTTP boundary for the proposed Sales dispatch contract.

use super::{
    LineKey, Reject, Request, VerifiedShipComplete,
    persistence::{Accepted, DispatchStore, Outcome},
    wire::ActorKind,
};
use crate::{READ, command_rejection, domain::Unit};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, FromRequest, FromRequestParts, Path, Request as HttpRequest, State,
    },
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use erp4us_identity::{Auth, Scope};
use serde::{Deserialize, Serialize};
use std::{future::Future, sync::Arc};
use uuid::Uuid;

const ROUTE: &str = "/v1/sales/orders/{order_id}/lines/{line_id}/dispatch";
const DISPATCH: &str = "sales.order.dispatch";
const BODY_LIMIT: usize = 1024;

/// Reviewed attribution for a dispatcher, separate from the operation grants.
pub(super) struct DispatcherBinding {
    pub(super) scope: Scope,
    pub(super) kind: ActorKind,
}

struct Api<S> {
    auth: Auth,
    store: S,
    fixture_terms: Option<VerifiedShipComplete>,
    dispatchers: Vec<DispatcherBinding>,
}

/// Inject the verified term from the persisted synthetic fixture explicitly.
/// Absence denies new dispatches; existing records remain accessible.
pub(super) fn router(
    auth: Auth,
    store: DispatchStore,
    fixture_terms: Option<VerifiedShipComplete>,
    dispatchers: Vec<DispatcherBinding>,
) -> Router {
    routes(Api {
        auth,
        store,
        fixture_terms,
        dispatchers,
    })
}

fn routes<S: Records>(api: Api<S>) -> Router {
    Router::new()
        .route(
            ROUTE,
            get(get_dispatch::<S>)
                .post(post_dispatch::<S>)
                .layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .layer(middleware::from_fn(private_response))
        .with_state(Arc::new(api))
}

async fn private_response(request: HttpRequest, next: Next) -> Response {
    let mut response = next.run(request).await;
    if response.status() == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

trait Records: Send + Sync + 'static {
    fn by_line(
        &self,
        line: LineKey,
    ) -> impl Future<Output = Result<Option<Accepted>, Reject>> + Send;

    fn accept(
        &self,
        request: Request,
        terms: Option<VerifiedShipComplete>,
        kind: ActorKind,
    ) -> impl Future<Output = Result<Outcome, Reject>> + Send;
}

impl Records for DispatchStore {
    async fn by_line(&self, line: LineKey) -> Result<Option<Accepted>, Reject> {
        self.by_line(line).await
    }

    async fn accept(
        &self,
        request: Request,
        terms: Option<VerifiedShipComplete>,
        kind: ActorKind,
    ) -> Result<Outcome, Reject> {
        self.accept(request, terms, kind).await
    }
}

fn read_scope(auth: &Auth, headers: &HeaderMap) -> Result<Scope, StatusCode> {
    let scope = crate::scope(auth, headers, READ)?;
    if scope.tenant.is_nil() || scope.organization.is_nil() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if scope.actor.is_nil() {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(scope)
}

fn dispatcher_kind(bindings: &[DispatcherBinding], scope: Scope) -> Result<ActorKind, StatusCode> {
    let mut matching = bindings.iter().filter(|binding| {
        binding.scope.tenant == scope.tenant
            && binding.scope.organization == scope.organization
            && binding.scope.actor == scope.actor
    });
    match (matching.next(), matching.next()) {
        (Some(binding), None) => Ok(binding.kind),
        _ => Err(StatusCode::FORBIDDEN),
    }
}

#[derive(Deserialize)]
struct LinePath {
    order_id: String,
    line_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchBody {
    command_id: String,
    expected_revision: u32,
    pieces: String,
}

fn id(raw: &str) -> Result<Uuid, StatusCode> {
    Uuid::try_parse(raw)
        .ok()
        .filter(|parsed| !parsed.is_nil() && parsed.to_string() == raw)
        .ok_or(StatusCode::BAD_REQUEST)
}

async fn selected(parts: &mut Parts, scope: Scope) -> Result<LineKey, StatusCode> {
    let Path(path) = Path::<LinePath>::from_request_parts(parts, &())
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(LineKey::in_scope(
        scope,
        id(&path.order_id)?,
        id(&path.line_id)?,
    ))
}

async fn get_dispatch<S: Records>(
    State(api): State<Arc<Api<S>>>,
    request: HttpRequest,
) -> Result<Json<DispatchView>, Rejection> {
    let scope = read_scope(&api.auth, request.headers())?;
    let (mut parts, _) = request.into_parts();
    let line = selected(&mut parts, scope).await?;
    let saved = api
        .store
        .by_line(line)
        .await?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(DispatchView::from(saved)))
}

async fn post_dispatch<S: Records>(
    State(api): State<Arc<Api<S>>>,
    request: HttpRequest,
) -> Result<(StatusCode, Json<DispatchView>), Rejection> {
    let scope = read_scope(&api.auth, request.headers())?;
    crate::scope(&api.auth, request.headers(), DISPATCH)?;
    let kind = dispatcher_kind(&api.dispatchers, scope)?;

    let (mut parts, body) = request.into_parts();
    let line = selected(&mut parts, scope).await?;
    let Json(input) = Json::<DispatchBody>::from_request(HttpRequest::from_parts(parts, body), &())
        .await
        .map_err(command_rejection)?;
    let command = Request::new(
        scope,
        line.order_id,
        line.line_id,
        id(&input.command_id)?,
        input.expected_revision,
        &input.pieces,
    )?;
    let (status, saved) = match api.store.accept(command, api.fixture_terms, kind).await? {
        Outcome::Created(saved) => (StatusCode::ACCEPTED, saved),
        Outcome::Replay(saved) => (StatusCode::OK, saved),
    };
    Ok((status, Json(DispatchView::from(saved))))
}

#[derive(Serialize)]
struct DispatchSnapshot {
    dispatch_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
    order_revision: u32,
    terms: &'static str,
    sku: String,
    product_revision: String,
    unit: Unit,
    pieces: String,
    requested_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
enum DispatchView {
    Pending {
        #[serde(flatten)]
        snapshot: DispatchSnapshot,
    },
    Shipped {
        #[serde(flatten)]
        snapshot: DispatchSnapshot,
        posting_id: Uuid,
        posted_at: String,
    },
}

impl From<Accepted> for DispatchView {
    fn from(saved: Accepted) -> Self {
        let posting = saved.posting().map(|(id, at)| (id, at.to_owned()));
        let intent = saved.dispatch.intent;
        let request = intent.request;
        let snapshot = DispatchSnapshot {
            dispatch_id: saved.dispatch.id,
            order_id: request.line.order_id,
            line_id: request.line.line_id,
            order_revision: request.expected_revision,
            terms: "ship-complete",
            sku: intent.sku,
            product_revision: intent.product_revision,
            unit: intent.unit,
            pieces: request.pieces.to_string(),
            requested_at: saved.requested_at,
        };
        match posting {
            None => Self::Pending { snapshot },
            Some((posting_id, posted_at)) => Self::Shipped {
                snapshot,
                posting_id,
                posted_at,
            },
        }
    }
}

enum Rejection {
    Status(StatusCode),
    Owner(Reject),
}

impl From<StatusCode> for Rejection {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}

impl From<Reject> for Rejection {
    fn from(reject: Reject) -> Self {
        Self::Owner(reject)
    }
}

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct Conflict {
            code: &'static str,
        }

        let code = match self {
            Self::Status(status) => return status.into_response(),
            Self::Owner(Reject::InvalidRequest) => return StatusCode::BAD_REQUEST.into_response(),
            Self::Owner(Reject::OrderLineNotFound) => return StatusCode::NOT_FOUND.into_response(),
            Self::Owner(Reject::Unavailable) => {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            Self::Owner(Reject::OrderChanged) => "order_changed",
            Self::Owner(Reject::DispatchIneligible) => "dispatch_ineligible",
            Self::Owner(Reject::ShipCompleteRequired) => "ship_complete_required",
            Self::Owner(Reject::DispatchConflict) => "dispatch_conflict",
        };
        (StatusCode::CONFLICT, Json(Conflict { code })).into_response()
    }
}

pub(super) mod tests;
