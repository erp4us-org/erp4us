//! Owner-side confirmation boundary for one service. Host control is unavailable.

use super::{platform_denial, unix_ms};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Extension, Request, State, rejection::JsonRejection},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use erp4us_identity::{Auth, ORGANIZATION_HEADER, TENANT_HEADER};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const PERMISSION: &str = "platform.service.restart";
const VALIDITY_MS: u64 = 60_000;
const VALIDITY: Duration = Duration::from_millis(VALIDITY_MS);
const RETENTION: Duration = Duration::from_secs(300);
const MAX_PLANS: usize = 128;

#[derive(Clone, Copy, Deserialize, Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum ServiceId {
    Manufacturing,
}

#[derive(Clone, Copy, Deserialize, Serialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Target {
    deployment_id: Uuid,
    service_id: ServiceId,
}

#[derive(Clone, Copy, Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "states supplied by a future reviewed host adapter"
    )
)]
enum RuntimeState {
    Running,
    Exited,
}

#[derive(Clone, Copy, Serialize, Debug, PartialEq, Eq)]
struct Snapshot {
    revision: Uuid,
    state: RuntimeState,
}

#[derive(Clone, Copy, Serialize, Debug)]
struct Preview {
    preview_id: Uuid,
    target: Target,
    snapshot: Snapshot,
    expires_at_unix_ms: u64,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    preview_id: Uuid,
    target: Target,
    confirm_restart: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "outcomes supplied by a future reviewed host adapter"
    )
)]
enum HostError {
    Unavailable,
    StateChanged,
    RecoveryRequired,
}

trait Host: Send + Sync {
    fn snapshot(&self, target: Target) -> Result<Snapshot, HostError>;

    // Compare the entire snapshot and check expiry under the shared lifecycle lock
    // before changing anything. Ok requires verification of the restarted service.
    // Unavailable must mean no mutation; uncertainty after dispatch requires recovery.
    fn compare_and_restart(&self, actor: Uuid, preview: Preview) -> Result<(), HostError>;
}

struct UnavailableHost;

impl Host for UnavailableHost {
    fn snapshot(&self, _: Target) -> Result<Snapshot, HostError> {
        Err(HostError::Unavailable)
    }

    fn compare_and_restart(&self, _: Uuid, _: Preview) -> Result<(), HostError> {
        Err(HostError::Unavailable)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    RestartVerified,
    RecoveryRequired,
    InvalidRequest,
    ConfirmationRequired,
    TargetDenied,
    PreviewGone,
    StateChanged,
    HostUnavailable,
    OwnerUnavailable,
}

impl From<HostError> for Reason {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Unavailable => Self::HostUnavailable,
            HostError::StateChanged => Self::StateChanged,
            HostError::RecoveryRequired => Self::RecoveryRequired,
        }
    }
}

impl IntoResponse for Reason {
    fn into_response(self) -> Response {
        let (status, state) = match self {
            Self::RestartVerified => (StatusCode::OK, "restarted"),
            Self::RecoveryRequired => (StatusCode::SERVICE_UNAVAILABLE, "recovery_required"),
            Self::InvalidRequest | Self::ConfirmationRequired => {
                (StatusCode::BAD_REQUEST, "not_started")
            }
            Self::TargetDenied => (StatusCode::FORBIDDEN, "not_started"),
            Self::PreviewGone => (StatusCode::GONE, "not_started"),
            Self::StateChanged => (StatusCode::CONFLICT, "not_started"),
            Self::HostUnavailable | Self::OwnerUnavailable => {
                (StatusCode::SERVICE_UNAVAILABLE, "not_started")
            }
        };
        (
            status,
            Json(Progress {
                state,
                reason: self,
            }),
        )
            .into_response()
    }
}

#[derive(Serialize)]
struct Progress {
    state: &'static str,
    reason: Reason,
}

struct Plan {
    actor: Uuid,
    preview: Preview,
    issued: Instant,
    outcome: Option<Reason>,
}

struct Boundary {
    deployment: Option<Uuid>,
    host: Box<dyn Host>,
    plans: Mutex<HashMap<Uuid, Plan>>,
}

impl Boundary {
    fn new(deployment: Option<Uuid>, host: impl Host + 'static) -> Self {
        Self {
            deployment,
            host: Box::new(host),
            plans: Mutex::default(),
        }
    }

    fn check_target(&self, target: Target) -> Result<(), Reason> {
        if target.deployment_id.is_nil() {
            return Err(Reason::InvalidRequest);
        }
        match self.deployment {
            Some(id) if id == target.deployment_id => Ok(()),
            Some(_) => Err(Reason::TargetDenied),
            None => Err(Reason::HostUnavailable),
        }
    }

    fn preview(&self, actor: Uuid, target: Target) -> Result<Preview, Reason> {
        self.check_target(target)?;
        let snapshot = self.host.snapshot(target)?;
        let mut plans = self.plans.lock().map_err(|_| Reason::OwnerUnavailable)?;
        let issued = Instant::now();
        plans.retain(|_, plan| issued.duration_since(plan.issued) < RETENTION);
        if plans.len() >= MAX_PLANS {
            return Err(Reason::OwnerUnavailable);
        }
        let mut bytes = [0; 16];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| Reason::OwnerUnavailable)?;
        let preview_id = uuid::Builder::from_random_bytes(bytes).into_uuid();
        let expires_at_unix_ms = unix_ms()
            .and_then(|now| now.checked_add(VALIDITY_MS))
            .ok_or(Reason::OwnerUnavailable)?;
        let preview = Preview {
            preview_id,
            target,
            snapshot,
            expires_at_unix_ms,
        };
        let Entry::Vacant(slot) = plans.entry(preview_id) else {
            return Err(Reason::OwnerUnavailable);
        };
        slot.insert(Plan {
            actor,
            preview,
            issued,
            outcome: None,
        });
        Ok(preview)
    }

    fn execute(&self, actor: Uuid, request: Confirmation) -> Reason {
        match self.confirm(actor, request) {
            Ok(outcome) | Err(outcome) => outcome,
        }
    }

    fn confirm(&self, actor: Uuid, request: Confirmation) -> Result<Reason, Reason> {
        if !request.confirm_restart {
            return Err(Reason::ConfirmationRequired);
        }
        self.check_target(request.target)?;
        // This demonstrator has only immediate in-process adapters. A real host
        // integration needs durable dispatch/receipts and separate I/O lifetimes.
        let mut plans = self.plans.lock().map_err(|_| Reason::OwnerUnavailable)?;
        let plan = plans
            .get_mut(&request.preview_id)
            .filter(|plan| plan.actor == actor && plan.preview.target == request.target)
            .ok_or(Reason::PreviewGone)?;
        let age = plan.issued.elapsed();
        if age >= RETENTION {
            return Err(Reason::PreviewGone);
        }
        if let Some(outcome) = plan.outcome {
            tracing::info!(%actor, deployment = %request.target.deployment_id, service = ?request.target.service_id, action = "replay", reason = ?outcome, "Service restart audit");
            return Ok(outcome);
        }
        let now = unix_ms().ok_or(Reason::OwnerUnavailable)?;
        if age >= VALIDITY || now >= plan.preview.expires_at_unix_ms {
            plan.outcome = Some(Reason::PreviewGone);
            return Err(Reason::PreviewGone);
        }
        tracing::info!(%actor, deployment = %request.target.deployment_id, service = ?request.target.service_id, action = "confirmation_accepted", "Service restart audit");
        let outcome = match self.revalidate_and_restart(actor, plan.preview) {
            Ok(()) => Reason::RestartVerified,
            Err(error) => error.into(),
        };
        plan.outcome = Some(outcome);
        Ok(outcome)
    }

    fn revalidate_and_restart(&self, actor: Uuid, preview: Preview) -> Result<(), HostError> {
        if self.host.snapshot(preview.target)? != preview.snapshot {
            return Err(HostError::StateChanged);
        }
        self.host.compare_and_restart(actor, preview)
    }
}

pub(super) fn routes(auth: Auth, deployment: Option<Uuid>) -> Router {
    router(auth, Boundary::new(deployment, UnavailableHost))
}

fn router(auth: Auth, boundary: Boundary) -> Router {
    Router::new()
        .route("/v1/admin/service-restarts:preview", post(preview))
        .route("/v1/admin/service-restarts:execute", post(execute))
        .layer(DefaultBodyLimit::max(1024))
        .route_layer(middleware::from_fn_with_state(auth, authorize))
        .with_state(Arc::new(boundary))
}

async fn authorize(State(auth): State<Auth>, mut request: Request, next: Next) -> Response {
    let response = match auth.platform_actor(request.headers(), PERMISSION) {
        Err(denial) => {
            tracing::info!(action = "authorization_denied", "Service restart audit");
            platform_denial(denial)
        }
        Ok(actor) => {
            let headers = request.headers();
            if request.uri().query().is_some()
                || headers.contains_key(TENANT_HEADER)
                || headers.contains_key(ORGANIZATION_HEADER)
            {
                tracing::info!(%actor, action = "invalid_selectors", "Service restart audit");
                Reason::InvalidRequest.into_response()
            } else {
                request.extensions_mut().insert(actor);
                next.run(request).await
            }
        }
    };
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

async fn preview(
    State(boundary): State<Arc<Boundary>>,
    Extension(actor): Extension<Uuid>,
    input: Result<Json<Target>, JsonRejection>,
) -> Response {
    let result = input
        .map_err(|_| Reason::InvalidRequest)
        .and_then(|Json(target)| boundary.preview(actor, target));
    match result {
        Ok(preview) => {
            tracing::info!(%actor, deployment = %preview.target.deployment_id, service = ?preview.target.service_id, action = "preview_issued", "Service restart audit");
            Json(preview).into_response()
        }
        Err(reason) => {
            tracing::info!(%actor, action = "preview_rejected", ?reason, "Service restart audit");
            reason.into_response()
        }
    }
}

async fn execute(
    State(boundary): State<Arc<Boundary>>,
    Extension(actor): Extension<Uuid>,
    input: Result<Json<Confirmation>, JsonRejection>,
) -> Reason {
    let reason = match input {
        Ok(Json(request)) => boundary.execute(actor, request),
        Err(_) => Reason::InvalidRequest,
    };
    tracing::info!(%actor, action = "execute_outcome", ?reason, "Service restart audit");
    reason
}

#[cfg(test)]
mod tests;
