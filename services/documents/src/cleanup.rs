//! Recovery of interrupted uploads and orphan cleanup.
//!
//! Only unreleased uploads past their expiry are reaped. An upload is first made
//! terminal (`abandoned`) so it can no longer be claimed or finalized, then its
//! exact key is deleted. A second deletion after a delay removes a late write
//! that was already in flight. Released objects are never touched.
use crate::{http::App, model::UploadRecord};
use mongodb::bson::DateTime;
use std::time::Duration;

const BATCH: i64 = 100;
/// Longer than the storage write timeout, so a stalled write cannot outlive it.
const TOMBSTONE_DELAY: Duration = Duration::from_secs(20);

pub(crate) async fn sweep_once(app: &App) -> mongodb::error::Result<usize> {
    let mut handled = 0;
    handled += app.store.abandon_expired(BATCH).await?.len();
    for upload in app.store.abandoned_pending_first(BATCH).await? {
        if delete_object(app, &upload).await {
            app.store.mark_first_delete(&upload.id).await?;
            handled += 1;
        }
    }
    let before = DateTime::from_millis(
        DateTime::now().timestamp_millis() - TOMBSTONE_DELAY.as_millis() as i64,
    );
    for upload in app.store.abandoned_pending_second(before, BATCH).await? {
        if delete_object(app, &upload).await {
            app.store.mark_cleaned(&upload.id).await?;
            handled += 1;
        }
    }
    Ok(handled)
}

async fn delete_object(app: &App, upload: &UploadRecord) -> bool {
    app.storage.delete(&upload.storage_key).await.is_ok()
}

pub(crate) async fn sweep_forever(app: App, interval: Duration) {
    let mut ticker = tokio::time::interval(interval);
    loop {
        ticker.tick().await;
        match sweep_once(&app).await {
            Ok(0) => {}
            Ok(count) => tracing::info!(count, "Document upload cleanup progressed"),
            Err(_) => tracing::warn!("Document upload cleanup failed"),
        }
    }
}
