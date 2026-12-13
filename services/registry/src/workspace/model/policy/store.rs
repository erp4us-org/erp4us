use super::{Failure, Selection};
use erp4us_identity::Scope;
use mongodb::{
    Collection, Database,
    bson::{DateTime, Document, doc},
    error::{Error, ErrorKind, WriteFailure},
    options::{
        Acknowledgment, CollectionOptions, ReadConcern, ReadPreference, SelectionCriteria,
        WriteConcern,
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(super) struct Store(Collection<Record>);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    #[serde(rename = "_id")]
    key: Document,
    #[serde(with = "uuid::serde::hyphenated")]
    pub(super) revision: Uuid,
    pub(super) generation: String,
    pub(super) selection: Selection,
    changed_by: String,
    changed_at: DateTime,
}

impl Record {
    pub(super) fn new(
        scope: Scope,
        revision: Uuid,
        generation: String,
        selection: Selection,
    ) -> Self {
        Self {
            key: key(scope),
            revision,
            generation,
            selection,
            changed_by: scope.actor.to_string(),
            changed_at: DateTime::now(),
        }
    }
}

fn key(scope: Scope) -> Document {
    doc! { "tenantId": scope.tenant.to_string(), "organizationId": scope.organization.to_string() }
}

fn unavailable(_: Error) -> Failure {
    tracing::warn!(
        event = "model_policy_store_unavailable",
        "Model policy operation failed"
    );
    Failure::Unavailable
}

impl Store {
    pub(super) fn new(database: &Database) -> Self {
        let collection = database.collection_with_options(
            "workspace_model_policy_v1",
            CollectionOptions::builder()
                .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
                // A request starting after an acknowledged disable must not
                // use an older majority snapshot from a former primary.
                .read_concern(ReadConcern::linearizable())
                .write_concern(
                    WriteConcern::builder()
                        .w(Acknowledgment::Majority)
                        .journal(true)
                        .w_timeout(crate::store::DB_LIMIT)
                        .build(),
                )
                .build(),
        );
        Self(collection)
    }

    pub(super) async fn read(&self, scope: Scope) -> Result<Option<Record>, Failure> {
        crate::store::bounded(
            self.0
                .find_one(doc! { "_id": key(scope) })
                .max_time(crate::store::DB_LIMIT),
        )
        .await
        .map_err(unavailable)
    }

    pub(super) async fn replace(
        &self,
        scope: Scope,
        expected: Option<Uuid>,
        record: &Record,
    ) -> Result<(), Failure> {
        if let Some(expected) = expected {
            let result = crate::store::bounded(self.0.replace_one(
                doc! { "_id": key(scope), "revision": expected.to_string() },
                record,
            ))
            .await
            .map_err(unavailable)?;
            if result.matched_count == 0 {
                return Err(Failure::Conflict);
            }
        } else {
            match crate::store::bounded(self.0.insert_one(record)).await {
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind.as_ref(),
                        ErrorKind::Write(WriteFailure::WriteError(error)) if error.code == 11000
                    ) =>
                {
                    return Err(Failure::Conflict);
                }
                Err(error) => return Err(unavailable(error)),
            }
        }
        tracing::info!(
            event = "workspace_model_policy_replaced",
            tenant = %scope.tenant,
            organization = %scope.organization,
            actor = %scope.actor,
            revision = %record.revision,
            enabled = record.selection.enabled,
            "Workspace model policy committed"
        );
        Ok(())
    }
}
