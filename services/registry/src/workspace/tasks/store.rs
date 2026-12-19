//! Who took which item over, and who is absent until when. Items themselves are never stored:
//! they are derived from the records on every read.
use crate::store::bounded;
use erp4us_identity::Scope;
use erp4us_record_file::task::TakenOver;
use futures_util::TryStreamExt;
use mongodb::{
    Collection, Database,
    bson::{Document, doc},
    options::{CollectionOptions, ReadConcern, WriteConcern},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug)]
pub(super) struct Unavailable;

fn unavailable(_: mongodb::error::Error) -> Unavailable {
    tracing::warn!(
        event = "workspace_task_store_unavailable",
        "Task store operation failed"
    );
    Unavailable
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TakeOverRecord {
    #[serde(rename = "_id")]
    key: Document,
    kind: String,
    record_kind: String,
    record_id: String,
    actor_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    at: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AbsenceRecord {
    #[serde(rename = "_id")]
    key: Document,
    /// Inclusive `YYYY-MM-DD`; `None`: until the person says they are back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    until: Option<String>,
    set_by: String,
    at: String,
}

/// An absence: until (inclusive `YYYY-MM-DD`, `None`: until back) and since when it was set.
pub(super) struct Absent {
    pub(super) until: Option<String>,
    pub(super) since: String,
}

/// A take-over as other owners read it (e.g. Sales for the board's assignee).
#[derive(Serialize)]
pub(super) struct Taken {
    pub(super) task: String,
    pub(super) kind: String,
    pub(super) record_kind: String,
    pub(super) record_id: String,
    pub(super) taken_over_by: TakenOver,
}

pub(in crate::workspace) struct Store {
    takeovers: Collection<TakeOverRecord>,
    absences: Collection<AbsenceRecord>,
}

fn company(scope: Scope) -> Document {
    doc! {
        "_id.tenantId": scope.tenant.to_string(),
        "_id.organizationId": scope.organization.to_string(),
    }
}

fn item_key(scope: Scope, item: &str) -> Document {
    doc! {
        "tenantId": scope.tenant.to_string(),
        "organizationId": scope.organization.to_string(),
        "item": item,
    }
}

fn person_key(scope: Scope, person: Uuid) -> Document {
    doc! {
        "tenantId": scope.tenant.to_string(),
        "organizationId": scope.organization.to_string(),
        "actorId": person.to_string(),
    }
}

impl Store {
    pub(in crate::workspace) fn new(database: &Database) -> Self {
        let options = || {
            CollectionOptions::builder()
                .read_concern(ReadConcern::majority())
                .write_concern(WriteConcern::majority())
                .build()
        };
        Self {
            takeovers: database.collection_with_options("workspace_task_takeovers_v1", options()),
            absences: database.collection_with_options("workspace_absences_v1", options()),
        }
    }

    /// Every take-over of the company, by item id.
    pub(super) async fn taken(&self, scope: Scope) -> Result<Vec<Taken>, Unavailable> {
        let cursor = bounded(self.takeovers.find(company(scope)).limit(10_000))
            .await
            .map_err(unavailable)?;
        let records: Vec<TakeOverRecord> =
            bounded(cursor.try_collect()).await.map_err(unavailable)?;
        Ok(records
            .into_iter()
            .filter_map(|record| {
                Some(Taken {
                    task: record.key.get_str("item").ok()?.to_owned(),
                    kind: record.kind,
                    record_kind: record.record_kind,
                    record_id: record.record_id,
                    taken_over_by: TakenOver {
                        id: record.actor_id,
                        name: record.name,
                        at: record.at,
                    },
                })
            })
            .collect())
    }

    pub(super) async fn take_over(
        &self,
        scope: Scope,
        item: &erp4us_record_file::task::WorkItem,
        taker: &TakenOver,
    ) -> Result<(), Unavailable> {
        let record = TakeOverRecord {
            key: item_key(scope, &item.id),
            kind: item.kind.clone(),
            record_kind: item.record.kind.clone(),
            record_id: item.record.id.to_string(),
            actor_id: taker.id.clone(),
            name: taker.name.clone(),
            at: taker.at.clone(),
        };
        bounded(
            self.takeovers
                .replace_one(doc! { "_id": item_key(scope, &item.id) }, &record)
                .upsert(true),
        )
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    pub(super) async fn release(&self, scope: Scope, item: &str) -> Result<(), Unavailable> {
        bounded(
            self.takeovers
                .delete_one(doc! { "_id": item_key(scope, item) }),
        )
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// Forget take-overs of these kinds whose items are no longer open (the step was done).
    pub(super) async fn forget_closed(
        &self,
        scope: Scope,
        kinds: &[&str],
        open: &[String],
    ) -> Result<(), Unavailable> {
        if kinds.is_empty() {
            return Ok(());
        }
        let mut filter = company(scope);
        filter.insert("kind", doc! { "$in": kinds });
        filter.insert("_id.item", doc! { "$nin": open });
        bounded(self.takeovers.delete_many(filter))
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Who is absent today (`today` is `YYYY-MM-DD`), with their end date and since when.
    pub(super) async fn absent(
        &self,
        scope: Scope,
        today: &str,
    ) -> Result<BTreeMap<Uuid, Absent>, Unavailable> {
        let cursor = bounded(self.absences.find(company(scope)).limit(10_000))
            .await
            .map_err(unavailable)?;
        let records: Vec<AbsenceRecord> =
            bounded(cursor.try_collect()).await.map_err(unavailable)?;
        Ok(records
            .into_iter()
            .filter(|record| record.until.as_deref().is_none_or(|until| until >= today))
            .filter_map(|record| {
                let person = record.key.get_str("actorId").ok()?.parse().ok()?;
                Some((
                    person,
                    Absent {
                        until: record.until,
                        since: record.at,
                    },
                ))
            })
            .collect())
    }

    /// Marks `person` absent until `until` (inclusive), or back when `absent` is false.
    pub(super) async fn set_absence(
        &self,
        scope: Scope,
        person: Uuid,
        absent: bool,
        until: Option<String>,
        at: String,
    ) -> Result<(), Unavailable> {
        let filter = doc! { "_id": person_key(scope, person) };
        if !absent {
            bounded(self.absences.delete_one(filter))
                .await
                .map_err(unavailable)?;
            return Ok(());
        }
        let record = AbsenceRecord {
            key: person_key(scope, person),
            until,
            set_by: scope.actor.to_string(),
            at,
        };
        bounded(self.absences.replace_one(filter, &record).upsert(true))
            .await
            .map_err(unavailable)?;
        Ok(())
    }
}
