//! Permission-checked readiness read for the opted-in execution warehouse.

use super::{UNAVAILABLE, id, private_response};
use crate::values::count_unit;
use crate::{
    netting::Item,
    preview::Warehouse,
    receipt::{
        Reject,
        mongo::{Failure, Observation, Store},
        source::verified_scope,
    },
};
use axum::{
    Json, Router,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderMap, StatusCode},
    middleware,
    routing::get,
};
use erp4us_identity::{Auth, Scope};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const PATH: &str = "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/execution-readiness/{sku}/{revision}";
const PLAN_READ: &str = "inventory.material-plan.read";
const READINESS_READ: &str = "inventory.production-readiness.read";

mod leaf_allocation;

#[derive(Clone)]
struct Api {
    store: Store,
    auth: Auth,
    allowed: Warehouse,
}

pub(in crate::receipt) fn router(store: Store, auth: Auth, allowed: Warehouse) -> Router {
    Router::new()
        .route(PATH, get(lookup))
        .route(leaf_allocation::PATH, get(leaf_allocation::lookup))
        .layer(middleware::from_fn(private_response))
        .with_state(Api {
            store,
            auth,
            allowed,
        })
}

#[derive(Deserialize)]
struct ReadinessPath {
    order_id: String,
    line_id: String,
    sku: String,
    revision: String,
}

struct Run {
    order: Uuid,
    line: Uuid,
    output: Item,
}

impl ReadinessPath {
    fn parse(self) -> Result<Run, StatusCode> {
        let output = Item {
            sku: self.sku,
            revision: Some(self.revision),
        };
        if !output.valid() {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Run {
            order: id(&self.order_id)?,
            line: id(&self.line_id)?,
            output,
        })
    }
}

async fn lookup(
    State(state): State<Api>,
    headers: HeaderMap,
    path: Result<Path<ReadinessPath>, PathRejection>,
) -> Result<Json<ReadinessView>, StatusCode> {
    let scope = scope(&state, &headers)?;
    let Path(path) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let run = path.parse()?;
    let observation = state
        .store
        .observe_before_production(scope, run.order, run.line, &run.output)
        .await
        .map_err(status)?;
    Ok(Json(ReadinessView::observed(
        run,
        observation,
        OffsetDateTime::now_utc(),
    )?))
}

fn scope(state: &Api, headers: &HeaderMap) -> Result<Scope, StatusCode> {
    let scope = verified_scope(&state.auth, headers, PLAN_READ)?;
    verified_scope(&state.auth, headers, READINESS_READ)?;
    if scope.tenant != state.allowed.tenant || scope.organization != state.allowed.organization {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(scope)
}

fn status(failure: Failure) -> StatusCode {
    match failure {
        Failure::Rejected(Reject::NotFound) => StatusCode::NOT_FOUND,
        Failure::Rejected(Reject::PlanIneligible) => StatusCode::CONFLICT,
        _ => UNAVAILABLE,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Readiness {
    Ready,
    Blocked,
}

#[derive(Serialize)]
struct ReadinessView {
    order_id: Uuid,
    line_id: Uuid,
    plan_id: Uuid,
    sku: String,
    revision: String,
    output_pieces: String,
    unit: &'static str,
    observed_at: String,
    state: Readiness,
    inputs: Vec<InputView>,
}

#[derive(Serialize)]
struct InputView {
    sku: String,
    revision: Option<String>,
    required_pieces: String,
    held_pieces: String,
    missing_pieces: String,
}

impl ReadinessView {
    fn observed(
        run: Run,
        observation: Observation,
        at: OffsetDateTime,
    ) -> Result<Self, StatusCode> {
        let state = if observation.inputs.values().all(|input| input.missing == 0) {
            Readiness::Ready
        } else {
            Readiness::Blocked
        };
        Ok(Self {
            order_id: run.order,
            line_id: run.line,
            plan_id: observation.plan,
            sku: run.output.sku,
            revision: run.output.revision.ok_or(UNAVAILABLE)?,
            output_pieces: observation.output_pieces.to_string(),
            unit: count_unit(),
            observed_at: at.format(&Rfc3339).map_err(|_| UNAVAILABLE)?,
            state,
            inputs: observation
                .inputs
                .into_iter()
                .map(|(item, input)| InputView {
                    sku: item.sku,
                    revision: item.revision,
                    required_pieces: input.required.to_string(),
                    held_pieces: input.held.to_string(),
                    missing_pieces: input.missing.to_string(),
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests;
