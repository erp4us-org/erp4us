//! Discoverable facets of one class revision.
//!
//! The summary answers "what can I filter by, and what is in stock of values?"
//! for the current assignments of a published class revision. It reads the same
//! owner data and applies the same typed criteria as the article list, so the
//! counts always describe the Articles that list would return.
use super::{
    Rejection, Result, accepts_boolean, accepts_multi_select, accepts_range,
    catalog::{Criterion, criteria_filter, validate_filters},
    exact_path,
    model::{Attribute, Class, FacetKind, Object},
    repository::{CLASSES, Record, attributes, collection, facet_counts, read},
};
use crate::{domain::Scope, store::Store};
use axum::{
    Extension, Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::HeaderMap,
};
use mongodb::bson::{Bson, Document};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FacetQuery {
    criteria: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Facets {
    class_id: Uuid,
    class_revision: i32,
    articles: u64,
    attributes: Vec<Facet>,
}

#[derive(Serialize)]
pub(super) struct Facet {
    attribute_id: Uuid,
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    required: bool,
    recorded: u64,
    unknown: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    values: Option<Vec<Count>>,
}

#[derive(Serialize)]
struct Count {
    value: Value,
    count: u64,
}

fn count(value: Option<&Bson>) -> u64 {
    match value {
        Some(Bson::Int32(n)) => u64::try_from(*n).unwrap_or(0),
        Some(Bson::Int64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

fn rows<'a>(result: &'a Document, field: &str) -> impl Iterator<Item = &'a Document> {
    result
        .get_array(field)
        .into_iter()
        .flatten()
        .filter_map(Bson::as_document)
}

fn by_attribute(result: &Document, field: &str) -> HashMap<String, Document> {
    rows(result, field)
        .filter_map(|row| Some((row.get_str("_id").ok()?.to_owned(), row.clone())))
        .collect()
}

/// Counts per (attribute, value) pair, keyed by attribute ID text and value text.
fn pairs(result: &Document, field: &str) -> HashMap<(String, String), u64> {
    rows(result, field)
        .filter_map(|row| {
            let key = row.get_document("_id").ok()?;
            let value = match key.get("v")? {
                Bson::String(text) => text.clone(),
                Bson::Boolean(flag) => flag.to_string(),
                _ => return None,
            };
            Some((
                (key.get_str("a").ok()?.to_owned(), value),
                count(row.get("n")),
            ))
        })
        .collect()
}

fn hidden(definition: &Attribute, headers: &HeaderMap) -> bool {
    (definition.is_boolean() && !accepts_boolean(headers))
        || (definition.is_multi_select() && !accepts_multi_select(headers))
        || (definition.has_range() && !accepts_range(headers))
}

fn criteria(query: Option<String>) -> Result<super::model::CatalogFilter> {
    let items: Vec<Object<Criterion>> = match query {
        None => Vec::new(),
        Some(json) if json.len() <= 8192 => {
            serde_json::from_str(&json).map_err(|_| Rejection::BadQuery)?
        }
        Some(_) => return Err(Rejection::BadQuery),
    };
    criteria_filter(items.into_iter().map(|Object(item)| item).collect())
}

pub(super) async fn facets(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    Path(path): Path<(String, String)>,
    headers: HeaderMap,
    query: std::result::Result<Query<FacetQuery>, QueryRejection>,
) -> Result<Json<Facets>> {
    let class = exact_path(path)?;
    let Query(query) = query.map_err(|_| Rejection::BadQuery)?;
    let filters = criteria(query.criteria)?;
    let record: Record<Class> = read(
        &collection(store.database(), CLASSES),
        scope,
        class.0,
        Some(class.1),
    )
    .await?
    .ok_or(Rejection::Missing)?;
    validate_filters(&store, scope, class, &filters, &headers).await?;

    let definitions = attributes(&store, scope, record.body.attribute_ids()).await?;
    let result = facet_counts(&store, scope, class, &filters).await?;
    let articles = rows(&result, "total")
        .next()
        .map_or(0, |row| count(row.get("n")));
    let recorded = by_attribute(&result, "recorded");
    let numeric = by_attribute(&result, "numeric");
    let scalar = pairs(&result, "scalar");
    let choices = pairs(&result, "choices");

    let mut summary = Vec::new();
    for (id, required) in record.body.slots() {
        let definition = definitions
            .get(&id)
            .ok_or_else(|| mongodb::error::Error::custom("Missing published attribute"))?;
        if hidden(definition, &headers) {
            continue;
        }
        let key = id.to_string();
        let seen = recorded.get(&key).map_or(0, |row| count(row.get("n")));
        let mut facet = Facet {
            attribute_id: id,
            name: definition.name.clone(),
            kind: "text",
            required,
            recorded: seen,
            unknown: articles.saturating_sub(seen),
            unit: None,
            min: None,
            max: None,
            values: None,
        };
        let tally = |source: &HashMap<(String, String), u64>, value: &str| Count {
            value: Value::from(value),
            count: source
                .get(&(key.clone(), value.to_owned()))
                .copied()
                .unwrap_or(0),
        };
        match definition.facet_kind() {
            FacetKind::Text => {}
            FacetKind::Boolean => {
                facet.kind = "boolean";
                facet.values = Some(
                    [true, false]
                        .into_iter()
                        .map(|flag| Count {
                            value: Value::from(flag),
                            count: scalar
                                .get(&(key.clone(), flag.to_string()))
                                .copied()
                                .unwrap_or(0),
                        })
                        .collect(),
                );
            }
            FacetKind::Enum(allowed) => {
                facet.kind = "enum";
                facet.values = Some(allowed.iter().map(|value| tally(&scalar, value)).collect());
            }
            FacetKind::MultiSelect(allowed) => {
                facet.kind = "multi_select";
                facet.values = Some(allowed.iter().map(|value| tally(&choices, value)).collect());
            }
            FacetKind::Integer | FacetKind::Decimal(_) => {
                let bound = |field: &str| {
                    let text = numeric.get(&key)?.get_str(field).ok()?;
                    if matches!(definition.facet_kind(), FacetKind::Integer) {
                        text.parse::<i64>().ok().map(Value::from)
                    } else {
                        Some(Value::from(text))
                    }
                };
                facet.min = bound("min");
                facet.max = bound("max");
                if let FacetKind::Decimal(unit) = definition.facet_kind() {
                    facet.kind = "decimal";
                    facet.unit = Some(unit.to_owned());
                } else {
                    facet.kind = "integer";
                }
            }
        }
        summary.push(facet);
    }
    Ok(Json(Facets {
        class_id: class.0,
        class_revision: class.1,
        articles,
        attributes: summary,
    }))
}
