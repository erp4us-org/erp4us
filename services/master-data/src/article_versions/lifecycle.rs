//! A version stays on its compatibility line. Only its permitted use changes.
use super::{
    DEADLINE, Record, Scope, Store, VersionState, View, article_id, collection, free_text, problem,
    scoped, unavailable,
};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mongodb::{
    ClientSession,
    bson::{self, Document, doc},
    error::{Error, Result},
};
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Change {
    state: VersionState,
    reason: String,
    #[serde(with = "uuid::serde::hyphenated")]
    changed_by: Uuid,
    changed_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    expected_revision: u32,
    state: VersionState,
    reason: String,
}

enum Outcome {
    Changed(Box<Record>),
    Missing,
    Conflict,
}

fn allowed(before: VersionState, after: VersionState) -> bool {
    use VersionState::{Discontinued, Released, SparePartsOnly};
    matches!(
        (before, after),
        (Released, SparePartsOnly) | (SparePartsOnly, Discontinued)
    )
}

async fn apply(
    store: &Store,
    scope: Scope,
    article: Uuid,
    version: Uuid,
    command: &Command,
    session: &mut ClientSession,
) -> Result<Outcome> {
    let records = collection(store.database());
    let mut filter = scoped(scope, article);
    filter.insert("_id", version.to_string());
    let Some(mut record) = records
        .find_one(filter.clone())
        .session(&mut *session)
        .await?
    else {
        return Ok(Outcome::Missing);
    };
    if record.revision != command.expected_revision || !allowed(record.state, command.state) {
        return Ok(Outcome::Conflict);
    }
    filter.insert("revision", i64::from(record.revision));
    record.revision = record
        .revision
        .checked_add(1)
        .ok_or_else(|| Error::custom("Version revision overflow"))?;
    record.state = command.state;
    record.changes.push(Change {
        state: command.state,
        reason: command.reason.clone(),
        changed_by: scope.actor,
        changed_at: crate::article_management::now(),
    });
    if records
        .replace_one(filter, &record)
        .session(&mut *session)
        .await?
        .matched_count
        != 1
    {
        return Ok(Outcome::Conflict);
    }
    // Never move the current pointer backwards or overwrite a concurrent release.
    let mut current = Store::scoped_id(scope, article);
    current.insert("current_version.id", version.to_string());
    let state = bson::to_bson(&record.state).map_err(Error::custom)?;
    store
        .articles()
        .clone_with_type::<Document>()
        .update_one(current, doc! {"$set": {"current_version.state": state}})
        .session(session)
        .await?;
    Ok(Outcome::Changed(Box::new(record)))
}

pub(super) async fn change(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    Path((id, version)): Path<(String, String)>,
    body: std::result::Result<Json<Command>, JsonRejection>,
) -> Response {
    if scope.actor.is_nil() {
        return problem(StatusCode::FORBIDDEN, "A person must confirm this change");
    }
    let (Some(article), Some(version)) = (article_id(&id), article_id(&version)) else {
        return problem(StatusCode::BAD_REQUEST, "Invalid ID");
    };
    let Json(mut command) = match body {
        Ok(body) => body,
        Err(error) => return problem(error.status(), "Invalid JSON request"),
    };
    if command.expected_revision == 0
        || !matches!(
            command.state,
            VersionState::SparePartsOnly | VersionState::Discontinued
        )
    {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid revision or target state",
        );
    }
    let Some(reason) = free_text(&command.reason, super::MAX_REASON) else {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Give a reason of up to 500 characters",
        );
    };
    command.reason = reason;
    let run = async {
        let mut session = store.database().client().start_session().await?;
        session
            .start_transaction()
            .and_run((&store, &command), move |session, context| {
                let (store, command) = *context;
                Box::pin(apply(store, scope, article, version, command, session))
            })
            .await
    };
    match timeout(DEADLINE, run).await {
        Ok(Ok(Outcome::Changed(record))) => Json(View::from(*record)).into_response(),
        Ok(Ok(Outcome::Missing)) => problem(StatusCode::NOT_FOUND, "Version not found"),
        Ok(Ok(Outcome::Conflict)) => problem(
            StatusCode::CONFLICT,
            "The revision or lifecycle step no longer matches",
        ),
        Ok(Err(error)) => unavailable("change_version_lifecycle", error),
        Err(error) => unavailable("change_version_lifecycle", Error::custom(error)),
    }
}
