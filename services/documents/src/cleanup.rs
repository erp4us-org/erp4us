//! Recovery of interrupted uploads and orphan cleanup.
//!
//! Only unpublished keys are reaped. An expired upload is first made
//! terminal (`abandoned`) so it can no longer be claimed or finalized, then its
//! exact key is deleted. A second deletion after a delay removes a late write
//! that was already in flight. Terminal keys remain eligible for periodic
//! rechecks because a server can finish a PUT after the client timed out.
use crate::{http::App, model::UploadRecord};
use mongodb::bson::DateTime;
use std::time::Duration;

const BATCH: i64 = 100;
/// Give an in-flight write a chance to settle before the second delete.
const TOMBSTONE_DELAY: Duration = Duration::from_secs(20);
const RECHECK_INTERVAL: Duration = Duration::from_secs(3600);

pub(crate) async fn sweep_once(app: &App) -> mongodb::error::Result<usize> {
    let mut handled = 0;
    handled += app.store.abandon_expired(BATCH).await?.len();
    for upload in app.store.abandoned_pending_first(BATCH).await? {
        if delete_abandoned(app, &upload).await {
            app.store.mark_first_delete(&upload.id).await?;
            handled += 1;
        }
    }
    let before = DateTime::from_millis(
        DateTime::now().timestamp_millis() - TOMBSTONE_DELAY.as_millis() as i64,
    );
    let recheck_before = DateTime::from_millis(
        DateTime::now().timestamp_millis() - RECHECK_INTERVAL.as_millis() as i64,
    );
    let second = app.store.abandoned_pending_second(before, BATCH).await?;
    let rechecks = app
        .store
        .cleaned_pending_recheck(recheck_before, BATCH)
        .await?;
    for upload in second.into_iter().chain(rechecks) {
        if delete_abandoned(app, &upload).await {
            app.store.mark_cleaned(&upload.id).await?;
            handled += 1;
        }
    }
    for upload in app
        .store
        .released_with_discarded_keys(recheck_before, BATCH)
        .await?
    {
        if delete_discarded(app, &upload).await {
            app.store.mark_discarded_checked(&upload.id).await?;
            handled += 1;
        }
    }
    Ok(handled)
}

async fn delete_abandoned(app: &App, upload: &UploadRecord) -> bool {
    app.storage.delete(&upload.storage_key).await.is_ok() && delete_discarded(app, upload).await
}

async fn delete_discarded(app: &App, upload: &UploadRecord) -> bool {
    for key in &upload.discarded_keys {
        // The current key on a released upload belongs to its immutable version.
        if key != &upload.storage_key && app.storage.delete(key).await.is_err() {
            return false;
        }
    }
    true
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
