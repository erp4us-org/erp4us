use super::model::Attribute;
use crate::{domain::Scope, store::Store};
use mongodb::{
    Collection, Database, IndexModel,
    bson::{DateTime, doc},
    error::Result,
    options::{Acknowledgment, CollectionOptions, IndexOptions, ReadConcern, WriteConcern},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

pub(super) const ATTRIBUTES: &str = "classification_attributes";
pub(super) const CLASSES: &str = "article_class_revisions";
pub(super) const ASSIGNMENTS: &str = "article_classification_revisions";
const DB_TIMEOUT: Duration = Duration::from_secs(2);
const SCHEMA_VERSION: i32 = 1;

#[derive(Serialize, Deserialize)]
pub(super) struct Record<T> {
    #[serde(with = "uuid::serde::hyphenated")]
    id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    tenant_id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    organization_id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    recorded_by: Uuid,
    recorded_at: DateTime,
    schema_version: i32,
    pub(super) revision: i32,
    pub(super) body: T,
}

impl<T> Record<T> {
    pub(super) fn new(scope: Scope, id: Uuid, revision: i32, body: T) -> Self {
        Self {
            id,
            tenant_id: scope.tenant,
            organization_id: scope.organization,
            recorded_by: scope.actor,
            recorded_at: DateTime::now(),
            schema_version: SCHEMA_VERSION,
            revision,
            body,
        }
    }

    fn supported(self) -> Result<Self> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(mongodb::error::Error::custom(
                "Unsupported classification schema",
            ));
        }
        Ok(self)
    }
}

pub(super) fn collection<T: Send + Sync>(database: &Database, name: &str) -> Collection<Record<T>> {
    database.collection_with_options(
        name,
        CollectionOptions::builder()
            .read_concern(ReadConcern::majority())
            .write_concern(
                WriteConcern::builder()
                    .w(Acknowledgment::Majority)
                    .w_timeout(DB_TIMEOUT)
                    .build(),
            )
            .build(),
    )
}

pub(crate) async fn ensure_indexes(database: &Database) -> Result<()> {
    for name in [ATTRIBUTES, CLASSES, ASSIGNMENTS] {
        collection::<Attribute>(database, name)
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "tenant_id": 1, "organization_id": 1, "id": 1, "revision": -1 })
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .max_time(DB_TIMEOUT)
            .await?;
    }
    Ok(())
}

pub(super) async fn read<T: DeserializeOwned + Send + Sync>(
    target: &Collection<Record<T>>,
    scope: Scope,
    id: Uuid,
    revision: Option<i32>,
) -> Result<Option<Record<T>>> {
    let mut selector = Store::scope_selector(scope);
    selector.insert("id", id.to_string());
    if let Some(revision) = revision {
        selector.insert("revision", revision);
    }
    target
        .find_one(selector)
        .sort(doc! { "revision": -1 })
        .max_time(DB_TIMEOUT)
        .await?
        .map(Record::supported)
        .transpose()
}

pub(super) async fn attributes(
    store: &Store,
    scope: Scope,
    ids: impl Iterator<Item = Uuid>,
) -> Result<BTreeMap<Uuid, Attribute>> {
    let ids: Vec<_> = ids.map(|id| id.to_string()).collect();
    let mut selector = Store::scope_selector(scope);
    selector.insert("id", doc! { "$in": ids });
    selector.insert("revision", 1);
    let mut cursor = collection::<Attribute>(store.database(), ATTRIBUTES)
        .find(selector)
        .max_time(DB_TIMEOUT)
        .await?;
    let mut definitions = BTreeMap::new();
    while cursor.advance().await? {
        let record = cursor.deserialize_current()?.supported()?;
        definitions.insert(record.id, record.body);
    }
    Ok(definitions)
}
