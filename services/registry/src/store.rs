use crate::lifecycle::{Approval, Phase, Transition, audit};
use erp4us_identity::Scope;
use mongodb::{
    Client, Collection, Database,
    bson::{Document, doc},
    error::{Error, ErrorKind, WriteFailure},
    options::{Acknowledgment, CollectionOptions, ReadConcern, ReturnDocument, WriteConcern},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

const DB_LIMIT: Duration = Duration::from_secs(5);

pub enum Failure {
    Missing,
    Conflict,
    Unavailable,
}

pub struct Store(Collection<Record>);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    #[serde(rename = "_id")]
    key: Document,
    pub publisher_id: String,
    pub bundle_sha256: String,
    #[serde(with = "uuid::serde::hyphenated")]
    pub revision: Uuid,
    pub phase: Phase,
    pub manifest: Value,
    changed_by: String,
}

fn key(scope: Scope) -> Document {
    doc! {
        "tenantId": scope.tenant.to_string(),
        "organizationId": scope.organization.to_string(),
    }
}

fn approved_record(scope: Scope, approval: &Approval) -> Document {
    doc! {
        "_id": key(scope),
        "publisherId": &approval.publisher_id,
        "bundleSha256": &approval.bundle_sha256,
    }
}

async fn bounded<T>(
    operation: impl IntoFuture<Output = mongodb::error::Result<T>>,
) -> Result<T, Error> {
    match tokio::time::timeout(DB_LIMIT, operation.into_future()).await {
        Ok(result) => result,
        Err(_) => Err(Error::custom("registry store timeout")),
    }
}

fn unavailable(_: Error) -> Failure {
    // Driver errors may contain connection or document details.
    tracing::warn!(
        event = "observer_store_unavailable",
        "Observer store operation failed"
    );
    Failure::Unavailable
}

impl Store {
    pub async fn connect(uri: &str) -> Result<(Self, Database), Failure> {
        let client = bounded(Client::with_uri_str(uri))
            .await
            .map_err(unavailable)?;
        let database = client.database("registry");
        let collection = database.collection_with_options(
            "article_observer_v1",
            CollectionOptions::builder()
                .read_concern(ReadConcern::majority())
                .write_concern(
                    WriteConcern::builder()
                        .w(Acknowledgment::Majority)
                        .w_timeout(DB_LIMIT)
                        .build(),
                )
                .build(),
        );
        Ok((Self(collection), database))
    }

    pub async fn get(&self, scope: Scope, approval: &Approval) -> Result<Record, Failure> {
        bounded(self.0.find_one(approved_record(scope, approval)))
            .await
            .map_err(unavailable)?
            .ok_or(Failure::Missing)
    }

    pub async fn register(
        &self,
        scope: Scope,
        approval: &Approval,
        manifest: Value,
    ) -> Result<(Record, bool), Failure> {
        let record = Record {
            key: key(scope),
            publisher_id: approval.publisher_id.clone(),
            bundle_sha256: approval.bundle_sha256.clone(),
            revision: Uuid::new_v4(),
            phase: Phase::Registered,
            manifest,
            changed_by: scope.actor.to_string(),
        };
        match bounded(self.0.insert_one(&record)).await {
            Ok(_) => {
                audit("absent", record.phase, record.revision, approval, scope);
                Ok((record, true))
            }
            Err(error)
                if matches!(
                    error.kind.as_ref(),
                    ErrorKind::Write(WriteFailure::WriteError(error)) if error.code == 11000
                ) =>
            {
                // Only return a duplicate if it belongs to the same approved
                // publisher and digest. Never replace registration provenance.
                match self.get(scope, approval).await {
                    Ok(existing) => Ok((existing, false)),
                    Err(Failure::Missing) => Err(Failure::Conflict),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(unavailable(error)),
        }
    }

    pub async fn transition(
        &self,
        scope: Scope,
        approval: &Approval,
        transition: Transition,
        expected: Uuid,
    ) -> Result<Record, Failure> {
        let current = self.get(scope, approval).await?;
        if current.revision != expected {
            return Err(Failure::Conflict);
        }
        let next = transition.next(current.phase).ok_or(Failure::Conflict)?;
        let revision = Uuid::new_v4();
        let mut filter = approved_record(scope, approval);
        filter.insert("revision", expected.to_string());
        let update = doc! { "$set": {
            "phase": next.label(),
            "revision": revision.to_string(),
            "changedBy": scope.actor.to_string(),
        } };
        let record = bounded(
            self.0
                .find_one_and_update(filter, update)
                .return_document(ReturnDocument::After),
        )
        .await
        .map_err(unavailable)?
        .ok_or(Failure::Conflict)?;
        audit(current.phase.label(), next, revision, approval, scope);
        Ok(record)
    }
}
