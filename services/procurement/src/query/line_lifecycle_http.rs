use super::{
    Api, LOOKUP_TIMEOUT, bounded,
    line_lifecycle_store::{self, Fact, IssuedLine},
    purchase_identity,
};
use crate::{
    material_plan::canonical_uuid,
    purchase_batch::{IssueFailure, ReceiptSourceLine},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use mongodb::{Database, bson::DateTime};
use serde::{Deserialize, Serialize};
use std::{env, io};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn enabled(setting: Result<&str, &env::VarError>) -> io::Result<bool> {
    match setting {
        Err(env::VarError::NotPresent) | Ok("0") => Ok(false),
        Ok("1") => Ok(true),
        _ => Err(io::Error::other(
            "Invalid Procurement line lifecycle proof setting",
        )),
    }
}

pub(super) fn routes(enabled: bool, db: &Database) -> Router<Api> {
    let router = Router::new();
    if enabled {
        let db = db.clone();
        return router.route(
            "/v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/lifecycle",
            get(move |state, headers, path| read(state, headers, path, db)),
        );
    }
    router
}

#[derive(Deserialize)]
struct LinePath {
    plan_id: String,
    purchase_order_id: String,
    purchase_line_id: String,
}

#[derive(Serialize)]
struct Evidence {
    tenant_id: Uuid,
    organization_id: Uuid,
    plan_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
    batch_id: Uuid,
    #[serde(flatten)]
    source: ReceiptSourceLine,
    issued_at: String,
    issuance_observed_at: String,
    lifecycle_status: Unavailable,
    #[serde(skip_serializing_if = "Option::is_none")]
    lifecycle_attestation: Option<Attestation>,
    balance_status: Unavailable,
    outstanding_pieces: (),
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Unavailable {
    Unavailable,
}

#[derive(Serialize)]
struct Attestation {
    state: line_lifecycle_store::State,
    revision: i32,
    source: line_lifecycle_store::Source,
    source_id: Uuid,
    recorded_at: String,
    valid_until: String,
}

impl TryFrom<Fact> for Attestation {
    type Error = IssueFailure;

    fn try_from(fact: Fact) -> Result<Self, Self::Error> {
        Ok(Self {
            state: fact.state,
            revision: fact.revision,
            source: fact.source,
            source_id: fact.source_id,
            recorded_at: timestamp(fact.recorded_at)?,
            valid_until: timestamp(fact.valid_until)?,
        })
    }
}

fn timestamp(value: DateTime) -> Result<String, IssueFailure> {
    value
        .try_to_rfc3339_string()
        .map_err(|_| IssueFailure::Unavailable)
}

async fn read(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(path): Path<LinePath>,
    db: Database,
) -> Result<Json<Evidence>, StatusCode> {
    let identity = purchase_identity(&api.auth, &headers, false)?;
    let id = |value| canonical_uuid(value).ok_or(StatusCode::BAD_REQUEST);
    let plan_id = id(&path.plan_id)?;
    let purchase_order_id = id(&path.purchase_order_id)?;
    let purchase_line_id = id(&path.purchase_line_id)?;
    bounded(
        &api.operations.clone(),
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            let batch = api.terms.purchases().get(identity.into(), plan_id).await?;
            let source = batch
                .receipt_source()?
                .lines
                .into_iter()
                .find(|line| {
                    line.purchase_order_id == purchase_order_id
                        && line.purchase_line_id == purchase_line_id
                })
                .ok_or(IssueFailure::NotFound)?;
            let (order_id, line_id) = batch.source_sales_line()?;
            let issuance_observed_at = timestamp(DateTime::now())?;
            let line = IssuedLine {
                scope: identity.into(),
                plan_id,
                batch_id: batch.batch_id(),
                purchase_order_id,
                purchase_line_id,
                issued_at: batch.issued_at(),
            };
            let lifecycle_attestation = line_lifecycle_store::read(&db, &line)
                .await?
                .map(Attestation::try_from)
                .transpose()?;
            Ok(Json(Evidence {
                tenant_id: identity.tenant,
                organization_id: identity.organization,
                plan_id,
                order_id,
                line_id,
                batch_id: batch.batch_id(),
                source,
                issued_at: timestamp(batch.issued_at())?,
                issuance_observed_at,
                // A fixture assertion does not establish operational lifecycle.
                lifecycle_status: Unavailable::Unavailable,
                lifecycle_attestation,
                balance_status: Unavailable::Unavailable,
                outstanding_pieces: (),
            }))
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_requires_explicit_opt_in() {
        assert!(!enabled(Err(&env::VarError::NotPresent)).unwrap());
        assert!(!enabled(Ok("0")).unwrap());
        assert!(enabled(Ok("1")).unwrap());
        assert!(enabled(Ok("true")).is_err());
    }
}
