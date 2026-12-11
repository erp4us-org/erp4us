use super::{
    Rejection, Result, attribute_visibility, exact_path, id,
    localization::Locale,
    model::{Attribute, Class},
    read_attribute, read_class,
    repository::{ATTRIBUTES, AttributeVisibility, CURRENT_CLASSES, Record, collection, resolve},
};
use crate::{
    domain::{Scope, validate_article_name},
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
#[serde(deny_unknown_fields)]
pub(super) struct LocaleQuery {
    locale: Locale,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TermQuery {
    locale: Locale,
    term: String,
}

impl TermQuery {
    fn parse(query: std::result::Result<Query<Self>, QueryRejection>) -> Result<Self> {
        let Query(query) = query.map_err(|_| Rejection::BadQuery)?;
        validate_article_name(&query.term).map_err(|_| Rejection::BadQuery)?;
        Ok(query)
    }
}

#[derive(Serialize)]
pub(super) struct Localized<T> {
    locale: Locale,
    label: String,
    synonyms: Vec<String>,
    resource: T,
}

fn localized<T>(locale: Locale, record: Record<T>, name: impl FnOnce(&T) -> &str) -> Localized<T> {
    let (label, synonyms) = record.localizations.view(locale, name(&record.body));
    Localized {
        locale,
        label: label.to_owned(),
        synonyms: synonyms.to_vec(),
        resource: record.body,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    None,
    Unique,
    Ambiguous,
}

#[derive(Serialize)]
struct Candidate {
    id: Uuid,
    revision: i32,
    label: String,
}

#[derive(Serialize)]
pub(super) struct Resolution {
    outcome: Outcome,
    matches: Vec<Candidate>,
}

fn resolution<T>(locale: Locale, rows: Vec<Record<T>>, name: impl Fn(&T) -> &str) -> Resolution {
    let outcome = match rows.len() {
        0 => Outcome::None,
        1 => Outcome::Unique,
        _ => Outcome::Ambiguous,
    };
    let matches = rows
        .into_iter()
        .map(|row| Candidate {
            id: row.id,
            revision: row.revision,
            label: row.localizations.view(locale, name(&row.body)).0.to_owned(),
        })
        .collect();
    Resolution { outcome, matches }
}

pub(super) async fn resolve_attribute(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    headers: HeaderMap,
    query: std::result::Result<Query<TermQuery>, QueryRejection>,
) -> Result<Json<Resolution>> {
    let TermQuery { locale, term } = TermQuery::parse(query)?;
    let rows = resolve(
        &collection(store.database(), ATTRIBUTES),
        scope,
        locale,
        &term,
        attribute_visibility(&headers),
    )
    .await?;
    Ok(Json(resolution(locale, rows, |body: &Attribute| {
        &body.name
    })))
}

pub(super) async fn resolve_class(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    query: std::result::Result<Query<TermQuery>, QueryRejection>,
) -> Result<Json<Resolution>> {
    let TermQuery { locale, term } = TermQuery::parse(query)?;
    let rows = resolve(
        &collection(store.database(), CURRENT_CLASSES),
        scope,
        locale,
        &term,
        AttributeVisibility::ALL,
    )
    .await?;
    Ok(Json(resolution(locale, rows, |body: &Class| &body.name)))
}

pub(super) async fn get_attribute(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    Path(key): Path<String>,
    headers: HeaderMap,
    query: std::result::Result<Query<LocaleQuery>, QueryRejection>,
) -> Result<Json<Localized<Attribute>>> {
    let Query(LocaleQuery { locale }) = query.map_err(|_| Rejection::BadQuery)?;
    let record = read_attribute(&store, scope, id(&key)?, &headers).await?;
    Ok(Json(localized(locale, record, |body| &body.name)))
}

pub(super) async fn get_class(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    Path(path): Path<(String, String)>,
    query: std::result::Result<Query<LocaleQuery>, QueryRejection>,
) -> Result<Json<Localized<Class>>> {
    let Query(LocaleQuery { locale }) = query.map_err(|_| Rejection::BadQuery)?;
    let record = read_class(&store, scope, exact_path(path)?).await?;
    Ok(Json(localized(locale, record, |body| &body.name)))
}
