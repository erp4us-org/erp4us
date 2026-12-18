//! Short-lived, actor-bound download grants and their redemption.
//!
//! The grant travels in a POST body, never in a URL, and storage is never
//! exposed: Documents reads the object, re-verifies its SHA-256 and streams the
//! bytes itself. A copied grant is useless to any other actor.
use crate::{
    content,
    http::{App, Reply, db_error, fail as problem, no_store, not_found, parse_json, parse_uuid},
    model::{AuditRecord, GrantRecord, VersionRecord, rfc3339},
    uploads::{audit, readable},
};
use axum::{
    Extension,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use erp4us_identity::Scope;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize)]
struct GrantView {
    grant: String,
    redeem_path: String,
    expires_at: String,
}

pub(crate) async fn grant(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path((id, number)): Path<(String, i64)>,
    headers: HeaderMap,
) -> Reply {
    let id = parse_uuid(&id)?.to_string();
    let record = app
        .store
        .document(scope, &id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    readable(&app, &headers, scope, &record).await?;
    app.store
        .version(scope, &id, number)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let download_id = Uuid::new_v4().to_string();
    let now = DateTime::now().timestamp_millis();
    let ttl = app.config.grant_ttl.as_millis() as i64;
    let expires_at = DateTime::from_millis(now + ttl);
    let stored = GrantRecord {
        id: content::sha256_hex(token.as_bytes()),
        download_id: download_id.clone(),
        tenant_id: scope.tenant.to_string(),
        organization_id: scope.organization.to_string(),
        actor_id: scope.actor.to_string(),
        document_id: id.clone(),
        version: number,
        expires_at,
        purge_at: DateTime::from_millis(now + ttl + 3_600_000),
    };
    app.store.insert_grant(&stored).await.map_err(db_error)?;
    audit(
        &app,
        scope,
        &id,
        Some(number),
        "download.grant",
        "granted",
        None,
    )
    .await;
    Ok(crate::http::json(
        StatusCode::CREATED,
        &GrantView {
            grant: token,
            redeem_path: format!("/v1/documents/downloads/{download_id}"),
            expires_at: rfc3339(expires_at),
        },
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RedeemRequest {
    grant: String,
}

pub(crate) fn attachment(name: &str) -> HeaderValue {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    HeaderValue::from_str(&format!(
        "attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

pub(crate) async fn redeem(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let request: RedeemRequest = parse_json(&headers, &body)?;
    if request.grant.len() != 64 || !request.grant.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(not_found());
    }
    let hash = content::sha256_hex(request.grant.as_bytes());
    let download_id = parse_uuid(&id)?.to_string();
    let grant = app
        .store
        .grant(scope, &download_id, &hash)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    if grant.actor_id != scope.actor.to_string() {
        let entry = AuditRecord::new(
            scope,
            &grant.document_id,
            Some(grant.version),
            "download.redeem",
            "denied",
            Some("grant bound to another actor"),
        );
        let _ = app.store.audit(&entry).await;
        return Err(not_found());
    }
    // Only the bound actor learns that the grant expired.
    unexpired(&grant)?;
    let record = app
        .store
        .document(scope, &grant.document_id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    if let Err(response) = readable(&app, &headers, scope, &record).await {
        if response.status() == StatusCode::NOT_FOUND {
            audit(
                &app,
                scope,
                &record.id,
                Some(grant.version),
                "download.redeem",
                "denied",
                Some("reference authorization withdrawn"),
            )
            .await;
        }
        return Err(response);
    }
    let version = app
        .store
        .version(scope, &record.id, grant.version)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    let bytes = verified_bytes(&app, &version).await?;
    unexpired(&grant)?;
    let current = app
        .store
        .document(scope, &record.id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    if current.revision != record.revision {
        readable(&app, &headers, scope, &current).await?;
    }
    unexpired(&grant)?;
    audit(
        &app,
        scope,
        &record.id,
        Some(version.version),
        "download.redeem",
        "served",
        None,
    )
    .await;
    unexpired(&grant)?;
    let mut response = (StatusCode::OK, Body::from(bytes)).into_response();
    let map = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&version.media_type) {
        map.insert(header::CONTENT_TYPE, value);
    }
    map.insert(header::CONTENT_DISPOSITION, attachment(&version.file_name));
    map.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(value) = HeaderValue::from_str(&version.sha256) {
        map.insert("X-Document-Sha256", value);
    }
    Ok(no_store(response))
}

fn unexpired(grant: &GrantRecord) -> Reply<()> {
    if grant.expires_at <= DateTime::now() {
        return Err(problem(StatusCode::GONE, "The download grant expired"));
    }
    Ok(())
}

pub(crate) async fn verified_bytes(app: &App, version: &VersionRecord) -> Reply<Vec<u8>> {
    let bytes = app.storage.get(&version.storage_key).await.map_err(|_| {
        tracing::warn!("A released document object could not be read");
        problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "Document storage is unavailable",
        )
    })?;
    if bytes.len() as i64 != version.size_bytes || content::sha256_hex(&bytes) != version.sha256 {
        tracing::error!("A released document failed its integrity check");
        return Err(problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "The stored document failed its integrity check",
        ));
    }
    Ok(bytes)
}
