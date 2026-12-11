use super::{
    Rejection, Result,
    discovery::{Page, page_position},
    exact_path,
    model::{Attribute, Class, Nominal, Object},
    repository::{ATTRIBUTES, CLASSES, Record, collection, list_assigned, read},
    require_boolean_opt_in,
};
use crate::{
    article_pack_rules::article_id,
    domain::{ArticleSummary, Scope, validate_article_name},
    store::Store,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyType {
    Text,
    Enum,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CatalogQuery {
    attribute_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<LegacyType>,
    value: Option<String>,
    criteria: Option<String>,
    after: Option<String>,
    limit: Option<u8>,
}

#[derive(Deserialize)]
struct Criterion {
    attribute_id: String,
    #[serde(flatten)]
    nominal: Nominal,
}

impl CatalogQuery {
    fn criteria(self) -> Result<Vec<Criterion>> {
        match (self.criteria, self.attribute_id, self.kind, self.value) {
            (None, None, None, None) => Ok(Vec::new()),
            (None, Some(attribute_id), Some(kind), Some(value)) => Ok(vec![Criterion {
                attribute_id,
                nominal: match kind {
                    LegacyType::Text => Nominal::Text { value },
                    LegacyType::Enum => Nominal::Enum { value },
                },
            }]),
            (Some(json), None, None, None) if json.len() <= 8192 => {
                let criteria: Vec<Object<Criterion>> =
                    serde_json::from_str(&json).map_err(|_| Rejection::BadQuery)?;
                match criteria.as_slice() {
                    [
                        Object(Criterion {
                            nominal:
                                Nominal::Integer { .. }
                                | Nominal::Decimal { .. }
                                | Nominal::Boolean { .. },
                            ..
                        }),
                    ] => {}
                    [_, _, ..] if criteria.len() <= 4 => {}
                    _ => return Err(Rejection::BadQuery),
                }
                Ok(criteria
                    .into_iter()
                    .map(|Object(criterion)| criterion)
                    .collect())
            }
            _ => Err(Rejection::BadQuery),
        }
    }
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
    nominal: &Nominal,
) -> Result<()> {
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
    if !definition.body.compatible_nominal(nominal) {
        return Err(Rejection::Invalid(
            "Incompatible nominal value, type or unit",
        ));
    }
    Ok(())
}

pub(super) async fn list_articles(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    Path(path): Path<(String, String)>,
    headers: HeaderMap,
    query: std::result::Result<Query<CatalogQuery>, QueryRejection>,
) -> Result<Json<Page<Match>>> {
    let (class_id, revision) = exact_path(path)?;
    let Query(query) = query.map_err(|_| Rejection::BadQuery)?;
    let (after, limit) = page_position(query.after.as_deref(), query.limit)?;
    let criteria = query.criteria()?;
    let mut filters = Vec::with_capacity(criteria.len());
    for Criterion {
        attribute_id,
        nominal,
    } in criteria
    {
        let id = article_id(&attribute_id).ok_or(Rejection::BadQuery)?;
        if filters.iter().any(|(seen, _)| *seen == id) {
            return Err(Rejection::BadQuery);
        }
        if let Nominal::Text { value } | Nominal::Enum { value } = &nominal {
            validate_article_name(value).map_err(|_| Rejection::BadQuery)?;
        }
        filters.push((id, nominal));
    }
    filters.sort_unstable_by_key(|(id, _)| *id);
    let class: Record<Class> = read(
        &collection(store.database(), CLASSES),
        scope,
        class_id,
        Some(revision),
    )
    .await?
    .ok_or(Rejection::Missing)?;
    require_boolean_opt_in(
        &headers,
        filters
            .iter()
            .any(|(_, nominal)| matches!(nominal, Nominal::Boolean { .. })),
    )?;
    for (id, nominal) in &filters {
        validate_filter(&store, scope, &class.body, *id, nominal).await?;
    }
    let (rows, next_after) =
        list_assigned(&store, scope, (class_id, revision), &filters, after, limit).await?;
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
