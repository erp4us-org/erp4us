//! MongoDB persistence for the Documents service (database `documents`).
//!
//! Every query carries tenant and organization from the verified credential.
//! Versions have no update path; uploads and documents change only through
//! conditional updates so concurrent requests cannot both win.
use crate::model::{
    ABANDONED, AuditRecord, CLEANED, CategoryRecord, DocumentRecord, GrantRecord, Link,
    MAX_CATEGORIES, REJECTED, RELEASED, STAGED, STORED, UploadRecord, VersionRecord, WRITING,
    scoped,
};
use erp4us_identity::Scope;
use mongodb::{
    Client, Collection, Database, IndexModel,
    bson::{DateTime, Document, doc},
    error::{Error, ErrorKind, WriteFailure},
    options::{ClientOptions, IndexOptions, ReturnDocument},
};
use std::time::Duration;

const TRANSACTION_ATTEMPTS: usize = 3;

#[derive(Clone)]
pub(crate) struct Store {
    database: Database,
    documents: Collection<DocumentRecord>,
    versions: Collection<VersionRecord>,
    uploads: Collection<UploadRecord>,
    categories: Collection<CategoryRecord>,
    grants: Collection<GrantRecord>,
    audit: Collection<AuditRecord>,
}

pub(crate) fn is_duplicate(error: &Error) -> bool {
    matches!(error.kind.as_ref(), ErrorKind::Write(WriteFailure::WriteError(e)) if e.code == 11000)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Release {
    Released(i64),
    /// The upload is no longer `stored` and unexpired for this actor.
    NotStored,
    /// The document moved past the version this upload was staged against.
    Stale,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Mutation {
    Done,
    /// No document matched; the caller classifies why with a read.
    NoMatch,
}

fn index(keys: Document, unique: bool, name: &str) -> IndexModel {
    IndexModel::builder()
        .keys(keys)
        .options(
            IndexOptions::builder()
                .unique(unique)
                .name(name.to_owned())
                .build(),
        )
        .build()
}

impl Store {
    pub(crate) async fn open(uri: &str) -> mongodb::error::Result<Self> {
        let mut options = ClientOptions::parse(uri).await?;
        options.server_selection_timeout = Some(Duration::from_secs(5));
        let database = Client::with_options(options)?.database("documents");
        let store = Self {
            documents: database.collection("documents"),
            versions: database.collection("document_versions"),
            uploads: database.collection("document_uploads"),
            categories: database.collection("document_categories"),
            grants: database.collection("download_grants"),
            audit: database.collection("document_audit"),
            database,
        };
        store.ensure_indexes().await?;
        Ok(store)
    }

    async fn ensure_indexes(&self) -> mongodb::error::Result<()> {
        let scope = |extra: Document| {
            let mut keys = doc! { "tenant_id": 1, "organization_id": 1 };
            keys.extend(extra);
            keys
        };
        self.documents
            .create_indexes([
                index(
                    scope(doc! { "updated_at": -1, "_id": -1 }),
                    false,
                    "documents_updated_v1",
                ),
                index(
                    scope(doc! { "created_at": -1, "_id": -1 }),
                    false,
                    "documents_created_v1",
                ),
                index(
                    scope(doc! { "title_key": 1, "_id": 1 }),
                    false,
                    "documents_title_v1",
                ),
                index(
                    scope(doc! { "search_terms": 1 }),
                    false,
                    "documents_terms_v1",
                ),
                index(
                    scope(doc! { "link_keys": 1, "updated_at": -1 }),
                    false,
                    "documents_links_v1",
                ),
                index(
                    scope(doc! { "category": 1, "updated_at": -1 }),
                    false,
                    "documents_category_v1",
                ),
            ])
            .await?;
        self.versions
            .create_index(index(
                scope(doc! { "document_id": 1, "version": 1 }),
                true,
                "versions_document_version_v1",
            ))
            .await?;
        self.uploads
            .create_indexes([
                index(
                    scope(doc! { "actor_id": 1, "command_id": 1 }),
                    true,
                    "uploads_command_v1",
                ),
                index(
                    doc! { "state": 1, "expires_at": 1 },
                    false,
                    "uploads_sweep_v1",
                ),
            ])
            .await?;
        self.categories
            .create_index(index(scope(doc! { "code": 1 }), true, "categories_code_v1"))
            .await?;
        self.audit
            .create_index(index(
                scope(doc! { "document_id": 1, "at": -1, "_id": -1 }),
                false,
                "audit_document_v1",
            ))
            .await?;
        self.grants
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "purge_at": 1 })
                    .options(
                        IndexOptions::builder()
                            .expire_after(Duration::ZERO)
                            .name("grants_purge_v1".to_owned())
                            .build(),
                    )
                    .build(),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn ping(&self) -> mongodb::error::Result<()> {
        self.database
            .run_command(doc! { "ping": 1 })
            .await
            .map(drop)
    }

    pub(crate) async fn audit(&self, record: &AuditRecord) -> mongodb::error::Result<()> {
        self.audit.insert_one(record).await.map(drop)
    }

    // --- uploads -----------------------------------------------------

    pub(crate) async fn insert_upload(&self, upload: &UploadRecord) -> mongodb::error::Result<()> {
        self.uploads.insert_one(upload).await.map(drop)
    }

    pub(crate) async fn upload_by_command(
        &self,
        scope: Scope,
        command_id: &str,
    ) -> mongodb::error::Result<Option<UploadRecord>> {
        let mut filter = scoped(scope);
        filter.insert("actor_id", scope.actor.to_string());
        filter.insert("command_id", command_id);
        self.uploads.find_one(filter).await
    }

    pub(crate) async fn upload(
        &self,
        scope: Scope,
        id: &str,
    ) -> mongodb::error::Result<Option<UploadRecord>> {
        let mut filter = scoped(scope);
        filter.insert("_id", id);
        filter.insert("actor_id", scope.actor.to_string());
        self.uploads.find_one(filter).await
    }

    pub(crate) async fn live_uploads(&self, scope: Scope) -> mongodb::error::Result<u64> {
        let mut filter = scoped(scope);
        filter.insert("actor_id", scope.actor.to_string());
        filter.insert("state", doc! { "$in": [STAGED, WRITING, STORED] });
        filter.insert("expires_at", doc! { "$gt": DateTime::now() });
        self.uploads.count_documents(filter).await
    }

    /// Takes the single write claim for an upload. A claim that was never
    /// completed becomes available again after `claim_until`.
    pub(crate) async fn claim_for_write(
        &self,
        scope: Scope,
        id: &str,
        claim_until: DateTime,
    ) -> mongodb::error::Result<bool> {
        let now = DateTime::now();
        let mut filter = scoped(scope);
        filter.insert("_id", id);
        filter.insert("actor_id", scope.actor.to_string());
        filter.insert("expires_at", doc! { "$gt": now });
        filter.insert(
            "$or",
            vec![
                doc! { "state": STAGED },
                doc! { "state": WRITING, "claim_until": { "$lt": now } },
            ],
        );
        Ok(self
            .uploads
            .update_one(
                filter,
                doc! { "$set": { "state": WRITING, "claim_until": claim_until } },
            )
            .await?
            .matched_count
            == 1)
    }

    pub(crate) async fn set_upload_state(
        &self,
        id: &str,
        from: &str,
        to: &str,
        reason: Option<&str>,
    ) -> mongodb::error::Result<bool> {
        let mut set = doc! { "state": to, "claim_until": mongodb::bson::Bson::Null };
        if let Some(reason) = reason {
            set.insert("reason", reason);
        }
        Ok(self
            .uploads
            .update_one(doc! { "_id": id, "state": from }, doc! { "$set": set })
            .await?
            .matched_count
            == 1)
    }

    /// A stored upload that failed verification is rejected exactly once.
    pub(crate) async fn reject_stored(
        &self,
        id: &str,
        reason: &str,
    ) -> mongodb::error::Result<bool> {
        self.set_upload_state(id, STORED, REJECTED, Some(reason))
            .await
    }

    // --- finalization --------------------------------------------------

    /// Releases a stored upload as an immutable version, atomically with the
    /// document change and its audit entry.
    pub(crate) async fn release(
        &self,
        scope: Scope,
        upload: &UploadRecord,
        document: Option<&DocumentRecord>,
        terms: Option<Vec<String>>,
        version: &VersionRecord,
        audit: &AuditRecord,
    ) -> mongodb::error::Result<Release> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .try_release(scope, upload, document, terms.clone(), version, audit)
                .await
            {
                Err(error)
                    if attempt < TRANSACTION_ATTEMPTS
                        && error.contains_label("TransientTransactionError") => {}
                other => return other,
            }
        }
    }

    async fn try_release(
        &self,
        scope: Scope,
        upload: &UploadRecord,
        document: Option<&DocumentRecord>,
        terms: Option<Vec<String>>,
        version: &VersionRecord,
        audit: &AuditRecord,
    ) -> mongodb::error::Result<Release> {
        let now = DateTime::now();
        let mut session = self.database.client().start_session().await?;
        session.start_transaction().await?;
        let result = async {
            let mut filter = scoped(scope);
            filter.insert("_id", &upload.id);
            filter.insert("actor_id", scope.actor.to_string());
            filter.insert("state", STORED);
            filter.insert("expires_at", doc! { "$gt": now });
            let released = self
                .uploads
                .update_one(
                    filter,
                    doc! { "$set": {
                        "state": RELEASED,
                        "version": version.version,
                        "released_at": now,
                    } },
                )
                .session(&mut session)
                .await?;
            if released.matched_count != 1 {
                return Ok(Release::NotStored);
            }
            match document {
                Some(new) => {
                    self.documents.insert_one(new).session(&mut session).await?;
                }
                None => {
                    let mut filter = scoped(scope);
                    filter.insert("_id", &upload.document_id);
                    filter.insert("current_version", upload.expected_version);
                    let updated = self
                        .documents
                        .update_one(
                            filter,
                            doc! {
                                "$set": {
                                    "current_version": version.version,
                                    "current": {
                                        "file_name": &version.file_name,
                                        "media_type": &version.media_type,
                                        "size_bytes": version.size_bytes,
                                    },
                                    "updated_at": now,
                                    "updated_by": scope.actor.to_string(),
                                    "search_terms": terms.clone().unwrap_or_default(),
                                },
                                "$inc": { "revision": 1 },
                            },
                        )
                        .session(&mut session)
                        .await?;
                    if updated.matched_count != 1 {
                        return Ok(Release::Stale);
                    }
                }
            }
            self.versions
                .insert_one(version)
                .session(&mut session)
                .await?;
            self.audit.insert_one(audit).session(&mut session).await?;
            Ok(Release::Released(version.version))
        }
        .await;
        match result {
            Ok(Release::Released(version)) => {
                session.commit_transaction().await?;
                Ok(Release::Released(version))
            }
            Ok(other) => {
                let _ = session.abort_transaction().await;
                Ok(other)
            }
            Err(error) => {
                let _ = session.abort_transaction().await;
                Err(error)
            }
        }
    }

    // --- documents -----------------------------------------------------

    pub(crate) async fn document(
        &self,
        scope: Scope,
        id: &str,
    ) -> mongodb::error::Result<Option<DocumentRecord>> {
        let mut filter = scoped(scope);
        filter.insert("_id", id);
        self.documents.find_one(filter).await
    }

    pub(crate) async fn list_documents(
        &self,
        filter: Document,
        sort: Document,
        limit: i64,
    ) -> mongodb::error::Result<Vec<DocumentRecord>> {
        let mut cursor = self
            .documents
            .find(filter)
            .sort(sort)
            .limit(limit)
            .max_time(Duration::from_secs(5))
            .await?;
        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(cursor.deserialize_current()?);
        }
        Ok(items)
    }

    /// Conditional document change used by metadata and link edits.
    pub(crate) async fn update_document(
        &self,
        scope: Scope,
        id: &str,
        expected_revision: i64,
        extra_filter: Document,
        update: Document,
        audit: &AuditRecord,
    ) -> mongodb::error::Result<Mutation> {
        let mut filter = scoped(scope);
        filter.insert("_id", id);
        filter.insert("revision", expected_revision);
        filter.extend(extra_filter);
        let mut update = update;
        update.insert("$inc", doc! { "revision": 1 });
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut session = self.database.client().start_session().await?;
            session.start_transaction().await?;
            let result: mongodb::error::Result<Mutation> = async {
                let updated = self
                    .documents
                    .update_one(filter.clone(), update.clone())
                    .session(&mut session)
                    .await?;
                if updated.matched_count != 1 {
                    return Ok(Mutation::NoMatch);
                }
                self.audit.insert_one(audit).session(&mut session).await?;
                Ok(Mutation::Done)
            }
            .await;
            match result {
                Ok(Mutation::Done) => match session.commit_transaction().await {
                    Err(error)
                        if attempt < TRANSACTION_ATTEMPTS
                            && error.contains_label("TransientTransactionError") => {}
                    other => return other.map(|()| Mutation::Done),
                },
                Ok(other) => {
                    let _ = session.abort_transaction().await;
                    return Ok(other);
                }
                Err(error) => {
                    let _ = session.abort_transaction().await;
                    if attempt < TRANSACTION_ATTEMPTS
                        && error.contains_label("TransientTransactionError")
                    {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    pub(crate) async fn version(
        &self,
        scope: Scope,
        document_id: &str,
        version: i64,
    ) -> mongodb::error::Result<Option<VersionRecord>> {
        let mut filter = scoped(scope);
        filter.insert("document_id", document_id);
        filter.insert("version", version);
        self.versions.find_one(filter).await
    }

    pub(crate) async fn versions(
        &self,
        scope: Scope,
        document_id: &str,
    ) -> mongodb::error::Result<Vec<VersionRecord>> {
        let mut filter = scoped(scope);
        filter.insert("document_id", document_id);
        let mut cursor = self
            .versions
            .find(filter)
            .sort(doc! { "version": 1 })
            .limit(1000)
            .await?;
        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(cursor.deserialize_current()?);
        }
        Ok(items)
    }

    pub(crate) async fn audit_page(
        &self,
        filter: Document,
        limit: i64,
    ) -> mongodb::error::Result<Vec<AuditRecord>> {
        let mut cursor = self
            .audit
            .find(filter)
            .sort(doc! { "at": -1, "_id": -1 })
            .limit(limit)
            .await?;
        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(cursor.deserialize_current()?);
        }
        Ok(items)
    }

    // --- categories ----------------------------------------------------

    pub(crate) async fn category(
        &self,
        scope: Scope,
        code: &str,
    ) -> mongodb::error::Result<Option<CategoryRecord>> {
        let mut filter = scoped(scope);
        filter.insert("code", code);
        self.categories.find_one(filter).await
    }

    pub(crate) async fn categories(
        &self,
        scope: Scope,
    ) -> mongodb::error::Result<Vec<CategoryRecord>> {
        let mut cursor = self
            .categories
            .find(scoped(scope))
            .sort(doc! { "code": 1 })
            .limit(MAX_CATEGORIES)
            .await?;
        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(cursor.deserialize_current()?);
        }
        Ok(items)
    }

    pub(crate) async fn insert_category(
        &self,
        record: &CategoryRecord,
    ) -> mongodb::error::Result<()> {
        self.categories.insert_one(record).await.map(drop)
    }

    pub(crate) async fn count_categories(&self, scope: Scope) -> mongodb::error::Result<u64> {
        self.categories.count_documents(scoped(scope)).await
    }

    // --- download grants -----------------------------------------------

    pub(crate) async fn insert_grant(&self, grant: &GrantRecord) -> mongodb::error::Result<()> {
        self.grants.insert_one(grant).await.map(drop)
    }

    pub(crate) async fn grant(&self, hash: &str) -> mongodb::error::Result<Option<GrantRecord>> {
        self.grants.find_one(doc! { "_id": hash }).await
    }

    // --- sweeper ---------------------------------------------------------

    /// Unreleased uploads past expiry whose write claim (if any) has ended.
    pub(crate) async fn abandon_expired(
        &self,
        limit: i64,
    ) -> mongodb::error::Result<Vec<UploadRecord>> {
        let now = DateTime::now();
        let filter = doc! {
            "expires_at": { "$lt": now },
            "$or": [
                { "state": { "$in": [STAGED, STORED, REJECTED] } },
                { "state": WRITING, "claim_until": { "$lt": now } },
            ],
        };
        let mut cursor = self.uploads.find(filter).limit(limit).await?;
        let mut candidates = Vec::new();
        while cursor.advance().await? {
            candidates.push(cursor.deserialize_current()?);
        }
        let mut abandoned = Vec::new();
        for upload in candidates {
            // The condition repeats the guard: a concurrent finalize may have won.
            let won = self
                .uploads
                .find_one_and_update(
                    doc! {
                        "_id": &upload.id,
                        "expires_at": { "$lt": now },
                        "$or": [
                            { "state": { "$in": [STAGED, STORED, REJECTED] } },
                            { "state": WRITING, "claim_until": { "$lt": now } },
                        ],
                    },
                    doc! { "$set": { "state": ABANDONED, "claim_until": mongodb::bson::Bson::Null } },
                )
                .return_document(ReturnDocument::After)
                .await?;
            if let Some(upload) = won {
                abandoned.push(upload);
            }
        }
        Ok(abandoned)
    }

    pub(crate) async fn abandoned_pending_first(
        &self,
        limit: i64,
    ) -> mongodb::error::Result<Vec<UploadRecord>> {
        self.uploads_where(
            doc! { "state": ABANDONED, "first_delete_at": mongodb::bson::Bson::Null },
            limit,
        )
        .await
    }

    pub(crate) async fn abandoned_pending_second(
        &self,
        before: DateTime,
        limit: i64,
    ) -> mongodb::error::Result<Vec<UploadRecord>> {
        self.uploads_where(
            doc! { "state": ABANDONED, "first_delete_at": { "$lt": before } },
            limit,
        )
        .await
    }

    async fn uploads_where(
        &self,
        filter: Document,
        limit: i64,
    ) -> mongodb::error::Result<Vec<UploadRecord>> {
        let mut cursor = self.uploads.find(filter).limit(limit).await?;
        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(cursor.deserialize_current()?);
        }
        Ok(items)
    }

    pub(crate) async fn mark_first_delete(&self, id: &str) -> mongodb::error::Result<()> {
        self.uploads
            .update_one(
                doc! { "_id": id, "state": ABANDONED },
                doc! { "$set": { "first_delete_at": DateTime::now() } },
            )
            .await
            .map(drop)
    }

    pub(crate) async fn mark_cleaned(&self, id: &str) -> mongodb::error::Result<()> {
        self.uploads
            .update_one(
                doc! { "_id": id, "state": ABANDONED },
                doc! { "$set": { "state": CLEANED } },
            )
            .await
            .map(drop)
    }
}

pub(crate) fn link_update(link: &Link) -> Document {
    doc! {
        "$push": {
            "links": mongodb::bson::to_bson(link).unwrap_or(mongodb::bson::Bson::Null),
            "link_keys": format!("{}:{}", link.kind, link.id),
        }
    }
}
