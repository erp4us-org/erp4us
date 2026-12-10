use super::{
    Rejection, Result,
    discovery::{Page, page_position},
    exact_path,
    model::{Attribute, Class, Nominal},
    repository::{ATTRIBUTES, CLASSES, Record, collection, list_assigned, read},
};
use crate::{
    article_pack_rules::article_id,
    domain::{ArticleSummary, Scope, validate_article_name},
    store::Store,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State, rejection::QueryRejection},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExactType {
    Text,
    Enum,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CatalogQuery {
    attribute_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<ExactType>,
    value: Option<String>,
    after: Option<String>,
    limit: Option<u8>,
}

#[derive(Serialize)]
pub(super) struct Match {
    #[serde(flatten)]
    article: ArticleSummary,
    assignment_revision: i32,
}

async fn validate_filter(
    store: &Store,
    scope: Scope,
    class: &Class,
    id: Uuid,
    kind: ExactType,
    value: &str,
) -> Result<&'static str> {
    if !class.attribute_ids().any(|slot| slot == id) {
        return Err(Rejection::Invalid(
            "Attribute does not belong to this class revision",
        ));
    }
    let definition: Record<Attribute> = read(
        &collection(store.database(), ATTRIBUTES),
        scope,
        id,
        Some(1),
    )
    .await?
    .ok_or_else(|| mongodb::error::Error::custom("Missing published attribute"))?;
    let (kind, nominal) = match kind {
        ExactType::Text => (
            "text",
            Nominal::Text {
                value: value.into(),
            },
        ),
        ExactType::Enum => (
            "enum",
            Nominal::Enum {
                value: value.into(),
            },
        ),
    };
    if !definition.body.accepts(&nominal) {
        return Err(Rejection::Invalid("Incompatible nominal value or type"));
    }
    Ok(kind)
}

pub(super) async fn list_articles(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    Path(path): Path<(String, String)>,
    query: std::result::Result<Query<CatalogQuery>, QueryRejection>,
) -> Result<Json<Page<Match>>> {
    let (class_id, revision) = exact_path(path)?;
    let Query(query) = query.map_err(|_| Rejection::BadQuery)?;
    let (after, limit) = page_position(query.after.as_deref(), query.limit)?;
    let filter = match (
        query.attribute_id.as_deref(),
        query.kind,
        query.value.as_deref(),
    ) {
        (None, None, None) => None,
        (Some(id), Some(kind), Some(value)) if validate_article_name(value).is_ok() => {
            Some((article_id(id).ok_or(Rejection::BadQuery)?, kind, value))
        }
        _ => return Err(Rejection::BadQuery),
    };
    let class: Record<Class> = read(
        &collection(store.database(), CLASSES),
        scope,
        class_id,
        Some(revision),
    )
    .await?
    .ok_or(Rejection::Missing)?;
    let exact = match filter {
        Some((id, kind, value)) => {
            let kind = validate_filter(&store, scope, &class.body, id, kind, value).await?;
            Some((id, kind, value))
        }
        None => None,
    };
    let (rows, next_after) =
        list_assigned(&store, scope, (class_id, revision), exact, after, limit).await?;
    let mut articles = store
        .article_summaries(scope, rows.iter().map(|row| row.id))
        .await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let article = articles
                .remove(&row.id)
                .ok_or_else(|| mongodb::error::Error::custom("Missing classified Article"))?;
            Ok(Match {
                article,
                assignment_revision: row.revision,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Json(Page { items, next_after }))
}
