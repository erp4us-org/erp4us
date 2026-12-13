//! Recovery for article image objects.
//!
//! Object storage and MongoDB cannot share a transaction. Before an object is
//! written, or in the same transaction that dereferences it, its key is
//! recorded here. A sweeper deletes objects that no image record references,
//! so a crash, an outage or a failed transaction never leaves an object
//! without an owner that will eventually clean it up.
use super::collection;
use crate::store::Store;
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{DateTime, Document, doc},
    options::IndexOptions,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const CLEANUP: &str = "article_image_cleanup";
const BATCH: i64 = 25;
/// An upload that has not committed after this long is abandoned.
const UPLOAD_GRACE: Duration = Duration::from_secs(15 * 60);
const DEFAULT_SWEEP_SECONDS: u64 = 30;

#[derive(Serialize, Deserialize)]
struct Pending {
    #[serde(rename = "_id")]
    object_key: String,
    due_at: DateTime,
}

fn pending(database: &Database) -> Collection<Pending> {
    database.collection(CLEANUP)
}

fn due_in(delay: Duration) -> DateTime {
    let millis = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
    DateTime::from_millis(DateTime::now().timestamp_millis().saturating_add(millis))
}

pub(super) async fn ensure_indexes(database: &Database) -> mongodb::error::Result<()> {
    pending(database)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "due_at": 1 })
                .options(
                    IndexOptions::builder()
                        .name("article_image_cleanup_due_v1".to_owned())
                        .build(),
                )
                .build(),
        )
        .await?;
    let images = collection(database);
    for (name, key) in [
        ("article_images_object_key_v1", "object_key"),
        ("article_images_thumbnail_key_v1", "thumbnail.object_key"),
    ] {
        images
            .create_index(
                IndexModel::builder()
                    .keys(doc! { key: 1 })
                    .options(IndexOptions::builder().name(name.to_owned()).build())
                    .build(),
            )
            .await?;
    }
    Ok(())
}

/// Reserve fresh keys before writing. A duplicate pending key fails the
/// insert. Check live references after reserving, since a committed upload
/// removes its reservation. Even a colliding UUID must never overwrite it.
pub(super) async fn reserve_upload(
    database: &Database,
    keys: &[String],
) -> mongodb::error::Result<bool> {
    let due_at = due_in(UPLOAD_GRACE);
    pending(database)
        .insert_many(keys.iter().map(|key| Pending {
            object_key: key.clone(),
            due_at,
        }))
        .await?;
    Ok(!referenced(database, keys).await?)
}

/// Queue released keys inside the transaction that removes the image record.
pub(super) async fn schedule_now(
    database: &Database,
    keys: &[String],
    session: &mut ClientSession,
) -> mongodb::error::Result<()> {
    let due_at = due_in(Duration::ZERO);
    for key in keys {
        pending(database)
            .replace_one(
                doc! { "_id": key },
                Pending {
                    object_key: key.clone(),
                    due_at,
                },
            )
            .upsert(true)
            .session(&mut *session)
            .await?;
    }
    Ok(())
}

/// Claims keys for a committing image record.
pub(super) async fn claim(
    database: &Database,
    keys: &[String],
    session: &mut ClientSession,
) -> mongodb::error::Result<()> {
    pending(database)
        .delete_many(doc! { "_id": { "$in": keys } })
        .session(&mut *session)
        .await?;
    Ok(())
}

pub(super) async fn forget(database: &Database, keys: &[String]) {
    if pending(database)
        .delete_many(doc! { "_id": { "$in": keys } })
        .await
        .is_err()
    {
        tracing::warn!("Image cleanup entries could not be cleared; the sweeper will retry");
    }
}

async fn referenced(database: &Database, keys: &[String]) -> mongodb::error::Result<bool> {
    let images = collection(database).clone_with_type::<Document>();
    Ok(images
        .find_one(doc! { "$or": [
            { "object_key": { "$in": keys } },
            { "thumbnail.object_key": { "$in": keys } },
        ] })
        .projection(doc! { "_id": 1 })
        .max_time(Duration::from_secs(5))
        .await?
        .is_some())
}

/// Deletes due, unreferenced objects. Returns the number of objects deleted.
/// Safe to run on several instances: deleting an absent object succeeds.
pub(crate) async fn sweep(store: &Store) -> mongodb::error::Result<usize> {
    let Some(storage) = store.image_storage() else {
        return Ok(0);
    };
    let database = store.database();
    let mut cursor = pending(database)
        .find(doc! { "due_at": { "$lte": DateTime::now() } })
        .sort(doc! { "due_at": 1 })
        .limit(BATCH)
        .max_time(Duration::from_secs(5))
        .await?;
    let mut due = Vec::new();
    while cursor.advance().await? {
        due.push(cursor.deserialize_current()?.object_key);
    }
    let mut deleted = 0;
    for key in due {
        if !referenced(database, std::slice::from_ref(&key)).await? {
            if storage.delete(&key).await.is_err() {
                continue;
            }
            deleted += 1;
        }
        pending(database).delete_one(doc! { "_id": &key }).await?;
    }
    Ok(deleted)
}

/// `MASTER_DATA_IMAGE_SWEEP_SECONDS` (1 to 3600, default 30) paces the sweeper.
fn sweep_interval() -> Duration {
    let seconds = std::env::var("MASTER_DATA_IMAGE_SWEEP_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| (1..=3600).contains(seconds))
        .unwrap_or(DEFAULT_SWEEP_SECONDS);
    Duration::from_secs(seconds)
}

/// Runs [`sweep`] until the task is aborted.
pub(crate) async fn sweep_forever(store: Store) {
    let mut interval = tokio::time::interval(sweep_interval());
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match sweep(&store).await {
            Ok(0) => {}
            Ok(count) => tracing::info!(count, "Deleted unreferenced article image objects"),
            Err(error) => tracing::warn!(%error, "Article image cleanup sweep failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_times_move_forward() {
        let now = DateTime::now().timestamp_millis();
        assert!(due_in(UPLOAD_GRACE).timestamp_millis() >= now + 899_000);
        assert!(due_in(Duration::ZERO).timestamp_millis() >= now);
    }
}
