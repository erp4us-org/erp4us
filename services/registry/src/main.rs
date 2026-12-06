//! Single-instance backend proof of scoped discovery for a reviewed observer.
mod bundle;
mod lifecycle;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use erp4us_identity::{Auth, Denial, Scope};
use lifecycle::{Approval, Phase, Registration, Transition};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    env, io,
    net::Ipv4Addr,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::net::TcpListener;
use uuid::Uuid;

const MANAGE: &str = "registry.observer.manage";
const DISCOVER: &str = "registry.observer.discover";

struct Registry {
    auth: Auth,
    approval: Approval,
    registration: Mutex<Option<Registration>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Discovery<'a> {
    publisher_id: &'a str,
    bundle_sha256: &'a str,
    manifest: &'a Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Change {
    expected_revision: Uuid,
}

impl Registry {
    fn operator(&self, headers: &HeaderMap) -> Result<Scope, StatusCode> {
        let scope = self
            .auth
            .authorize(headers, MANAGE)
            .map_err(denial_status)?;
        self.approval
            .matches_operator(scope)
            .then_some(scope)
            .ok_or(StatusCode::FORBIDDEN)
    }

    fn registration(&self) -> Result<MutexGuard<'_, Option<Registration>>, StatusCode> {
        self.registration
            .lock()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }
}

fn denial_status(denial: Denial) -> StatusCode {
    match denial {
        Denial::Unauthenticated => StatusCode::UNAUTHORIZED,
        Denial::InvalidScope => StatusCode::BAD_REQUEST,
        Denial::Forbidden => StatusCode::FORBIDDEN,
    }
}

async fn request_json<T: DeserializeOwned>(request: Request) -> Result<T, StatusCode> {
    let Json(body) = tokio::time::timeout(Duration::from_secs(5), Json::from_request(request, &()))
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
        .map_err(|error| error.status())?;
    Ok(body)
}

async fn register(
    State(registry): State<Arc<Registry>>,
    request: Request,
) -> Result<Response, StatusCode> {
    let scope = registry.operator(request.headers())?;
    let submission: bundle::Submission = request_json(request).await?;
    if submission.publisher_id != registry.approval.publisher_id {
        return Err(StatusCode::FORBIDDEN);
    }
    let manifest = submission
        .verify(&registry.approval.bundle_sha256)
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let mut slot = registry.registration()?;
    if let Some(record) = slot.as_ref() {
        return Ok(Json(record).into_response());
    }
    let record = slot.insert(Registration::new(manifest, &registry.approval, scope));
    Ok((StatusCode::CREATED, Json(&*record)).into_response())
}

async fn registration(
    State(registry): State<Arc<Registry>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    registry.operator(&headers)?;
    let slot = registry.registration()?;
    let record = slot.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(record).into_response())
}

async fn discover(
    State(registry): State<Arc<Registry>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let scope = registry
        .auth
        .authorize(&headers, DISCOVER)
        .map_err(denial_status)?;
    if !registry.approval.matches_scope(scope) {
        return Err(StatusCode::NOT_FOUND);
    }
    let slot = registry.registration()?;
    let record = slot
        .as_ref()
        .filter(|record| record.phase == Phase::Active)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(Discovery {
        publisher_id: &registry.approval.publisher_id,
        bundle_sha256: &registry.approval.bundle_sha256,
        manifest: &record.manifest,
    })
    .into_response())
}

async fn change(
    registry: Arc<Registry>,
    request: Request,
    transition: Transition,
) -> Result<Response, StatusCode> {
    let scope = registry.operator(request.headers())?;
    let change: Change = request_json(request).await?;
    let mut slot = registry.registration()?;
    let record = slot.as_mut().ok_or(StatusCode::NOT_FOUND)?;
    record
        .transition(
            transition,
            change.expected_revision,
            &registry.approval,
            scope,
        )
        .map_err(|()| StatusCode::CONFLICT)?;
    Ok(Json(&*record).into_response())
}

async fn response_headers(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if response.status() == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    response
}

fn required(name: &str) -> io::Result<String> {
    env::var(name).map_err(|_| io::Error::other(format!("{name} is required")))
}

#[tokio::main]
async fn main() -> io::Result<()> {
    tracing_subscriber::fmt().json().init();
    let registry = Arc::new(Registry {
        auth: Auth::load(
            &required("ERP4US_IDENTITY_POLICY")?,
            &required("ERP4US_ISSUER_JWKS")?,
        )?,
        approval: Approval::load(&required("ERP4US_OBSERVER_APPROVAL")?)?,
        registration: Mutex::new(None),
    });
    let port = required("ERP4US_REGISTRY_PORT")?
        .parse::<u16>()
        .map_err(|_| io::Error::other("Invalid ERP4US_REGISTRY_PORT"))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    tracing::info!(
        port = listener.local_addr()?.port(),
        "Observer registry listening"
    );
    axum::serve(
        listener,
        Router::new()
            .route("/health/live", get(|| async { StatusCode::NO_CONTENT }))
            .route("/v1/registry/observer", get(discover))
            .route(
                "/v1/registry/observer/registration",
                get(registration).post(register),
            )
            .route(
                "/v1/registry/observer/activate",
                post(|State(registry), request| change(registry, request, Transition::Activate)),
            )
            .route(
                "/v1/registry/observer/deactivate",
                post(|State(registry), request| change(registry, request, Transition::Deactivate)),
            )
            .layer(DefaultBodyLimit::max(64 * 1024))
            .layer(middleware::map_response(response_headers))
            .with_state(registry),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}
