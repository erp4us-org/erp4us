use super::{Calculation, Command, Draft, Failure};
use crate::{
    Scope,
    drafts::Status,
    material_plan::canonical_id,
    terms_store::{DB_TIMEOUT, duplicate_key, majority_collection},
};
use mongodb::{
    Collection, Database, IndexModel,
    bson::{DateTime, Document, doc},
    options::IndexOptions,
};
use serde::{Deserialize, Serialize};
use std::io;
use uuid::Uuid;

const SCHEMA_VERSION: i32 = 1;

#[derive(Clone)]
pub(crate) struct Store(Collection<Record>);

#[derive(Deserialize, Serialize)]
struct Record {
    #[serde(with = "canonical_id")]
    tenant_id: Uuid,
    #[serde(with = "canonical_id")]
    organization_id: Uuid,
    #[serde(with = "canonical_id")]
    actor_id: Uuid,
    recorded_at: DateTime,
    schema_version: i32,
    draft: Draft,
}

impl Record {
    fn replay(self, actor_id: Uuid, command: &Command) -> Result<Draft, Failure> {
        let saved = &self.draft.calculation;
        if self.actor_id != actor_id
            || saved.terms != command.terms
            || (saved.pack_rule.rule_id, saved.pack_rule.revision)
                != (command.rule_id, command.rule_revision)
        {
            return Err(Failure::Conflict);
        }
        Ok(self.draft)
    }
}

fn key(scope: Scope, draft_id: Uuid) -> Document {
    doc! {
        "tenant_id": scope.tenant_id.to_string(),
        "organization_id": scope.organization_id.to_string(),
        "draft.draft_id": draft_id.to_string(),
    }
}

impl Store {
    pub(crate) async fn open(db: &Database) -> io::Result<Self> {
        let drafts = db.collection_with_options("supplier_quote_drafts", majority_collection());
        drafts
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "tenant_id": 1, "organization_id": 1, "draft.draft_id": 1 })
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .max_time(DB_TIMEOUT)
            .await
            .map_err(|_| {
                io::Error::other("Cannot initialize Procurement supplier quote indexes")
            })?;
        Ok(Self(drafts))
    }

    async fn read(&self, scope: Scope, draft_id: Uuid) -> Result<Option<Record>, Failure> {
        let record = self
            .0
            .find_one(key(scope, draft_id))
            .max_time(DB_TIMEOUT)
            .await
            .map_err(|_| Failure::Unavailable)?;
        if record
            .as_ref()
            .is_some_and(|row| row.schema_version != SCHEMA_VERSION)
        {
            return Err(Failure::Unavailable);
        }
        Ok(record)
    }

    pub(crate) async fn get(&self, scope: Scope, draft_id: Uuid) -> Result<Draft, Failure> {
        self.read(scope, draft_id)
            .await?
            .map(|row| row.draft)
            .ok_or(Failure::NotFound)
    }

    pub(crate) async fn replay(
        &self,
        scope: Scope,
        draft_id: Uuid,
        actor_id: Uuid,
        command: &Command,
    ) -> Result<Option<Draft>, Failure> {
        self.read(scope, draft_id)
            .await?
            .map(|row| row.replay(actor_id, command))
            .transpose()
    }

    pub(crate) async fn insert(
        &self,
        scope: Scope,
        draft_id: Uuid,
        actor_id: Uuid,
        calculation: Calculation,
    ) -> Result<Draft, InsertFailure> {
        let record = Record {
            tenant_id: scope.tenant_id,
            organization_id: scope.organization_id,
            actor_id,
            recorded_at: DateTime::now(),
            schema_version: SCHEMA_VERSION,
            draft: Draft {
                draft_id,
                status: Status::Draft,
                calculation,
            },
        };
        // This document is both the write and the replay receipt.
        match self.0.insert_one(&record).await {
            Ok(_) => Ok(record.draft),
            Err(error) if duplicate_key(&error) => Err(InsertFailure::Duplicate),
            Err(_) => Err(InsertFailure::Unavailable),
        }
    }
}

pub(crate) enum InsertFailure {
    Duplicate,
    Unavailable,
}
