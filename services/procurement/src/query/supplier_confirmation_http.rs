use super::{Api, LOOKUP_TIMEOUT, SAVE_TIMEOUT, authorize, bounded, purchase_identity};
use crate::{
    budget_policy::JsonObject,
    material_plan::canonical_uuid,
    purchase_batch::ConfirmationLine,
    supplier_confirmation::{
        Command, Confirmation, Recorded, Review, State as ConfirmationState, Target,
    },
    supplier_confirmation_store::Save,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde::Deserialize;
use tokio::time::Instant;

const BODY_LIMIT: usize = 8 * 1024;
const WRITE_PERMISSION: &str = "procurement.purchase-order.confirmation.write";

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route(
            "/v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/confirmation-preview",
            post(preview).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route(
            "/v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/supplier-confirmation",
            get(current).post(apply).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
}

#[derive(Deserialize)]
struct LinePath {
    plan_id: String,
    purchase_order_id: String,
    purchase_line_id: String,
}

impl LinePath {
    fn target(&self) -> Result<Target, StatusCode> {
        let id = |value| canonical_uuid(value).ok_or(StatusCode::BAD_REQUEST);
        Ok(Target {
            plan_id: id(&self.plan_id)?,
            purchase_order_id: id(&self.purchase_order_id)?,
            purchase_line_id: id(&self.purchase_line_id)?,
        })
    }
}

async fn issued_line(
    api: &Api,
    identity: erp4us_identity::Scope,
    target: Target,
) -> Result<ConfirmationLine, StatusCode> {
    api.terms
        .purchases()
        .get(identity.into(), target.plan_id)
        .await?
        .issued_line(target.purchase_order_id, target.purchase_line_id)?
        .ok_or(StatusCode::NOT_FOUND)
}

async fn current(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(path): Path<LinePath>,
) -> Result<Json<ConfirmationState>, StatusCode> {
    let identity = purchase_identity(&api.auth, &headers, false)?;
    let target = path.target()?;
    bounded(
        &api.operations.clone(),
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            issued_line(&api, identity, target).await?;
            Ok(Json(
                api.terms
                    .confirmations()
                    .state(identity.into(), target)
                    .await?,
            ))
        },
    )
    .await
}

async fn apply(
    State(api): State<Api>,
    Path(path): Path<LinePath>,
    request: Request,
) -> Result<(StatusCode, Json<Recorded>), StatusCode> {
    let identity = purchase_identity(&api.auth, request.headers(), false)?;
    authorize(&api.auth, request.headers(), WRITE_PERMISSION)?;
    let target = path.target()?;
    let Json(JsonObject(command)) = Json::<JsonObject<Command>>::from_request(request, &api)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    command.validate(target)?;
    let deadline = Instant::now() + SAVE_TIMEOUT;
    bounded(&api.operations.clone(), deadline, async move {
        command.check_issued_line(&issued_line(&api, identity, target).await?)?;
        match api
            .terms
            .confirmations()
            .save(api.terms.guard(), identity, target, command, deadline)
            .await?
        {
            Save::Created(result) => Ok((StatusCode::CREATED, Json(result))),
            Save::Replay(result) => Ok((StatusCode::OK, Json(result))),
        }
    })
    .await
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
