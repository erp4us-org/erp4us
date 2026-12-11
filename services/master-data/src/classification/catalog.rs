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
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::fmt;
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
    criteria: Option<String>,
    after: Option<String>,
    limit: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Criterion {
    attribute_id: String,
    #[serde(rename = "type")]
    kind: ExactType,
    value: String,
}

// Serde's derived struct decoder also accepts positional arrays. Force JSON
// objects here so the query accepts only the documented named fields.
#[derive(Deserialize)]
struct CriterionObject(#[serde(deserialize_with = "criterion_object")] Criterion);

fn criterion_object<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Criterion, D::Error> {
    struct ObjectVisitor;

    impl<'de> Visitor<'de> for ObjectVisitor {
        type Value = Criterion;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an exact criterion object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> std::result::Result<Criterion, M::Error> {
            Criterion::deserialize(MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_map(ObjectVisitor)
}

impl CatalogQuery {
    fn criteria(self) -> Result<Vec<Criterion>> {
        match (self.criteria, self.attribute_id, self.kind, self.value) {
            (None, None, None, None) => Ok(Vec::new()),
            (None, Some(attribute_id), Some(kind), Some(value)) => Ok(vec![Criterion {
                attribute_id,
                kind,
                value,
            }]),
            (Some(json), None, None, None) if json.len() <= 8192 => {
                let criteria: Vec<CriterionObject> =
                    serde_json::from_str(&json).map_err(|_| Rejection::BadQuery)?;
                if !(2..=4).contains(&criteria.len()) {
                    return Err(Rejection::BadQuery);
                }
                Ok(criteria.into_iter().map(|criterion| criterion.0).collect())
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
    kind: &ExactType,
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
    let criteria = query.criteria()?;
    let mut filters = Vec::with_capacity(criteria.len());
    for criterion in &criteria {
        let id = article_id(&criterion.attribute_id).ok_or(Rejection::BadQuery)?;
        if validate_article_name(&criterion.value).is_err()
            || filters.iter().any(|(seen, _)| *seen == id)
        {
            return Err(Rejection::BadQuery);
        }
        filters.push((id, criterion));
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
    let mut exact = Vec::with_capacity(filters.len());
    for (id, criterion) in filters {
        let value = criterion.value.as_str();
        let kind = validate_filter(&store, scope, &class.body, id, &criterion.kind, value).await?;
        exact.push((id, kind, value));
    }
    let (rows, next_after) =
        list_assigned(&store, scope, (class_id, revision), &exact, after, limit).await?;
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
