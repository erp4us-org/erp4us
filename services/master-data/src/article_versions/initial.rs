//! Resolve the first released version directly, even after it has left the recent versions list.
use super::{DEADLINE, Scope, Store, collection, problem, unavailable};
use axum::{
    Extension, Json,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mongodb::{bson::doc, error::Error};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    skus: String,
}

fn selection(input: &str) -> Option<Vec<&str>> {
    let skus: Vec<_> = input.split(',').take(51).collect();
    (skus.len() <= 50
        && skus.iter().all(|sku| erp4us_article_code::is_valid(sku))
        && skus.iter().collect::<BTreeSet<_>>().len() == skus.len())
    .then_some(skus)
}

#[derive(Deserialize)]
struct Article {
    #[serde(rename = "_id", with = "uuid::serde::hyphenated")]
    id: Uuid,
    sku: String,
}

#[derive(Deserialize)]
struct First {
    #[serde(rename = "_id", with = "uuid::serde::hyphenated")]
    id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    article_id: Uuid,
}

#[derive(Serialize)]
struct InitialVersion {
    sku: String,
    article_id: Uuid,
    version_id: Uuid,
}

#[derive(Serialize)]
struct Versions {
    tenant_id: Uuid,
    organization_id: Uuid,
    items: Vec<InitialVersion>,
}

async fn find(store: &Store, scope: Scope, skus: Vec<&str>) -> Result<Versions, Error> {
    let mut filter = Store::scope_selector(scope);
    filter.insert("sku", doc! { "$in": skus });
    let mut articles = store
        .articles()
        .clone_with_type::<Article>()
        .find(filter)
        .collation(Store::binary_collation())
        .projection(doc! { "sku": 1 })
        .await?;
    let mut by_id = BTreeMap::new();
    while articles.advance().await? {
        let article = articles.deserialize_current()?;
        by_id.insert(article.id, article.sku);
    }

    let mut filter = Store::scope_selector(scope);
    filter.extend(doc! {
        "article_id": { "$in": by_id.keys().map(Uuid::to_string).collect::<Vec<_>>() },
        "line": 1, "order": 0, "label": "v1.0", "released_at": { "$type": "string" },
    });
    let mut versions = collection(store.database())
        .clone_with_type::<First>()
        .find(filter)
        .projection(doc! { "article_id": 1 })
        .await?;
    let mut items = Vec::new();
    while versions.advance().await? {
        let version = versions.deserialize_current()?;
        let sku = by_id
            .remove(&version.article_id)
            .ok_or_else(|| Error::custom("Unexpected initial version"))?;
        items.push(InitialVersion {
            sku,
            article_id: version.article_id,
            version_id: version.id,
        });
    }
    if !by_id.is_empty() {
        return Err(Error::custom("Missing initial version"));
    }
    items.sort_by(|a, b| a.sku.cmp(&b.sku));
    Ok(Versions {
        tenant_id: scope.tenant,
        organization_id: scope.organization,
        items,
    })
}

pub(super) async fn lookup(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    query: Result<Query<Selection>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return problem(StatusCode::BAD_REQUEST, "Provide one skus parameter");
    };
    let Some(skus) = selection(&query.skus) else {
        return problem(
            StatusCode::BAD_REQUEST,
            "Provide 1 to 50 distinct article numbers",
        );
    };
    match timeout(DEADLINE, find(&store, scope, skus)).await {
        Ok(Ok(found)) => Json(found).into_response(),
        Ok(Err(error)) => unavailable("initial_versions", error),
        Err(error) => unavailable("initial_versions", Error::custom(error)),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_bounded_distinct_exact_skus() {
        for invalid in ["", "A,", "A,A", "A, B", "a", "A,B,*"] {
            assert!(super::selection(invalid).is_none());
        }
        let batch = (0..50)
            .map(|i| format!("A-{i}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(super::selection(&batch).unwrap().len(), 50);
        assert!(super::selection(&format!("{batch},B")).is_none());
    }
}
