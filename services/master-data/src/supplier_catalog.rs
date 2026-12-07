use crate::{
    domain::Scope,
    http::{problem, unavailable},
    partners,
    store::Store,
};
use axum::{
    Extension, Json,
    extract::{Query, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mongodb::{
    ClientSession, Collection,
    bson::{Document, doc},
    error::Error,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Reference {
    supplier_id: Uuid,
    value: String,
}

impl Reference {
    fn valid(&self) -> bool {
        !self.supplier_id.is_nil()
            && (1..=64).contains(&self.value.chars().count())
            && !self.value.trim().is_empty()
            && !self.value.chars().any(char::is_control)
    }
}

fn key(scope: Scope, supplier_id: Uuid, value: &str) -> Document {
    doc! { "_id": {
        "tenant": scope.tenant.to_string(),
        "organization": scope.organization.to_string(),
        "supplier": supplier_id.to_string(),
        "scheme": "supplier-catalog",
        "value": value,
    }}
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Binding {
    supplier_id: Uuid,
    value: String,
    article_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Import {
    bindings: Vec<Binding>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    #[serde(with = "uuid::serde::hyphenated")]
    article_id: Uuid,
}

enum Failure {
    Conflict,
    MissingReference,
    Database(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Database(error)
    }
}

fn collection(store: &Store) -> Collection<Target> {
    store.database().collection("supplier_catalog")
}

pub(crate) async fn lookup(
    store: &Store,
    scope: Scope,
    supplier_id: Uuid,
    value: &str,
) -> Result<Option<Uuid>, Error> {
    Ok(collection(store)
        .find_one(key(scope, supplier_id, value))
        .await?
        .map(|target| target.article_id))
}

async fn import_batch(
    store: &Store,
    scope: Scope,
    bindings: BTreeMap<(Uuid, String), Uuid>,
) -> Result<(), Failure> {
    let mut session = store.database().client().start_session().await?;
    session.start_transaction().await?;
    let result = stage_batch(store, scope, bindings, &mut session).await;
    if let Err(failure) = result {
        session.abort_transaction().await?;
        return Err(failure);
    }
    session.commit_transaction().await?;
    Ok(())
}

async fn stage_batch(
    store: &Store,
    scope: Scope,
    bindings: BTreeMap<(Uuid, String), Uuid>,
    session: &mut ClientSession,
) -> Result<(), Failure> {
    let catalog = collection(store);
    let mut new_bindings = Vec::new();
    for ((supplier_id, value), article_id) in bindings {
        if !partners::supplier_exists(store, scope, supplier_id, session).await?
            || !store.article_exists(scope, article_id, session).await?
        {
            return Err(Failure::MissingReference);
        }
        let key = key(scope, supplier_id, &value);
        match catalog.find_one(key.clone()).session(&mut *session).await? {
            Some(target) if target.article_id != article_id => return Err(Failure::Conflict),
            Some(_) => {}
            None => {
                let mut document = key;
                document.insert("articleId", article_id.to_string());
                document.insert("createdBy", scope.actor.to_string());
                new_bindings.push(document);
            }
        }
    }
    if !new_bindings.is_empty() {
        store
            .database()
            .collection::<Document>("supplier_catalog")
            .insert_many(new_bindings)
            .session(session)
            .await?;
    }
    Ok(())
}

pub(crate) async fn import(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    body: Result<Json<Import>, JsonRejection>,
) -> Response {
    let Json(command) = match body {
        Ok(body) => body,
        Err(rejection) => return problem(rejection.status(), "Invalid JSON request"),
    };
    if !(1..=20).contains(&command.bindings.len()) {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Expected 1 to 20 bindings",
        );
    }
    let mut bindings = BTreeMap::new();
    for binding in command.bindings {
        let reference = Reference {
            supplier_id: binding.supplier_id,
            value: binding.value,
        };
        if !reference.valid() || binding.article_id.is_nil() {
            return problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid supplier catalogue binding",
            );
        }
        let previous =
            bindings.insert((reference.supplier_id, reference.value), binding.article_id);
        if previous.is_some_and(|article| article != binding.article_id) {
            return problem(
                StatusCode::CONFLICT,
                "Conflicting supplier catalogue binding",
            );
        }
    }
    match import_batch(&store, scope, bindings).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(Failure::Conflict) => problem(
            StatusCode::CONFLICT,
            "Conflicting supplier catalogue binding",
        ),
        Err(Failure::MissingReference) => {
            problem(StatusCode::NOT_FOUND, "Supplier or Article not found")
        }
        Err(Failure::Database(error)) => unavailable("import_supplier_catalog", error),
    }
}

pub(crate) async fn find(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    query: Result<Query<Reference>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(reference)) = query else {
        return problem(StatusCode::BAD_REQUEST, "Invalid supplier catalogue query");
    };
    if !reference.valid() {
        return problem(StatusCode::BAD_REQUEST, "Invalid supplier catalogue query");
    }
    match lookup(&store, scope, reference.supplier_id, &reference.value).await {
        Ok(Some(article_id)) => Json(Target { article_id }).into_response(),
        Ok(None) => problem(
            StatusCode::NOT_FOUND,
            "Supplier catalogue binding not found",
        ),
        Err(error) => unavailable("find_supplier_catalog", error),
    }
}
