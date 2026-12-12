//! Scoped administration of Registry's startup-managed model configuration.
use super::{Config, model};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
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
};
use tokio::sync::Semaphore;

const PERMISSION: &str = "registry.workspace-model.admin";
const CONFIG_LIMIT: u64 = 16 * 1024;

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
    let body = tokio::task::spawn_blocking(move || {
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
    })
    .await
    .map_err(|_| unavailable)?
    .map_err(|_| unavailable)?;
    Ok(Json(body))
}

pub(super) fn router(
    auth: Auth,
    model: Option<Arc<model::Configuration>>,
    file: Option<ConfigFile>,
) -> Router {
    Router::new()
        .route("/v1/admin/workspace-models", get(status))
        .with_state(Arc::new(Admin {
            auth,
            model,
            file,
            reads: Arc::new(Semaphore::new(4)),
        }))
}
