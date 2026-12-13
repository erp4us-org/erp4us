//! The business Workspace's read model and personal state for frozen Inventory shortages.
mod receiver;
mod store;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
    routing::{get, put},
};
use erp4us_identity::{Auth, Scope};
use mongodb::Database;
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    sync::{Semaphore, SemaphorePermit, watch},
    task::JoinHandle,
    time::Instant,
};
use uuid::Uuid;

const DEADLINE: Duration = Duration::from_secs(3);
const READY_FOR: Duration = Duration::from_secs(4);
const CODE: &str = "inventory.material-shortage";
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

struct WorkspaceInbox {
    auth: Auth,
    enabled: Option<Enabled>,
    requests: Semaphore,
}

struct Enabled {
    producer: Scope,
    store: store::Store,
    ready: watch::Receiver<Option<Instant>>,
}

pub(super) fn load(auth: Auth, database: Database) -> io::Result<(Router, Option<JoinHandle<()>>)> {
    let (enabled, worker) = match receiver::Config::load()? {
        Some(config) => {
            let (health, ready) = watch::channel(None);
            let store = store::Store::new(&database);
            let producer = config.producer;
            let worker = tokio::spawn(receiver::run(config, store.clone(), health));
            (
                Some(Enabled {
                    producer,
                    store,
                    ready,
                }),
                Some(worker),
            )
        }
        None => (None, None),
    };
    let state = Arc::new(WorkspaceInbox {
        auth,
        enabled,
        requests: Semaphore::new(8),
    });
    Ok((
        Router::new()
            .route("/v1/workspace/notifications", get(list))
            .route("/v1/workspace/notifications/count", get(count))
            .route("/v1/workspace/notifications/{id}/state", put(advance))
            .layer(DefaultBodyLimit::max(256))
            .with_state(state),
        worker,
    ))
}

impl WorkspaceInbox {
    fn access(
        &self,
        headers: &HeaderMap,
    ) -> Result<(&store::Store, Scope, SemaphorePermit<'_>), StatusCode> {
        let scope = self
            .auth
            .authorize(headers, "inventory.material-plan.read")
            .map_err(super::denial_status)?;
        self.auth
            .authorize(headers, "manufacturing.plan.read")
            .map_err(super::denial_status)?;
        let enabled = self.enabled.as_ref().ok_or(UNAVAILABLE)?;
        if scope.tenant != enabled.producer.tenant
            || scope.organization != enabled.producer.organization
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if !enabled
            .ready
            .borrow()
            .is_some_and(|at| at.elapsed() < READY_FOR)
        {
            return Err(UNAVAILABLE);
        }
        let slot = self
            .requests
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        Ok((&enabled.store, scope, slot))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    #[serde(default = "page_size")]
    limit: u32,
    cursor: Option<String>,
}

fn page_size() -> u32 {
    25
}

fn canonical_id(value: &str) -> Result<Uuid, StatusCode> {
    Uuid::try_parse(value)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == value)
        .ok_or(StatusCode::BAD_REQUEST)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    items: Vec<Notification>,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
struct Count {
    total: usize,
    unread: usize,
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Notification {
    id: String,
    code: &'static str,
    category: &'static str,
    severity: &'static str,
    occurred_at: String,
    correlation_id: String,
    parameters: Parameters,
    evidence: Evidence,
    state: PersonalState,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Parameters {
    uncovered_materials: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Evidence {
    kind: &'static str,
    order_id: String,
    line_id: String,
    plan_id: String,
    path: String,
}

#[derive(Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum PersonalState {
    Unread,
    Read,
    Acknowledged,
}

impl TryFrom<i32> for PersonalState {
    type Error = StatusCode;

    fn try_from(value: i32) -> Result<Self, StatusCode> {
        match value {
            0 => Ok(Self::Unread),
            1 => Ok(Self::Read),
            2 => Ok(Self::Acknowledged),
            _ => Err(UNAVAILABLE),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Advance {
    Read = 1,
    Acknowledged = 2,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    state: Advance,
}

async fn list(
    State(inbox): State<Arc<WorkspaceInbox>>,
    headers: HeaderMap,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Json<Page>, StatusCode> {
    let (store, scope, _slot) = inbox.access(&headers)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    if !(1..=50).contains(&query.limit) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let cursor = query
        .cursor
        .as_deref()
        .map(store::Position::parse)
        .transpose()?;
    let (items, next_cursor) = store.page(scope, query.limit, cursor).await?;
    Ok(Json(Page { items, next_cursor }))
}

async fn count(
    State(inbox): State<Arc<WorkspaceInbox>>,
    headers: HeaderMap,
) -> Result<Json<Count>, StatusCode> {
    let (store, scope, _slot) = inbox.access(&headers)?;
    store.count(scope).await.map(Json)
}

async fn advance(
    State(inbox): State<Arc<WorkspaceInbox>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<StatusCode, StatusCode> {
    let (store, scope, _slot) = inbox.access(request.headers())?;
    let id = canonical_id(&id)?;
    let change: Change = super::request_json(request).await?;
    store.advance(scope, id, change.state).await?;
    Ok(StatusCode::NO_CONTENT)
}
