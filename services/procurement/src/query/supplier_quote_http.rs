use super::{
    Api, LOOKUP_TIMEOUT, READ_PARTNERS_PERMISSION, SAVE_TIMEOUT, authorize, before, bounded,
    canonical_identity,
};
use crate::{
    Scope,
    budget_policy::JsonObject,
    master_data,
    material_plan::canonical_uuid,
    partners,
    supplier_quotes::{
        Calculation, Draft, Failure, PackRule, Policy, SaveCommand, Terms,
        store::{DraftView, InsertFailure},
    },
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    routing::{get, post},
};
use erp4us_identity::Scope as Identity;
use serde::Serialize;
use tokio::time::{Instant, timeout};
use uuid::Uuid;

const READ: &str = "procurement.supplier-quote-draft.read";
const WRITE: &str = "procurement.supplier-quote-draft.write";
const RULE_READ: &str = "master-data.article-pack-rule.read";
const BODY_LIMIT: usize = 4096;

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route(
            "/v1/procurement/supplier-quote-draft-preview",
            post(|State(api), request| preview(api, request, Policy::HalfEven)),
        )
        .route(
            "/v1/procurement/supplier-quote-draft-preview/policy-versioned",
            post(|State(api), request| preview(api, request, Policy::HalfUp)),
        )
        .route(
            "/v1/procurement/supplier-quote-drafts/{draft_id}",
            get(|State(api), headers, Path(id)| lookup(api, headers, id, DraftView::Legacy))
                .post(|State(api), Path(id), request| save(api, id, request, Policy::HalfEven)),
        )
        .route(
            "/v1/procurement/supplier-quote-drafts/{draft_id}/policy-versioned",
            get(|State(api), headers, Path(id)| {
                lookup(api, headers, id, DraftView::PolicyVersioned)
            })
            .post(|State(api), Path(id), request| save(api, id, request, Policy::HalfUp)),
        )
        .route(
            "/v1/procurement/supplier-quote-drafts/{draft_id}/policy-versioned/preview",
            post(review),
        )
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

impl From<Failure> for StatusCode {
    fn from(error: Failure) -> Self {
        match error {
            Failure::Invalid => Self::UNPROCESSABLE_ENTITY,
            Failure::NotFound => Self::NOT_FOUND,
            Failure::Conflict => Self::CONFLICT,
            Failure::Unavailable => Self::SERVICE_UNAVAILABLE,
        }
    }
}

fn writer(api: &Api, headers: &HeaderMap) -> Result<(Identity, HeaderValue), StatusCode> {
    let identity = canonical_identity(authorize(&api.auth, headers, WRITE)?, headers)?;
    authorize(&api.auth, headers, RULE_READ)?;
    authorize(&api.auth, headers, READ_PARTNERS_PERMISSION)?;
    let bearer = headers
        .get(header::AUTHORIZATION)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok((identity, bearer.clone()))
}

async fn lookup(
    api: Api,
    headers: HeaderMap,
    id: String,
    view: DraftView,
) -> Result<Json<Draft>, StatusCode> {
    let identity = canonical_identity(authorize(&api.auth, &headers, READ)?, &headers)?;
    let id = canonical_uuid(&id).ok_or(StatusCode::BAD_REQUEST)?;
    bounded(
        &api.operations,
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            Ok(Json(
                api.supplier_quotes.get(identity.into(), id, view).await?,
            ))
        },
    )
    .await
}

async fn preview(
    api: Api,
    request: Request,
    policy: Policy,
) -> Result<Json<Calculation>, StatusCode> {
    let (identity, bearer) = writer(&api, request.headers())?;
    let terms = body(request, &api).await?;
    bounded(
        &api.operations,
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            calculate(terms, None, &bearer, identity.into(), policy)
                .await
                .map(Json)
        },
    )
    .await
}

#[derive(Serialize)]
struct Review {
    calculation: Calculation,
    review_token: String,
}

async fn review(
    State(api): State<Api>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Json<Review>, StatusCode> {
    let (identity, bearer) = writer(&api, request.headers())?;
    let id = canonical_uuid(&id).ok_or(StatusCode::BAD_REQUEST)?;
    let terms = body(request, &api).await?;
    let key = api.supplier_quote_review_key.ok_or(Failure::Unavailable)?;
    bounded(
        &api.operations,
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            let calculation =
                calculate(terms, None, &bearer, identity.into(), Policy::HalfUp).await?;
            let review_token = key.issue(identity, id, &calculation)?;
            Ok(Json(Review {
                calculation,
                review_token,
            }))
        },
    )
    .await
}

async fn body<T: serde::de::DeserializeOwned>(
    request: Request,
    api: &Api,
) -> Result<T, StatusCode> {
    let Json(JsonObject(value)) = Json::<JsonObject<T>>::from_request(request, api)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(value)
}

async fn save(
    api: Api,
    id: String,
    request: Request,
    policy: Policy,
) -> Result<(StatusCode, Json<Draft>), StatusCode> {
    let (identity, bearer) = writer(&api, request.headers())?;
    let id = canonical_uuid(&id).ok_or(StatusCode::BAD_REQUEST)?;
    let command = match policy {
        Policy::HalfEven => SaveCommand::Legacy(body(request, &api).await?),
        Policy::HalfUp => SaveCommand::Reviewed(body(request, &api).await?),
    };
    if matches!(&command, SaveCommand::Legacy(command) if command.rule_revision < 1) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let scope = identity.into();
    let deadline = Instant::now() + SAVE_TIMEOUT;
    bounded(&api.operations, deadline, async move {
        // Check the saved receipt before consulting any mutable owner evidence.
        let store = &api.supplier_quotes;
        if let Some(saved) = store.replay(scope, id, identity.actor, &command).await? {
            return Ok((StatusCode::OK, Json(saved)));
        }
        before(deadline)?;
        let (calculation, review_token) = match &command {
            SaveCommand::Legacy(command) => (
                calculate(
                    command.terms.clone(),
                    Some((command.rule_id, command.rule_revision)),
                    &bearer,
                    scope,
                    Policy::HalfEven,
                )
                .await?,
                None,
            ),
            SaveCommand::Reviewed(command) => {
                let key = api.supplier_quote_review_key.ok_or(Failure::Unavailable)?;
                let current =
                    calculate(command.terms.clone(), None, &bearer, scope, Policy::HalfUp)
                        .await
                        .map_err(|status| match status {
                            StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
                                StatusCode::CONFLICT
                            }
                            other => other,
                        })?;
                key.verify(identity, id, &current, &command.review_token)?;
                (current, Some(command.review_token))
            }
        };
        before(deadline)?;
        match store
            .insert(scope, id, identity.actor, calculation, review_token)
            .await
        {
            Ok(saved) => Ok((StatusCode::CREATED, Json(saved))),
            Err(InsertFailure::Duplicate) => {
                let saved = store
                    .replay(scope, id, identity.actor, &command)
                    .await?
                    .ok_or(Failure::Unavailable)?;
                Ok((StatusCode::OK, Json(saved)))
            }
            Err(InsertFailure::Unavailable) => Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    })
    .await
}

async fn calculate(
    terms: Terms,
    expected: Option<(Uuid, i32)>,
    bearer: &HeaderValue,
    scope: Scope,
    policy: Policy,
) -> Result<Calculation, StatusCode> {
    let (rule, suppliers) = tokio::join!(pack_rule(terms.article_id, bearer, scope), async {
        partners::resolve(bearer, scope, std::iter::once(terms.supplier_id))
            .await
            .map_err(|error| match error {
                partners::Failure::Invalid => StatusCode::UNPROCESSABLE_ENTITY,
                other => other.into(),
            })
    });
    let rule = rule?;
    if expected.is_some_and(|expected| expected != (rule.rule_id, rule.revision)) {
        return Err(Failure::Conflict.into());
    }
    let supplier = suppliers?
        .remove(&terms.supplier_id)
        .ok_or(Failure::Unavailable)?;
    terms.calculate(rule, supplier, policy).map_err(Into::into)
}

async fn pack_rule(
    article: Uuid,
    bearer: &HeaderValue,
    scope: Scope,
) -> Result<PackRule, StatusCode> {
    let body = timeout(
        master_data::OWNER_DEADLINE,
        master_data::get(
            bearer,
            scope,
            format!("/v1/articles/{article}/purchase-pack-rule"),
        ),
    )
    .await
    .map_err(|_| Failure::Unavailable)??
    .ok_or(Failure::NotFound)?;
    let JsonObject(rule): JsonObject<PackRule> =
        serde_json::from_slice(&body).map_err(|_| Failure::Unavailable)?;
    rule.validate(scope, article)?;
    Ok(rule)
}
