//! Test-only Manufacturing persistence proof. The application calls this only
//! after verifying current Manufacturing grants and the explicit command.

use super::{
    Instruction, Intent, Item, MAX_INPUTS, MAX_PIECES, Observation, ReadinessFailure, Reject,
    Release, RunKey, instruct, recover,
};
use erp4us_identity::Scope;
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{Bson, DateTime, Document, doc},
    options::{Acknowledgment, CollectionOptions, IndexOptions, WriteConcern},
};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::timeout;
use uuid::Uuid;

const RELEASES: &str = "production_run_releases";
pub(super) const READ_LIMIT: Duration = Duration::from_secs(5);
const SCHEMA: i32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Rejected(Reject),
    Readiness(ReadinessFailure),
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Saved {
    pub(super) release: Release,
    pub(super) released_at: DateTime,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Created(Saved),
    Replay(Saved),
}

fn scope_key(run: &RunKey) -> Document {
    doc! {"tenantId": run.tenant.to_string(), "organizationId": run.organization.to_string()}
}

pub(super) fn run_key(run: &RunKey) -> Document {
    let mut key = scope_key(run);
    key.extend(doc! {
        "orderId": run.order.to_string(), "lineId": run.line.to_string(),
        "sku": &run.assembly.sku, "revision": &run.assembly.revision,
    });
    key
}

pub(super) fn command_key(run: &RunKey, command: Uuid) -> Document {
    let mut key = scope_key(run);
    key.insert("commandId", command.to_string());
    key
}

pub(super) fn command_selector(run: &RunKey, command: Uuid) -> Document {
    doc! {
        "commandKey.tenantId": run.tenant.to_string(),
        "commandKey.organizationId": run.organization.to_string(),
        "commandKey.commandId": command.to_string(),
    }
}

pub(super) fn input_documents(inputs: &BTreeMap<Item, i32>) -> Vec<Document> {
    inputs
        .iter()
        .map(|(item, pieces)| {
            doc! {
                "sku": &item.sku, "revision": &item.revision, "pieces": *pieces,
            }
        })
        .collect()
}

fn record(saved: &Saved) -> Document {
    let release = &saved.release;
    let intent = &release.intent;
    doc! {
        "_id": run_key(&intent.run), "schemaVersion": SCHEMA,
        "commandKey": command_key(&intent.run, intent.command),
        "actorId": intent.actor.to_string(), "planId": intent.expected_plan.to_string(),
        "runId": release.id.to_string(), "releasedAt": saved.released_at,
        "outputPieces": release.instruction.output_pieces, "inputs": input_documents(&release.instruction.inputs),
    }
}

pub(super) fn id(row: &Document, key: &str) -> Option<Uuid> {
    let raw = row.get_str(key).ok()?;
    Uuid::try_parse(raw)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == raw)
}

pub(super) fn item(row: &Document) -> Option<Item> {
    let item = Item {
        sku: row.get_str("sku").ok()?.into(),
        revision: match row.get("revision")? {
            Bson::Null => None,
            Bson::String(revision) => Some(revision.clone()),
            _ => return None,
        },
    };
    item.valid().then_some(item)
}

pub(super) fn pieces(row: &Document, key: &str) -> Option<i32> {
    row.get_i32(key)
        .ok()
        .filter(|value| (1..=MAX_PIECES).contains(value))
}

pub(super) fn read_inputs(row: &Document) -> Option<Vec<(Item, i32)>> {
    let source = row.get_array("inputs").ok()?;
    if !(1..=MAX_INPUTS).contains(&source.len()) {
        return None;
    }
    source
        .iter()
        .map(|entry| {
            let entry = entry.as_document()?;
            Some((item(entry)?, pieces(entry, "pieces")?))
        })
        .collect()
}

fn read(row: &Document) -> Option<Saved> {
    if row.get_i32("schemaVersion") != Ok(SCHEMA) {
        return None;
    }
    let run = row.get_document("_id").ok()?;
    let command = row.get_document("commandKey").ok()?;
    let intent = Intent::new(
        Scope {
            tenant: id(run, "tenantId")?,
            organization: id(run, "organizationId")?,
            actor: id(row, "actorId")?,
        },
        id(run, "orderId")?,
        id(run, "lineId")?,
        item(run)?,
        id(command, "commandId")?,
        id(row, "planId")?,
    )
    .ok()?;
    if *run != run_key(&intent.run) || *command != command_key(&intent.run, intent.command) {
        return None;
    }
    let mut inputs = BTreeMap::new();
    for (input, pieces) in read_inputs(row)? {
        if input == intent.run.assembly || inputs.insert(input, pieces).is_some() {
            return None;
        }
    }
    let saved = Saved {
        release: Release {
            id: id(row, "runId")?,
            intent,
            instruction: Instruction {
                output_pieces: pieces(row, "outputPieces")?,
                inputs,
            },
        },
        released_at: *row.get_datetime("releasedAt").ok()?,
    };
    // Reject unversioned changes or noncanonical BSON instead of replaying
    // corrupted instructions. The scoped keys remain private.
    (record(&saved) == *row).then_some(saved)
}

pub(super) struct Store {
    db: Database,
    releases: Collection<Document>,
}

pub(super) async fn open_scoped_records(
    db: &Database,
    collection: &str,
    index: &str,
) -> mongodb::error::Result<Collection<Document>> {
    let options = CollectionOptions::builder()
        .write_concern(
            WriteConcern::builder()
                .w(Acknowledgment::Majority)
                .w_timeout(READ_LIMIT)
                .build(),
        )
        .build();
    let records = db.collection_with_options(collection, options);
    // The deterministic _id is the run uniqueness guard. The second
    // index claims the command in the same single-document insert.
    records
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"commandKey.tenantId": 1, "commandKey.organizationId": 1, "commandKey.commandId": 1})
                    .options(
                        IndexOptions::builder()
                            .name(index.to_owned())
                            .unique(true)
                            .build(),
                    )
                    .build(),
            )
            .await?;
    Ok(records)
}

impl Store {
    pub(super) async fn open(db: Database) -> Result<Self, Failure> {
        let releases = open_scoped_records(&db, RELEASES, "unique_scoped_release_command")
            .await
            .map_err(|_| Failure::Unavailable)?;
        Ok(Self { db, releases })
    }

    async fn row(
        &self,
        session: &mut ClientSession,
        selector: Document,
    ) -> Result<Option<Saved>, Failure> {
        match self
            .releases
            .find_one(selector)
            .max_time(READ_LIMIT)
            .session(session)
            .await
            .map_err(|_| Failure::Unavailable)?
        {
            Some(record) => Ok(Some(read(&record).ok_or(Failure::Unavailable)?)),
            None => Ok(None),
        }
    }

    pub(super) async fn instructions(&self, run: &RunKey) -> Result<Option<Saved>, Failure> {
        timeout(READ_LIMIT, async {
            let mut session = self
                .db
                .client()
                .start_session()
                .snapshot(true)
                .await
                .map_err(|_| Failure::Unavailable)?;
            let result = self.row(&mut session, doc! {"_id": run_key(run)}).await?;
            if result
                .as_ref()
                .is_some_and(|saved| &saved.release.intent.run != run)
            {
                return Err(Failure::Unavailable);
            }
            Ok(result)
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }

    // Both selectors see one committed version and cannot disagree due solely
    // to an insert arriving between two ordinary, unrelated reads.
    async fn lookup(&self, intent: &Intent) -> Result<Option<Saved>, Failure> {
        timeout(READ_LIMIT, async {
            let mut session = self
                .db
                .client()
                .start_session()
                .snapshot(true)
                .await
                .map_err(|_| Failure::Unavailable)?;
            let by_run = self
                .row(&mut session, doc! {"_id": run_key(&intent.run)})
                .await?;
            let by_command = self
                .row(&mut session, command_selector(&intent.run, intent.command))
                .await?;
            match recover(
                intent,
                by_run.as_ref().map(|row| &row.release),
                by_command.as_ref().map(|row| &row.release),
            ) {
                Ok(Some(_)) if by_run == by_command => Ok(by_run),
                Ok(None) => Ok(None),
                Ok(Some(_)) | Err(Reject::InvalidEvidence) => Err(Failure::Unavailable),
                Err(error) => Err(Failure::Rejected(error)),
            }
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }

    pub(super) async fn establish(
        &self,
        intent: Intent,
        observe: impl AsyncFnOnce() -> Result<Observation, Failure>,
    ) -> Result<Outcome, Failure> {
        if let Some(saved) = self.lookup(&intent).await? {
            return Ok(Outcome::Replay(saved));
        }
        let instruction = instruct(&intent, &observe().await?).map_err(Failure::Rejected)?;
        let candidate = Saved {
            release: Release {
                id: Uuid::new_v4(),
                intent,
                instruction,
            },
            released_at: DateTime::now(),
        };
        if self.releases.insert_one(record(&candidate)).await.is_ok() {
            return Ok(Outcome::Created(candidate));
        }
        // A duplicate or an ambiguous acknowledgment is never permission to
        // insert under a different command. Reconcile only committed keys.
        self.lookup(&candidate.release.intent)
            .await?
            .map(Outcome::Replay)
            .ok_or(Failure::Unavailable)
    }
}

#[cfg(test)]
pub(super) mod tests;
