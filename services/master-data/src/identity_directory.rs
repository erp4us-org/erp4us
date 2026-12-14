use crate::{http, session::Session};
use axum::{
    Extension, Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use erp4us_identity::{Auth, Scope};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

const DIRECTORY_READ: &str = "master-data.identity-directory.read";

pub(crate) fn routes(auth: &Auth, session: Session) -> Router {
    Router::new()
        .route("/v1/admin/identity/organizations", get(organizations))
        .layer(middleware::from_fn_with_state(
            (auth.clone(), DIRECTORY_READ),
            http::authorize,
        ))
        .with_state(session)
}

// This is the serialized grant view of the pinned SDK principal.
#[derive(Deserialize)]
struct Grant {
    tenant_id: Uuid,
    organization_id: Uuid,
    permissions: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Grants {
    grants: Vec<Grant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    limit: Option<usize>,
    after: Option<Uuid>,
    q: Option<String>,
}

impl PageQuery {
    fn normalize(input: Result<Query<Self>, QueryRejection>) -> Option<Self> {
        let Query(mut query) = input.ok()?;
        if !(1..=50).contains(&query.limit()) {
            return None;
        }
        if let Some(text) = &mut query.q {
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.chars().count() > 120 || text.chars().any(char::is_control) {
                return None;
            }
            *text = trimmed.to_lowercase();
        }
        Some(query)
    }

    fn limit(&self) -> usize {
        self.limit.unwrap_or(20)
    }

    fn matches(&self, id: Uuid, names: &[Option<&str>]) -> bool {
        self.q.as_ref().is_none_or(|query| {
            id.to_string().contains(query)
                || names.iter().flatten().any(|name| name.to_lowercase().contains(query))
        })
    }
}

#[derive(Serialize)]
struct Page<T> {
    items: Vec<T>,
    next_after: Option<Uuid>,
}

#[derive(Serialize)]
struct Organization<'a> {
    tenant_id: Uuid,
    organization_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    tenant_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    organization_name: Option<&'a str>,
}

async fn organizations(
    State(session): State<Session>,
    Extension(scope): Extension<Scope>,
    headers: HeaderMap,
    input: Result<Query<PageQuery>, QueryRejection>,
) -> Response {
    let Some(query) = PageQuery::normalize(input) else {
        return invalid_query();
    };
    let principal = match session.authenticate(&headers) {
        Ok(principal) => principal,
        Err(denial) => return denial.scoped_http_status().into_response(),
    };
    let Ok(grants) = serde_json::to_value(principal).and_then(serde_json::from_value::<Grants>) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let ids: BTreeSet<_> = grants.grants.into_iter().filter_map(|grant| {
        (grant.tenant_id == scope.tenant && grant.permissions.contains(DIRECTORY_READ))
            .then_some(grant.organization_id)
    }).collect();
    let mut items: Vec<_> = ids
        .into_iter()
        .filter(|id| query.after.is_none_or(|after| *id > after))
        .filter_map(|organization_id| {
            let (tenant_name, organization_name) = session.scope_labels(scope.tenant, organization_id);
            query.matches(organization_id, &[organization_name, tenant_name]).then_some(Organization {
                tenant_id: scope.tenant,
                organization_id,
                tenant_name,
                organization_name,
            })
        })
        .take(query.limit() + 1)
        .collect();
    let next_after = if items.len() > query.limit() {
        items.pop();
        items.last().map(|item| item.organization_id)
    } else {
        None
    };
    Json(Page { items, next_after }).into_response()
}

fn invalid_query() -> Response {
    http::problem(StatusCode::BAD_REQUEST, "Invalid identity directory query").into_response()
}
