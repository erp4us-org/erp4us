//! Scoped administration of Registry's startup-managed model configuration.
use super::{Config, model};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path as RoutePath, Request, State, rejection::PathRejection},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use erp4us_identity::Auth;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{Mutex, Semaphore},
    time::{Instant, timeout},
};

const PERMISSION: &str = "registry.workspace-model.admin";
const CONFIG_LIMIT: u64 = 16 * 1024;
const REQUEST_DEADLINE: Duration = Duration::from_secs(2);

pub(super) struct ConfigFile {
    path: PathBuf,
    effective_digest: [u8; 32],
}

impl ConfigFile {
    pub(super) fn load(path: PathBuf) -> io::Result<(Config, Self)> {
        let bytes = read_config(&path)?;
        let config = serde_json::from_slice(&bytes).map_err(|_| invalid_config())?;
        Ok((
            config,
            Self {
                path,
                effective_digest: Sha256::digest(&bytes).into(),
            },
        ))
    }

    fn status(&self) -> FileStatus {
        match read_config(&self.path) {
            Ok(bytes) if self.effective_digest == <[u8; 32]>::from(Sha256::digest(&bytes)) => {
                FileStatus::Unchanged
            }
            Ok(_) => FileStatus::RestartRequired,
            Err(_) => FileStatus::Unavailable,
        }
    }
}

fn invalid_config() -> io::Error {
    io::Error::other("Invalid workspace intent configuration")
}

fn read_config(path: &Path) -> io::Result<Vec<u8>> {
    if !path.metadata().map_err(|_| invalid_config())?.is_file() {
        return Err(invalid_config());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| invalid_config())?
        .take(CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid_config())?;
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(invalid_config());
    }
    Ok(bytes)
}

struct Admin {
    auth: Auth,
    model: Option<Arc<model::Configuration>>,
    file: Option<ConfigFile>,
    reads: Arc<Semaphore>,
    next_probe: Mutex<Option<Instant>>,
}

impl Admin {
    fn authorize(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        let scope = self
            .auth
            .authorize(headers, PERMISSION)
            .map_err(crate::denial_status)?;
        if self
            .model
            .as_ref()
            .is_some_and(|model| !model.operator.scope.includes(scope))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum FileStatus {
    NotConfigured,
    Unchanged,
    RestartRequired,
    Unavailable,
}

#[derive(Serialize)]
struct Status<T> {
    configuration_management: &'static str,
    configuration_file: FileStatus,
    effective: Option<T>,
}

async fn status(
    State(admin): State<Arc<Admin>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    admin.authorize(&headers)?;
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let permit = Arc::clone(&admin.reads)
        .try_acquire_owned()
        .map_err(|_| unavailable)?;
    // Keep file I/O and the ledger mutex (also held during writes) off the executor.
    let read = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        serde_json::to_value(Status {
            configuration_management: "operator_file_restart",
            configuration_file: admin
                .file
                .as_ref()
                .map_or(FileStatus::NotConfigured, ConfigFile::status),
            effective: admin
                .model
                .as_deref()
                .map(model::Configuration::operator_status),
        })
    });
    let body = timeout(REQUEST_DEADLINE, read)
        .await
        .map_err(|_| unavailable)?
        .map_err(|_| unavailable)?
        .map_err(|_| unavailable)?;
    Ok(Json(body))
}

#[derive(Serialize)]
struct TestResult {
    observation: model::Observation,
}

async fn connection_test(
    State(admin): State<Arc<Admin>>,
    role: Result<RoutePath<model::Role>, PathRejection>,
    request: Request,
) -> Result<Json<TestResult>, StatusCode> {
    admin.authorize(request.headers())?;
    let RoutePath(role) = role.map_err(|_| StatusCode::BAD_REQUEST)?;
    let probe = admin
        .model
        .as_ref()
        .and_then(|model| model.connection_test(role))
        .ok_or(StatusCode::CONFLICT)?;
    timeout(REQUEST_DEADLINE, to_bytes(request.into_body(), 0))
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    let busy = StatusCode::TOO_MANY_REQUESTS;
    let mut next = admin.next_probe.try_lock().map_err(|_| busy)?;
    let now = Instant::now();
    if next.is_some_and(|next| next > now) {
        return Err(busy);
    }
    *next = Some(now + Duration::from_secs(5));
    Ok(Json(TestResult {
        observation: probe.run().await,
    }))
}

pub(super) fn router(
    auth: Auth,
    model: Option<Arc<model::Configuration>>,
    file: Option<ConfigFile>,
) -> Router {
    Router::new()
        .route("/v1/admin/workspace-models", get(status))
        .route(
            "/v1/admin/workspace-models/{role}/connection-test",
            post(connection_test),
        )
        .with_state(Arc::new(Admin {
            auth,
            model,
            file,
            reads: Arc::new(Semaphore::new(4)),
            next_probe: Mutex::new(None),
        }))
}
