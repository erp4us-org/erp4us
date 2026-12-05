use super::{Api, LOOKUP_TIMEOUT, bounded, purchase_identity};
use crate::{
    budget_policy::JsonObject,
    material_plan::canonical_uuid,
    supplier_confirmation::{Confirmation, Review},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::StatusCode,
    routing::post,
};
use serde::Deserialize;
use tokio::time::Instant;

const BODY_LIMIT: usize = 8 * 1024;

pub(super) fn routes() -> Router<Api> {
    Router::new().route(
        "/v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/confirmation-preview",
        post(preview).layer(DefaultBodyLimit::max(BODY_LIMIT)),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewRequest {
    text: String,
}

async fn preview(
    State(api): State<Api>,
    Path(plan): Path<String>,
    request: Request,
) -> Result<Json<Review>, StatusCode> {
    let identity = purchase_identity(&api.auth, request.headers(), false)?;
    let plan_id = canonical_uuid(&plan).ok_or(StatusCode::BAD_REQUEST)?;
    let Json(JsonObject(input)) = Json::<JsonObject<PreviewRequest>>::from_request(request, &api)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let confirmation = Confirmation::parse(&input.text).map_err(|_| StatusCode::BAD_REQUEST)?;
    bounded(
        &api.operations,
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            let batch = api.terms.purchases().get(identity.into(), plan_id).await?;
            Ok(Json(confirmation.review(&batch)?))
        },
    )
    .await
}
