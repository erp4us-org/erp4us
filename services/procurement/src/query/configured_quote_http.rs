use super::{
    Api, LOOKUP_TIMEOUT, READ_PARTNERS_PERMISSION, READ_PERMISSION, SAVE_TIMEOUT,
    WRITE_TERMS_PERMISSION, authorize, before, bounded, canonical_identity,
    supplier_quote_http::{READ, ROLES_READ, article_evidence},
};
use crate::{
    Scope,
    budget_policy::JsonObject,
    master_data::articles::{self, Resolution},
    material_plan::{self, canonical_uuid},
    partners,
    supplier_quotes::{
        Draft, UnitRoles,
        store::{DraftView, QuoteMatches},
    },
    terms::configured_quote::{Command, Selection},
};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, FromRequest, Path, Query, Request, State, rejection::QueryRejection,
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    routing::get,
};
use procurement::purchase_intent::ArticleLookup;
use serde::Deserialize;
use tokio::time::Instant;
use uuid::Uuid;

const ARTICLE_READ: &str = "master-data.article.read";

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route(
            "/v1/procurement/proposals/by-plan/{plan_id}/terms/configured-quote",
            get(read).post(select).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            "/v1/procurement/proposals/by-plan/{plan_id}/configured-quote-drafts",
            get(find_saved),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindSaved {
    sku: String,
    revision: Option<String>,
    supplier_id: Option<String>,
    limit: Option<u16>,
}

async fn find_saved(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(plan): Path<String>,
    query: Result<Query<FindSaved>, QueryRejection>,
) -> Result<Json<QuoteMatches>, StatusCode> {
    let identity = canonical_identity(authorize(&api.auth, &headers, READ_PERMISSION)?, &headers)?;
    for grant in [READ, ARTICLE_READ] {
        authorize(&api.auth, &headers, grant)?;
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let plan = canonical_uuid(&plan).ok_or(StatusCode::BAD_REQUEST)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let supplier_id = query
        .supplier_id
        .as_deref()
        .map(|value| canonical_uuid(value).ok_or(StatusCode::BAD_REQUEST))
        .transpose()?;
    let limit = query.limit.unwrap_or(20);
    if !material_plan::sku(&query.sku)
        || query
            .revision
            .as_deref()
            .is_some_and(|value| !material_plan::revision(value))
        || !(1..=20).contains(&limit)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let scope = identity.into();
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    bounded(&api.operations, deadline, async move {
        let draft = api
            .store
            .get(scope, plan)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .ok_or(StatusCode::NOT_FOUND)?;
        let key = (query.sku.as_str(), query.revision.as_deref());
        if !draft.plan.buy_rows.iter().any(|row| row.key() == key) {
            return Err(StatusCode::NOT_FOUND);
        }
        before(deadline)?;
        match articles::lookup(&bearer, scope, &ArticleLookup::ExactSku(&query.sku)).await? {
            Resolution::Exact(article) => {
                before(deadline)?;
                Ok(Json(
                    api.configured_supplier_quotes
                        .find_configured(scope, article.id, supplier_id, limit)
                        .await?,
                ))
            }
            Resolution::NoMatch => Ok(Json(QuoteMatches::default())),
            Resolution::Ambiguous { .. } => Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    terms_revision: i32,
}

async fn read(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(plan): Path<String>,
    query: Result<Query<Revision>, QueryRejection>,
) -> Result<Json<Vec<Selection>>, StatusCode> {
    let identity = canonical_identity(authorize(&api.auth, &headers, READ_PERMISSION)?, &headers)?;
    authorize(&api.auth, &headers, READ)?;
    let plan = canonical_uuid(&plan).ok_or(StatusCode::BAD_REQUEST)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    if query.terms_revision < 1 {
        return Err(StatusCode::BAD_REQUEST);
    }
    bounded(
        &api.operations,
        Instant::now() + LOOKUP_TIMEOUT,
        async move {
            let scope = identity.into();
            let saved = api
                .terms
                .at_revision(scope, plan, query.terms_revision)
                .await?
                .ok_or(StatusCode::NOT_FOUND)?;
            saved.check_quote_evidence(scope)?;
            Ok(Json(saved.quote_selections().collect()))
        },
    )
    .await
}

async fn select(
    State(api): State<Api>,
    Path(plan): Path<String>,
    request: Request,
) -> Result<(StatusCode, Json<Selection>), StatusCode> {
    let headers = request.headers();
    let identity = canonical_identity(
        authorize(&api.auth, headers, WRITE_TERMS_PERMISSION)?,
        headers,
    )?;
    for grant in [READ, ARTICLE_READ, ROLES_READ, READ_PARTNERS_PERMISSION] {
        authorize(&api.auth, headers, grant)?;
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let plan = canonical_uuid(&plan).ok_or(StatusCode::BAD_REQUEST)?;
    let Json(JsonObject(command)) = Json::<JsonObject<Command>>::from_request(request, &api)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    command.validate()?;
    let scope = identity.into();
    let deadline = Instant::now() + SAVE_TIMEOUT;
    bounded(&api.operations, deadline, async move {
        if let Some(replay) = api
            .terms
            .selection_replay(scope, plan, identity.actor, &command)
            .await?
        {
            return Ok((StatusCode::OK, Json(replay)));
        }
        let latest = api
            .terms
            .latest(scope, plan)
            .await?
            .ok_or(StatusCode::NOT_FOUND)?;
        if latest.revision != command.expected_revision {
            return api
                .terms
                .selection_replay(scope, plan, identity.actor, &command)
                .await?
                .map(|replay| (StatusCode::OK, Json(replay)))
                .ok_or(StatusCode::CONFLICT);
        }
        let quote = api
            .configured_supplier_quotes
            .get(scope, command.quote_draft_id, DraftView::ConfiguredUnits)
            .await?;
        before(deadline)?;
        verify_current(&quote, &command.sku, &bearer, scope).await?;
        before(deadline)?;
        let (created, selection) = api
            .terms
            .select_quote(&api.store, plan, identity, &command, quote, deadline)
            .await?;
        let status = if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        Ok((status, Json(selection)))
    })
    .await
}

async fn verify_current(
    quote: &Draft,
    sku: &str,
    bearer: &HeaderValue,
    scope: Scope,
) -> Result<(), StatusCode> {
    let calculation = quote.calculation();
    calculation.validate_configured(scope)?;
    let article_id = calculation.article_id();
    let lookup = ArticleLookup::ExactSku(sku);
    let (article, roles, suppliers) = tokio::join!(
        articles::lookup(bearer, scope, &lookup),
        article_evidence::<UnitRoles>(article_id, "unit-roles", bearer, scope),
        partners::resolve(bearer, scope, std::iter::once(calculation.supplier_id())),
    );
    if !matches!(article?, Resolution::Exact(article) if article.id == article_id) {
        return Err(StatusCode::CONFLICT);
    }
    let roles = roles.map_err(|error| {
        if error == StatusCode::NOT_FOUND {
            StatusCode::CONFLICT
        } else {
            error
        }
    })?;
    roles.validate(scope, article_id)?;
    if !calculation.matches_roles(&roles) {
        return Err(StatusCode::CONFLICT);
    }
    suppliers.map_err(|error| match error {
        partners::Failure::Invalid => StatusCode::CONFLICT,
        other => other.into(),
    })?;
    Ok(())
}
