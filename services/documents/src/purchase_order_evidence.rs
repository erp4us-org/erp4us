//! Shared authorization and immutable-version provenance for purchase evidence.
use crate::{
    http::{App, Reply, db_error, json, not_found, parse_uuid},
    model::{DocumentRecord, VersionRecord},
    uploads::readable,
};
use axum::http::{HeaderMap, StatusCode};
use erp4us_identity::Scope;
use serde::Serialize;
use uuid::Uuid;

pub(crate) struct Source {
    document_id: Uuid,
    purchase_order_id: Uuid,
    revision: i64,
    pub(crate) version: VersionRecord,
}

#[derive(Serialize)]
struct Evidence<T> {
    document_id: Uuid,
    version: i64,
    purchase_order_id: Uuid,
    sha256: String,
    media_type: String,
    #[serde(flatten)]
    extraction: T,
}

impl Source {
    pub(crate) async fn load(
        app: &App,
        headers: &HeaderMap,
        scope: Scope,
        (document, number, purchase): (String, i64, String),
    ) -> Reply<Self> {
        let document_id = parse_uuid(&document)?;
        let purchase_order_id = parse_uuid(&purchase)?;
        let id = document_id.to_string();
        let record = app
            .store
            .document(scope, &id)
            .await
            .map_err(db_error)?
            .ok_or_else(not_found)?;
        authorize_link(app, headers, scope, &record, purchase_order_id).await?;
        let version = app
            .store
            .version(scope, &id, number)
            .await
            .map_err(db_error)?
            .ok_or_else(not_found)?;
        Ok(Self {
            document_id,
            purchase_order_id,
            revision: record.revision,
            version,
        })
    }

    pub(crate) async fn finish(
        self,
        app: &App,
        headers: &HeaderMap,
        scope: Scope,
        extraction: impl Serialize,
    ) -> Reply {
        // Link edits during storage I/O or parsing must not return evidence
        // for an order that is no longer linked.
        let current = app
            .store
            .document(scope, &self.document_id.to_string())
            .await
            .map_err(db_error)?
            .ok_or_else(not_found)?;
        if current.revision != self.revision {
            authorize_link(app, headers, scope, &current, self.purchase_order_id).await?;
        }
        Ok(json(
            StatusCode::OK,
            &Evidence {
                document_id: self.document_id,
                version: self.version.version,
                purchase_order_id: self.purchase_order_id,
                sha256: self.version.sha256,
                media_type: self.version.media_type,
                extraction,
            },
        ))
    }
}

async fn authorize_link(
    app: &App,
    headers: &HeaderMap,
    scope: Scope,
    record: &DocumentRecord,
    purchase_order_id: Uuid,
) -> Reply<()> {
    if !record.references().is_some_and(|references| {
        references.iter().any(|reference| {
            reference.kind == "purchase-order" && reference.id == purchase_order_id
        })
    }) {
        return Err(not_found());
    }
    readable(app, headers, scope, record).await
}
