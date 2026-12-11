use super::{
    Rejection, Result,
    discovery::{Page, page_position},
    exact_path,
    model::{Attribute, CatalogFilter, Class, Nominal, Object, valid_choice_id},
    repository::{ATTRIBUTES, CLASSES, Record, collection, list_assigned, read},
    require_boolean_opt_in, require_multi_select_opt_in,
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
enum SingleType {
    Text,
    Enum,
    MultiSelect,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CatalogQuery {
    attribute_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<SingleType>,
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
    fn filters(self) -> Result<CatalogFilter> {
        let criteria = match (self.criteria, self.attribute_id, self.kind, self.value) {
            (None, None, None, None) => Vec::new(),
            (None, Some(attribute_id), Some(kind), Some(value)) => {
                let nominal = match kind {
                    SingleType::Text => Nominal::Text { value },
                    SingleType::Enum => Nominal::Enum { value },
                    SingleType::MultiSelect => {
                        let attribute = article_id(&attribute_id).ok_or(Rejection::BadQuery)?;
                        if !valid_choice_id(&value) {
                            return Err(Rejection::BadQuery);
                        }
                        return Ok(CatalogFilter::Contains {
                            attribute,
                            choice: value,
                        });
                    }
                };
                vec![Criterion {
                    attribute_id,
                    nominal,
                }]
            }
            (Some(json), None, None, None) if json.len() <= 8192 => {
                let criteria: Vec<Object<Criterion>> =
                    serde_json::from_str(&json).map_err(|_| Rejection::BadQuery)?;
                if criteria.iter().any(|Object(criterion)| {
                    matches!(criterion.nominal, Nominal::MultiSelect { .. })
                }) {
                    return Err(Rejection::BadQuery);
                }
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
                criteria
                    .into_iter()
                    .map(|Object(criterion)| criterion)
                    .collect()
            }
            _ => return Err(Rejection::BadQuery),
        };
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
        Ok(CatalogFilter::Exact(filters))
    }
}

#[derive(Serialize)]
pub(super) struct Match {
    #[serde(flatten)]
    article: ArticleSummary,
    assignment_revision: i32,
}

async fn filter_definition(
    store: &Store,
    scope: Scope,
    class: &Class,
    id: Uuid,
) -> Result<Attribute> {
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
    Ok(definition.body)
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
    let filters = query.filters()?;
    let class: Record<Class> = read(
        &collection(store.database(), CLASSES),
        scope,
        class_id,
        Some(revision),
    )
    .await?
    .ok_or(Rejection::Missing)?;
    match &filters {
        CatalogFilter::Exact(criteria) => {
            require_boolean_opt_in(
                &headers,
                criteria
                    .iter()
                    .any(|(_, nominal)| matches!(nominal, Nominal::Boolean { .. })),
            )?;
            for (id, nominal) in criteria {
                let definition = filter_definition(&store, scope, &class.body, *id).await?;
                if !definition.compatible_nominal(nominal) {
                    return Err(Rejection::Invalid(
                        "Incompatible nominal value, type or unit",
                    ));
                }
            }
        }
        CatalogFilter::Contains { attribute, choice } => {
            require_multi_select_opt_in(&headers, true)?;
            let definition = filter_definition(&store, scope, &class.body, *attribute).await?;
            if !definition.allows_choice(choice) {
                return Err(Rejection::Invalid(
                    "Incompatible multi-select choice or type",
                ));
            }
        }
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
