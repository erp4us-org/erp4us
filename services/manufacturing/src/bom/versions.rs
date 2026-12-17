//! A component requirement refers to a release of one specific article.
use super::article::{owner_scope, peer};
use axum::http::{HeaderValue, StatusCode};
use erp4us_identity::Scope;
use erp4us_owner_http::{
    Method, Request,
    hyper_transport::{JsonResponseError, check_no_store_json_response},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    #[default]
    Compatible,
    AtLeast,
    Exact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Requirement {
    #[serde(default)]
    kind: Kind,
    #[serde(with = "uuid::serde::hyphenated")]
    version_id: Uuid,
}

#[derive(Deserialize)]
struct Response {
    article_id: Uuid,
    current_version_id: Option<Uuid>,
    items: Vec<Version>,
}

#[derive(Deserialize)]
struct Version {
    id: Uuid,
    article_id: Uuid,
    line: Option<u32>,
    order: Option<u32>,
    state: String,
}

pub(crate) struct Versions {
    current: Option<Uuid>,
    released: BTreeMap<Uuid, (u32, u32)>,
}

impl Versions {
    pub(crate) fn select(&self, choice: Option<Requirement>) -> Option<Requirement> {
        let requirement = choice.or_else(|| {
            Some(Requirement {
                kind: Kind::Compatible,
                version_id: self.current?,
            })
        })?;
        self.released
            .contains_key(&requirement.version_id)
            .then_some(requirement)
    }
}

pub(crate) async fn read(
    bearer: &HeaderValue,
    scope: Scope,
    article: Uuid,
) -> Result<Versions, StatusCode> {
    const LIMIT: usize = 1024 * 1024;
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let reply = peer()
        .ok_or(unavailable)?
        .send(
            bearer,
            owner_scope(scope),
            Request {
                method: Method::Get,
                path: format!("/v1/articles/{article}/versions"),
                query: None,
                body: None,
            },
            LIMIT,
            &[200],
        )
        .await;
    let response: Response =
        check_no_store_json_response(reply, LIMIT, &[200]).map_err(|error| match error {
            JsonResponseError::Status(401) => StatusCode::UNAUTHORIZED,
            JsonResponseError::Status(403) => StatusCode::FORBIDDEN,
            JsonResponseError::Status(404) => StatusCode::UNPROCESSABLE_ENTITY,
            _ => unavailable,
        })?;
    if response.article_id != article {
        return Err(unavailable);
    }
    let mut released = BTreeMap::new();
    for version in response.items {
        if version.article_id != article || version.id.is_nil() {
            return Err(unavailable);
        }
        if version.state != "released" {
            continue;
        }
        let number = (
            version.line.filter(|n| *n > 0).ok_or(unavailable)?,
            version.order.ok_or(unavailable)?,
        );
        if released.values().any(|other| other == &number)
            || released.insert(version.id, number).is_some()
        {
            return Err(unavailable);
        }
    }
    Ok(Versions {
        current: response.current_version_id,
        released,
    })
}
