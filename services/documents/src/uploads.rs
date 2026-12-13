//! Staging, content transfer and finalization of document uploads.
//!
//! A version exists only after `finalize` re-reads the stored bytes, recomputes
//! their SHA-256 and validates the structure. The upload attempt owns one opaque
//! storage key; bytes are written once and never overwritten.
use crate::{
    content,
    http::{
        App, Fail, Reply, conflict, db_error, fail as problem, invalid, json, not_found,
        parse_json, parse_uuid, unavailable,
    },
    model::{
        ABANDONED, AuditRecord, CLEANED, CurrentVersion, DocumentRecord, DocumentView, Entity,
        Link, MAX_REFERENCES, NewDocument, REJECTED, RELEASED, STAGED, STORED, UploadRecord,
        VersionRecord, VersionView, WRITING, description, file_name, rfc3339, search_terms, title,
        valid_category_code,
    },
    owners::Verdict,
    storage::StorageError,
    store::{Release, is_duplicate},
};
use axum::{
    Extension,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
};
use erp4us_identity::Scope;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

const MAX_LIVE_UPLOADS: u64 = 20;
const CLAIM_SECONDS: u64 = 60;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NewDocumentRequest {
    title: String,
    description: Option<String>,
    category: Option<String>,
    references: Vec<Entity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StageRequest {
    command_id: String,
    document_id: Option<Uuid>,
    expected_version: Option<i64>,
    document: Option<NewDocumentRequest>,
    file_name: String,
    media_type: String,
    size_bytes: i64,
    sha256: String,
}

#[derive(Serialize)]
struct UploadView {
    upload_id: String,
    document_id: String,
    state: &'static str,
    expected_version: i64,
    file_name: String,
    media_type: String,
    size_bytes: i64,
    sha256: String,
    content_path: String,
    expires_at: String,
    version: Option<i64>,
    reason: Option<String>,
}

fn view(upload: &UploadRecord) -> UploadView {
    UploadView {
        upload_id: upload.id.clone(),
        document_id: upload.document_id.clone(),
        state: match upload.state.as_str() {
            STAGED | WRITING => "staged",
            STORED => "stored",
            RELEASED => "released",
            REJECTED => "rejected",
            _ => "expired",
        },
        expected_version: upload.expected_version,
        file_name: upload.file_name.clone(),
        media_type: upload.media_type.clone(),
        size_bytes: upload.size_bytes,
        sha256: upload.sha256.clone(),
        content_path: format!("/v1/documents/uploads/{}/content", upload.id),
        expires_at: rfc3339(upload.expires_at),
        version: upload.version,
        reason: upload.reason.clone(),
    }
}

fn valid_command_id(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn expired(upload: &UploadRecord) -> bool {
    upload.expires_at <= DateTime::now()
}

/// Maps a non-continuable upload state to its response.
fn terminal(upload: &UploadRecord) -> Option<Fail> {
    match upload.state.as_str() {
        REJECTED => Some(invalid("The upload was rejected and cannot be finalized")),
        ABANDONED | CLEANED => Some(problem(StatusCode::GONE, "The upload expired")),
        _ => None,
    }
}

pub(crate) async fn stage(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let request: StageRequest = parse_json(&headers, &body)?;
    if !valid_command_id(&request.command_id) {
        return Err(invalid("command_id must be 1-64 letters, digits, - or _"));
    }
    let media_type = request.media_type.trim().to_owned();
    if !content::MEDIA_TYPES.contains(&media_type.as_str()) {
        return Err(invalid("Unsupported media type"));
    }
    let name = file_name(&request.file_name).map_err(invalid)?;
    if request.size_bytes <= 0 {
        return Err(invalid("size_bytes must be positive"));
    }
    if request.size_bytes as u64 > app.config.max_bytes as u64 {
        return Err(problem(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The document exceeds the configured size limit",
        ));
    }
    if !content::is_sha256_hex(&request.sha256) {
        return Err(invalid(
            "sha256 must be 64 lowercase hexadecimal characters",
        ));
    }
    let (document_id, expected_version, new_document) = match (
        request.document_id,
        request.expected_version,
        request.document,
    ) {
        (None, None, Some(new)) => (Uuid::new_v4(), 0, Some(normalize(&app, scope, new).await?)),
        (Some(id), Some(version), None) if version >= 1 => (id, version, None),
        _ => {
            return Err(invalid(
                "Provide either document, or document_id with expected_version >= 1",
            ));
        }
    };
    let declaration = content::sha256_hex(
        serde_json::json!([
            // A new document gets a fresh id per attempt; a replay must still match.
            new_document
                .as_ref()
                .map_or(document_id.to_string(), |_| String::new()),
            expected_version,
            new_document,
            name,
            media_type,
            request.size_bytes,
            request.sha256,
        ])
        .to_string()
        .as_bytes(),
    );

    if let Some(existing) = app
        .store
        .upload_by_command(scope, &request.command_id)
        .await
        .map_err(db_error)?
    {
        return replay(&existing, &declaration);
    }
    if let Some(existing_id) = request.document_id {
        let record = app
            .store
            .document(scope, &existing_id.to_string())
            .await
            .map_err(db_error)?
            .ok_or_else(not_found)?;
        readable(&app, &headers, scope, &record).await?;
        if record.current_version != expected_version {
            return Err(conflict("The document has a newer version"));
        }
    } else if let Some(new) = &new_document {
        match app
            .owners
            .all_allowed(&headers, scope, &new.references)
            .await
        {
            Verdict::Allowed => {}
            Verdict::Hidden => return Err(not_found()),
            Verdict::Unavailable => return Err(unavailable()),
        }
    }
    if app.store.live_uploads(scope).await.map_err(db_error)? >= MAX_LIVE_UPLOADS {
        return Err(problem(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many uploads are in progress",
        ));
    }

    let id = Uuid::new_v4().to_string();
    let now = DateTime::now();
    let upload = UploadRecord {
        storage_key: format!("{}/{}/{id}", scope.tenant, scope.organization),
        id,
        tenant_id: scope.tenant.to_string(),
        organization_id: scope.organization.to_string(),
        actor_id: scope.actor.to_string(),
        command_id: request.command_id.clone(),
        declaration: declaration.clone(),
        document_id: document_id.to_string(),
        new_document,
        expected_version,
        file_name: name,
        media_type,
        size_bytes: request.size_bytes,
        sha256: request.sha256,
        state: STAGED.into(),
        claim_until: None,
        expires_at: DateTime::from_millis(
            now.timestamp_millis() + app.config.upload_ttl.as_millis() as i64,
        ),
        created_at: now,
        reason: None,
        version: None,
        released_at: None,
        first_delete_at: None,
    };
    match app.store.insert_upload(&upload).await {
        Ok(()) => {}
        Err(error) if is_duplicate(&error) => {
            let existing = app
                .store
                .upload_by_command(scope, &request.command_id)
                .await
                .map_err(db_error)?
                .ok_or_else(|| conflict("The command is being processed"))?;
            return replay(&existing, &declaration);
        }
        Err(error) => return Err(db_error(error)),
    }
    audit(
        &app,
        scope,
        &upload.document_id,
        None,
        "upload.stage",
        "accepted",
        None,
    )
    .await;
    Ok(json(StatusCode::CREATED, &view(&upload)))
}

fn replay(existing: &UploadRecord, declaration: &str) -> Reply {
    if existing.declaration == declaration {
        Ok(json(StatusCode::OK, &view(existing)))
    } else {
        Err(conflict(
            "The command_id was used with a different declaration",
        ))
    }
}

async fn normalize(app: &App, scope: Scope, new: NewDocumentRequest) -> Reply<NewDocument> {
    let title = title(&new.title).map_err(invalid)?;
    let description = match new.description.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(value) => Some(description(value).map_err(invalid)?),
    };
    let category = match new.category.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(code) => {
            if !valid_category_code(code) {
                return Err(invalid("Invalid category code"));
            }
            app.store
                .category(scope, code)
                .await
                .map_err(db_error)?
                .ok_or_else(|| invalid("Unknown category"))?;
            Some(code.to_owned())
        }
    };
    let mut references = new.references;
    if references.is_empty() || references.len() > MAX_REFERENCES {
        return Err(invalid("A document needs 1-10 references"));
    }
    for entity in &references {
        entity.validate().map_err(invalid)?;
        if !app.owners.knows(&entity.kind) {
            return Err(invalid("No owner is configured for this reference kind"));
        }
    }
    references.sort_by_key(Entity::key);
    if references.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("References must be distinct"));
    }
    Ok(NewDocument {
        title,
        description,
        category,
        references,
    })
}

/// A document is readable only while an owner still authorizes one of its links.
pub(crate) async fn readable(
    app: &App,
    headers: &HeaderMap,
    scope: Scope,
    record: &DocumentRecord,
) -> Reply<()> {
    let entities: Vec<Entity> = record.links.iter().filter_map(Link::entity).collect();
    match app.owners.any_allowed(headers, scope, &entities).await {
        Verdict::Allowed => Ok(()),
        Verdict::Hidden => Err(not_found()),
        Verdict::Unavailable => Err(unavailable()),
    }
}

pub(crate) async fn audit(
    app: &App,
    scope: Scope,
    document_id: &str,
    version: Option<i64>,
    action: &str,
    outcome: &str,
    reason: Option<&str>,
) {
    let record = AuditRecord::new(scope, document_id, version, action, outcome, reason);
    if app.store.audit(&record).await.is_err() {
        tracing::warn!("Audit entry could not be written");
    }
}

pub(crate) async fn status(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path(id): Path<String>,
) -> Reply {
    let id = parse_uuid(&id)?.to_string();
    let upload = app
        .store
        .upload(scope, &id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    Ok(json(StatusCode::OK, &view(&upload)))
}

pub(crate) async fn content(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let id = parse_uuid(&id)?.to_string();
    let upload = app
        .store
        .upload(scope, &id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    match upload.state.as_str() {
        STORED | RELEASED => return Ok(json(StatusCode::OK, &view(&upload))),
        _ => {}
    }
    if let Some(response) = terminal(&upload) {
        return Err(response);
    }
    if expired(&upload) {
        return Err(problem(StatusCode::GONE, "The upload expired"));
    }
    let declared = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or_default().trim());
    if declared != Some(upload.media_type.as_str()) {
        return Err(invalid("Content-Type must equal the declared media type"));
    }
    if body.len() as i64 != upload.size_bytes {
        return Err(invalid("The content size differs from the declaration"));
    }
    if content::sha256_hex(&body) != upload.sha256 {
        return Err(invalid("The content checksum differs from the declaration"));
    }
    content::validate(&upload.media_type, &body).map_err(invalid)?;

    let claim_until = DateTime::from_millis(
        DateTime::now().timestamp_millis() + Duration::from_secs(CLAIM_SECONDS).as_millis() as i64,
    );
    if !app
        .store
        .claim_for_write(scope, &id, claim_until)
        .await
        .map_err(db_error)?
    {
        return Err(conflict("The upload is being written or is no longer open"));
    }
    match app
        .storage
        .put_new(&upload.storage_key, &upload.media_type, body.to_vec())
        .await
    {
        // An existing object under this attempt's key holds the same validated bytes.
        Ok(()) | Err(StorageError::Exists) => {}
        Err(_) => {
            let _ = app.store.set_upload_state(&id, WRITING, STAGED, None).await;
            return Err(unavailable_storage());
        }
    }
    if !app
        .store
        .set_upload_state(&id, WRITING, STORED, None)
        .await
        .map_err(db_error)?
    {
        return Err(conflict("The upload is no longer open"));
    }
    let upload = app
        .store
        .upload(scope, &id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    audit(
        &app,
        scope,
        &upload.document_id,
        None,
        "upload.content",
        "stored",
        None,
    )
    .await;
    Ok(json(StatusCode::OK, &view(&upload)))
}

fn unavailable_storage() -> Fail {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "Document storage is unavailable; retry the same request",
    )
}

#[derive(Serialize)]
struct Finalized {
    document: DocumentView,
    version: VersionView,
}

async fn finalized(app: &App, scope: Scope, upload: &UploadRecord, status: StatusCode) -> Reply {
    let document = app
        .store
        .document(scope, &upload.document_id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    let version = app
        .store
        .version(scope, &upload.document_id, upload.version.unwrap_or(0))
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    Ok(json(
        status,
        &Finalized {
            document: DocumentView::from(&document),
            version: VersionView::from(&version),
        },
    ))
}

/// Replays authorize like a read: a released result is shown only while an owner
/// still authorizes one of the document's references.
async fn replay_released(
    app: &App,
    headers: &HeaderMap,
    scope: Scope,
    upload: &UploadRecord,
) -> Reply {
    let document = app
        .store
        .document(scope, &upload.document_id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    readable(app, headers, scope, &document).await?;
    finalized(app, scope, upload, StatusCode::OK).await
}

pub(crate) async fn finalize(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply {
    let id = parse_uuid(&id)?.to_string();
    let upload = app
        .store
        .upload(scope, &id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    match upload.state.as_str() {
        RELEASED => return replay_released(&app, &headers, scope, &upload).await,
        STAGED | WRITING => return Err(conflict("The content has not been uploaded")),
        _ => {}
    }
    if let Some(response) = terminal(&upload) {
        return Err(response);
    }
    if expired(&upload) {
        return Err(problem(StatusCode::GONE, "The upload expired"));
    }

    let existing = match &upload.new_document {
        Some(new) => {
            match app
                .owners
                .all_allowed(&headers, scope, &new.references)
                .await
            {
                Verdict::Allowed => None,
                Verdict::Hidden => return Err(not_found()),
                Verdict::Unavailable => return Err(unavailable()),
            }
        }
        None => {
            let record = app
                .store
                .document(scope, &upload.document_id)
                .await
                .map_err(db_error)?
                .ok_or_else(not_found)?;
            readable(&app, &headers, scope, &record).await?;
            if record.current_version != upload.expected_version {
                return stale(&app, scope, &upload).await;
            }
            Some(record)
        }
    };

    let bytes = match app.storage.get(&upload.storage_key).await {
        Ok(bytes) => bytes,
        Err(StorageError::NotFound) => {
            return reject(&app, scope, &upload, "The stored content is missing").await;
        }
        Err(_) => return Err(unavailable_storage()),
    };
    if bytes.len() as i64 != upload.size_bytes
        || content::sha256_hex(&bytes) != upload.sha256
        || content::validate(&upload.media_type, &bytes).is_err()
    {
        return reject(
            &app,
            scope,
            &upload,
            "The stored content failed verification",
        )
        .await;
    }

    let now = DateTime::now();
    let version_number = upload.expected_version + 1;
    let version = VersionRecord {
        id: format!("{}:{version_number}", upload.document_id),
        tenant_id: upload.tenant_id.clone(),
        organization_id: upload.organization_id.clone(),
        document_id: upload.document_id.clone(),
        version: version_number,
        file_name: upload.file_name.clone(),
        media_type: upload.media_type.clone(),
        size_bytes: upload.size_bytes,
        sha256: upload.sha256.clone(),
        storage_key: upload.storage_key.clone(),
        upload_id: upload.id.clone(),
        released_at: now,
        released_by: scope.actor.to_string(),
    };
    let current = CurrentVersion {
        file_name: upload.file_name.clone(),
        media_type: upload.media_type.clone(),
        size_bytes: upload.size_bytes,
    };
    let new_record = upload.new_document.as_ref().map(|new| DocumentRecord {
        id: upload.document_id.clone(),
        tenant_id: upload.tenant_id.clone(),
        organization_id: upload.organization_id.clone(),
        title_key: new.title.to_lowercase(),
        search_terms: search_terms(&new.title, &upload.file_name),
        title: new.title.clone(),
        description: new.description.clone(),
        category: new.category.clone(),
        revision: 1,
        current_version: version_number,
        current,
        link_keys: new.references.iter().map(Entity::key).collect(),
        links: new
            .references
            .iter()
            .map(|entity| Link {
                kind: entity.kind.clone(),
                id: entity.id.to_string(),
                linked_at: now,
                linked_by: scope.actor.to_string(),
            })
            .collect(),
        created_at: now,
        created_by: scope.actor.to_string(),
        updated_at: now,
        updated_by: scope.actor.to_string(),
    });
    let entry = AuditRecord::new(
        scope,
        &upload.document_id,
        Some(version_number),
        "version.release",
        "released",
        None,
    );
    // A new version also refreshes the searchable file name for the directory.
    let terms = existing
        .as_ref()
        .map(|record| search_terms(&record.title, &upload.file_name));
    let outcome = app
        .store
        .release(scope, &upload, new_record.as_ref(), terms, &version, &entry)
        .await
        .map_err(db_error)?;
    match outcome {
        Release::Released(number) => {
            let mut released = upload.clone();
            released.version = Some(number);
            finalized(&app, scope, &released, StatusCode::CREATED).await
        }
        Release::NotStored => {
            let current = app
                .store
                .upload(scope, &id)
                .await
                .map_err(db_error)?
                .ok_or_else(not_found)?;
            if current.state == RELEASED {
                return replay_released(&app, &headers, scope, &current).await;
            }
            Err(terminal(&current).unwrap_or_else(|| conflict("The upload is no longer open")))
        }
        Release::Stale => stale(&app, scope, &upload).await,
    }
}

async fn reject(app: &App, scope: Scope, upload: &UploadRecord, reason: &'static str) -> Reply {
    let _ = app.store.reject_stored(&upload.id, reason).await;
    audit(
        app,
        scope,
        &upload.document_id,
        None,
        "upload.finalize",
        "rejected",
        Some(reason),
    )
    .await;
    Err(invalid(reason))
}

async fn stale(app: &App, scope: Scope, upload: &UploadRecord) -> Reply {
    let reason = "The document changed after this upload was staged";
    let _ = app.store.reject_stored(&upload.id, reason).await;
    audit(
        app,
        scope,
        &upload.document_id,
        None,
        "upload.finalize",
        "stale",
        Some(reason),
    )
    .await;
    Err(conflict(reason))
}
