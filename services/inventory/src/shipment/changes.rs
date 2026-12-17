//! Each service entry is a new row. The unique revision serializes competing
//! changes, and its resulting parts let readers start at the latest entry.
use super::{
    SERIAL_NUMBERS,
    components::{self, Component},
    duplicate,
    instances::Instance,
};
use crate::query::{Inventory, authorize};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use erp4us_assistant_tools::canonical;
use erp4us_identity::Scope;
use mongodb::{
    Database, IndexModel,
    bson::{DateTime, Document, doc},
    error::Error,
    options::IndexOptions,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const CHANGES: &str = "instance_changes";
const READ: &str = "inventory.instance.read";
const WRITE: &str = "inventory.instance.change";
const INVALID: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
const CONFLICT: StatusCode = StatusCode::CONFLICT;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const PAGE: usize = 25;

pub(crate) async fn indexes(db: &Database) -> Result<(), Error> {
    let unique = |field: &str| {
        IndexModel::builder()
            .keys(doc! {"tenant":1, "organization":1, "instance_id":1, field:1})
            .options(IndexOptions::builder().unique(true).build())
            .build()
    };
    db.collection::<Entry>(CHANGES)
        .create_indexes([
            unique("change.revision"),
            unique("change.command.command_id"),
        ])
        .await?;
    Ok(())
}

pub(super) fn routes(router: Router<Inventory>) -> Router<Inventory> {
    router.route(
        "/v1/inventory/instances/{instance_id}/changes",
        get(history)
            .post(record)
            .layer(DefaultBodyLimit::max(32 * 1024)),
    )
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Command {
    command_id: String,
    expected_revision: u32,
    reason: String,
    #[serde(default)]
    removed: Vec<Component>,
    #[serde(default)]
    installed: Vec<Component>,
}

#[derive(Deserialize, Serialize)]
struct InstanceChange {
    revision: u32,
    changed_by: String,
    changed_at: String,
    command: Command,
}

#[derive(Deserialize, Serialize)]
struct Entry {
    tenant: String,
    organization: String,
    instance_id: String,
    change: InstanceChange,
    resulting: Vec<Component>,
}

fn filter(scope: Scope, id: &str) -> Document {
    doc! {"tenant":scope.tenant.to_string(),"organization":scope.organization.to_string(),"instance_id":id}
}

/// Match against the last recorded state, even when it contains no parts.
/// Only units without a change fall back to their delivered components.
pub(super) fn latest_parts(scope: Scope) -> Document {
    doc! {"$lookup": {
        "from": CHANGES,
        "localField": "instanceId",
        "foreignField": "instance_id",
        "pipeline": [
            {"$match": {"tenant": scope.tenant.to_string(), "organization": scope.organization.to_string()}},
            {"$sort": {"change.revision": -1}},
            {"$limit": 1},
            {"$project": {"_id": 0, "resulting": 1}},
        ],
        "as": "latest",
    }}
}

pub(super) async fn current(
    db: &Database,
    scope: Scope,
    id: &str,
    delivered: Vec<Component>,
) -> Result<(u32, Vec<Component>), Error> {
    let latest = db
        .collection::<Entry>(CHANGES)
        .find_one(filter(scope, id))
        .sort(doc! {"change.revision":-1})
        .await?;
    Ok(latest.map_or((0, delivered), |entry| {
        (entry.change.revision, entry.resulting)
    }))
}

async fn delivered(db: &Database, scope: Scope, id: &str) -> Result<Vec<Component>, StatusCode> {
    canonical(id).ok_or(StatusCode::BAD_REQUEST)?;
    db.collection::<Instance>(SERIAL_NUMBERS)
        .find_one(components::filter(scope, id))
        .await
        .map_err(|_| UNAVAILABLE)?
        .map(|unit| unit.components)
        .ok_or(StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default)]
    after_revision: u32,
}

#[derive(Serialize)]
struct History {
    revision: u32,
    delivered_components: Vec<Component>,
    current_components: Vec<Component>,
    items: Vec<InstanceChange>,
    next_after_revision: Option<u32>,
}

async fn history(
    State(state): State<Inventory>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(page): Query<Page>,
) -> Result<Json<History>, StatusCode> {
    let scope = authorize(&state.auth, &headers, READ)?;
    let db = &state.db;
    tokio::time::timeout(Duration::from_secs(8), async {
        let initial = delivered(db, scope, &id).await?;
        let (revision, now) = current(db, scope, &id, initial.clone())
            .await
            .map_err(|_| UNAVAILABLE)?;
        let mut query = filter(scope, &id);
        query.insert(
            "change.revision",
            doc! {"$gt":i64::from(page.after_revision), "$lte":i64::from(revision)},
        );
        let mut cursor = db
            .collection::<Entry>(CHANGES)
            .find(query)
            .sort(doc! {"change.revision":1})
            .limit(PAGE as i64)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let mut items = vec![];
        while cursor.advance().await.map_err(|_| UNAVAILABLE)? {
            items.push(
                cursor
                    .deserialize_current()
                    .map_err(|_| UNAVAILABLE)?
                    .change,
            );
        }
        let next_after_revision = items
            .last()
            .map(|item| item.revision)
            .filter(|last| *last < revision);
        Ok(Json(History {
            revision,
            delivered_components: initial,
            current_components: now,
            items,
            next_after_revision,
        }))
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

fn apply(mut parts: Vec<Component>, command: &Command) -> Result<Vec<Component>, StatusCode> {
    let same = |a: &Component, b: &Component| {
        a.article_id == b.article_id
            && a.version_id == b.version_id
            && a.instance_id == b.instance_id
            && a.quantity.unit == b.quantity.unit
    };
    for remove in &command.removed {
        if !remove.quantity.value.is_positive()
            || (remove.instance_id.is_some()
                && crate::values::counted(&remove.quantity, 1) != Some(1))
        {
            return Err(INVALID);
        }
        let mut left = remove.quantity.value;
        for part in parts.iter_mut().filter(|part| same(part, remove)) {
            let take = left.min(part.quantity.value);
            left = left.checked_sub(&take).map_err(|_| INVALID)?;
            part.quantity.value = part
                .quantity
                .value
                .checked_sub(&take)
                .map_err(|_| INVALID)?;
        }
        if !left.is_zero() {
            return Err(CONFLICT);
        }
        parts.retain(|part| !part.quantity.value.is_zero());
    }
    for add in &command.installed {
        if add.instance_id.is_some() && parts.iter().any(|part| part.instance_id == add.instance_id)
        {
            return Err(CONFLICT);
        }
        if let Some(part) = parts.iter_mut().find(|p| same(p, add)) {
            part.quantity = part
                .quantity
                .checked_add(&add.quantity)
                .map_err(|_| INVALID)?;
        } else {
            parts.push(add.clone());
        }
    }
    if parts.len() > components::MAX {
        return Err(INVALID);
    }
    Ok(parts)
}

async fn replay(
    db: &Database,
    scope: Scope,
    id: &str,
    command: &Command,
) -> Result<Option<InstanceChange>, StatusCode> {
    let mut query = filter(scope, id);
    query.insert("change.command.command_id", &command.command_id);
    let Some(entry) = db
        .collection::<Entry>(CHANGES)
        .find_one(query)
        .await
        .map_err(|_| UNAVAILABLE)?
    else {
        return Ok(None);
    };
    if entry.change.changed_by != scope.actor.to_string() || &entry.change.command != command {
        return Err(CONFLICT);
    }
    Ok(Some(entry.change))
}

async fn record(
    State(state): State<Inventory>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Command>, JsonRejection>,
) -> Result<(StatusCode, Json<InstanceChange>), StatusCode> {
    let scope = authorize(&state.auth, &headers, WRITE)?;
    let reader = authorize(&state.auth, &headers, READ)?;
    if scope.actor.is_nil()
        || (reader.tenant, reader.organization, reader.actor)
            != (scope.tenant, scope.organization, scope.actor)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let Json(command) = body.map_err(|e| e.status())?;
    if canonical(&command.command_id).is_none()
        || command.reason.trim().is_empty()
        || command.reason.chars().count() > 500
        || command.reason.chars().any(char::is_control)
        || command.removed.len() + command.installed.len() > components::MAX
        || command
            .installed
            .iter()
            .any(|p| p.instance_id.as_ref() == Some(&id))
    {
        return Err(INVALID);
    }
    let db = &state.db;
    tokio::time::timeout(Duration::from_secs(10), async {
        let initial = delivered(db, scope, &id).await?;
        if let Some(existing) = replay(db, scope, &id, &command).await? {
            return Ok((StatusCode::OK, Json(existing)));
        }
        let (revision, parts) = current(db, scope, &id, initial)
            .await
            .map_err(|_| UNAVAILABLE)?;
        if revision != command.expected_revision {
            return replay(db, scope, &id, &command)
                .await?
                .map(|entry| (StatusCode::OK, Json(entry)))
                .ok_or(CONFLICT);
        }
        let added: Vec<_> = command.installed.iter().collect();
        components::verify(db, &headers, scope, &added).await?;
        let resulting = apply(parts, &command)?;
        let entry = Entry {
            tenant: scope.tenant.to_string(),
            organization: scope.organization.to_string(),
            instance_id: id.clone(),
            change: InstanceChange {
                revision: revision.checked_add(1).ok_or(CONFLICT)?,
                changed_by: scope.actor.to_string(),
                changed_at: DateTime::now()
                    .try_to_rfc3339_string()
                    .map_err(|_| UNAVAILABLE)?,
                command,
            },
            resulting,
        };
        match db.collection::<Entry>(CHANGES).insert_one(&entry).await {
            Ok(_) => Ok((StatusCode::CREATED, Json(entry.change))),
            Err(error) if duplicate(&error) => replay(db, scope, &id, &entry.change.command)
                .await?
                .map(|entry| (StatusCode::OK, Json(entry)))
                .ok_or(CONFLICT),
            Err(_) => Err(UNAVAILABLE),
        }
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}
