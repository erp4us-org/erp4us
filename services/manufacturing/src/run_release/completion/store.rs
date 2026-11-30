//! Test-only owner storage. This atomically records measured actuals and one
//! pending fact; it never starts a relay, grants access or writes Inventory data.

use super::{
    AcceptedActuals, Completion, Measured, Reject, RunKey,
    fact::{self, ActorKind, Stamp},
};
use crate::run_release::store::{
    READ_LIMIT, Store as ReleaseStore, command_key, command_selector, id, input_documents, item,
    open_scoped_records, pieces, read_inputs, run_key,
};
use erp4us_identity::Scope;
use erp4us_messaging::Envelope;
use mongodb::{
    ClientSession, Collection, Database,
    bson::{self, DateTime, Document, doc},
};
use tokio::time::timeout;
use uuid::Uuid;

mod relay;

const COLLECTION: &str = "production_run_completions";
const SCHEMA: i32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub(in crate::run_release) enum Failure {
    Rejected(Reject),
    AlreadyRecorded,
    CommandConflict,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::run_release) struct Saved {
    pub(in crate::run_release) actuals: AcceptedActuals,
    pub(in crate::run_release) stamp: Stamp,
    envelope: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::run_release) enum Outcome {
    Recorded(Saved),
    Replay(Saved),
}

fn document(saved: &Saved) -> Result<Document, Failure> {
    let accepted = &saved.actuals;
    let command = &accepted.command;
    let stamp = saved.stamp;
    Ok(doc! {
        "_id": run_key(&command.run), "schemaVersion": SCHEMA,
        "commandKey": command_key(&command.run, command.command),
        "actorId": command.actor.to_string(),
        "actorKind": bson::to_bson(&stamp.actor_kind).map_err(|_| Failure::Unavailable)?,
        "planId": accepted.plan.to_string(), "runId": command.released_run.to_string(),
        "completionId": stamp.completion.to_string(), "recordedAt": stamp.at,
        "outputPieces": command.actuals.output, "inputs": input_documents(&command.actuals.inputs),
        "outbox": {"pending": true, "messageId": stamp.message.to_string(), "envelope": &saved.envelope},
    })
}

fn read(data: &Document) -> Option<Saved> {
    read_with_event(data).map(|(saved, _)| saved)
}

fn read_with_event(data: &Document) -> Option<(Saved, Envelope<fact::Recorded>)> {
    if data.get_i32("schemaVersion") != Ok(SCHEMA) {
        return None;
    }
    let run = data.get_document("_id").ok()?;
    let key = data.get_document("commandKey").ok()?;
    let outbox = data.get_document("outbox").ok()?;
    let command = Completion::new(
        Scope {
            tenant: id(run, "tenantId")?,
            organization: id(run, "organizationId")?,
            actor: id(data, "actorId")?,
        },
        id(run, "orderId")?,
        id(run, "lineId")?,
        item(run)?,
        Measured {
            command: id(key, "commandId")?,
            released_run: id(data, "runId")?,
            output: pieces(data, "outputPieces")?,
            inputs: read_inputs(data)?,
        },
    )
    .ok()?;
    let actuals = AcceptedActuals {
        command,
        plan: id(data, "planId")?,
    };
    let stamp = Stamp {
        completion: id(data, "completionId")?,
        message: id(outbox, "messageId")?,
        at: *data.get_datetime("recordedAt").ok()?,
        actor_kind: bson::from_bson(data.get("actorKind")?.clone()).ok()?,
    };
    let body = outbox.get_str("envelope").ok()?;
    let event = fact::decode(&actuals, stamp, body).ok()?;
    let saved = Saved {
        actuals,
        stamp,
        envelope: body.to_owned(),
    };
    let mut canonical = document(&saved).ok()?;
    if !outbox.get_bool("pending").ok()? {
        // Delivery is separate from the immutable completion. The marker may
        // advance after acknowledgement without changing the recovered bytes.
        let published = *outbox.get_datetime("publishedAt").ok()?;
        let status = canonical.get_document_mut("outbox").ok()?;
        status.insert("pending", false);
        status.insert("publishedAt", published);
    }
    (canonical == *data).then_some((saved, event))
}

pub(in crate::run_release) struct Store {
    db: Database,
    completions: Collection<Document>,
    pub(in crate::run_release) releases: ReleaseStore,
}

impl Store {
    pub(in crate::run_release) async fn open(db: Database) -> Result<Self, Failure> {
        let completions = open_scoped_records(&db, COLLECTION, "unique_scoped_completion_command")
            .await
            .map_err(|_| Failure::Unavailable)?;
        let releases = ReleaseStore::open(db.clone())
            .await
            .map_err(|_| Failure::Unavailable)?;
        Ok(Self {
            db,
            completions,
            releases,
        })
    }

    async fn row(
        &self,
        session: &mut ClientSession,
        selector: Document,
    ) -> Result<Option<Saved>, Failure> {
        self.completions
            .find_one(selector)
            .max_time(READ_LIMIT)
            .session(session)
            .await
            .map_err(|_| Failure::Unavailable)?
            .map(|record| read(&record).ok_or(Failure::Unavailable))
            .transpose()
    }

    pub(in crate::run_release) async fn by_run(
        &self,
        run: &RunKey,
    ) -> Result<Option<Saved>, Failure> {
        timeout(READ_LIMIT, async {
            let mut session = self
                .db
                .client()
                .start_session()
                .snapshot(true)
                .await
                .map_err(|_| Failure::Unavailable)?;
            self.scoped_row(&mut session, run).await
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }

    async fn scoped_row(
        &self,
        session: &mut ClientSession,
        run: &RunKey,
    ) -> Result<Option<Saved>, Failure> {
        let result = self.row(session, doc! {"_id": run_key(run)}).await?;
        if result
            .as_ref()
            .is_some_and(|saved| &saved.actuals.command.run != run)
        {
            return Err(Failure::Unavailable);
        }
        Ok(result)
    }

    async fn lookup(&self, command: &Completion) -> Result<Option<Saved>, Failure> {
        timeout(READ_LIMIT, async {
            let mut session = self
                .db
                .client()
                .start_session()
                .snapshot(true)
                .await
                .map_err(|_| Failure::Unavailable)?;
            let run = self.scoped_row(&mut session, &command.run).await?;
            let matched = self
                .row(
                    &mut session,
                    command_selector(&command.run, command.command),
                )
                .await?;
            if let Some(saved) = &matched {
                let prior = &saved.actuals.command;
                if prior.run.tenant != command.run.tenant
                    || prior.run.organization != command.run.organization
                    || prior.command != command.command
                {
                    return Err(Failure::Unavailable);
                }
                if prior != command {
                    return Err(Failure::CommandConflict);
                }
            }
            match (run, matched) {
                (None, None) => Ok(None),
                (Some(current), None) if current.actuals.command.command != command.command => {
                    Err(Failure::AlreadyRecorded)
                }
                (Some(current), Some(prior)) if current == prior => Ok(Some(prior)),
                _ => Err(Failure::Unavailable),
            }
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }

    /// Caller already verified current scoped grants and the actor kind.
    pub(in crate::run_release) async fn record(
        &self,
        command: Completion,
        kind: ActorKind,
    ) -> Result<Outcome, Failure> {
        let release = self
            .releases
            .instructions(&command.run)
            .await
            .map_err(|_| Failure::Unavailable)?
            .ok_or(Failure::Rejected(Reject::HiddenRelease))?;
        command
            .validate_release(&release.release)
            .map_err(Failure::Rejected)?;
        if let Some(original) = self.lookup(&command).await? {
            return Ok(Outcome::Replay(original));
        }
        let actuals = command
            .accept(&release.release)
            .map_err(Failure::Rejected)?;
        let stamp = Stamp {
            completion: Uuid::new_v4(),
            message: Uuid::new_v4(),
            at: DateTime::now(),
            actor_kind: kind,
        };
        let envelope = fact::encode(&actuals, stamp).map_err(|_| Failure::Unavailable)?;
        let candidate = Saved {
            actuals,
            stamp,
            envelope,
        };
        // Original release is immutable. Both completion uniqueness keys,
        // the measurements and the pending outbox are one majority insert.
        if self
            .completions
            .insert_one(document(&candidate)?)
            .await
            .is_ok()
        {
            return Ok(Outcome::Recorded(candidate));
        }
        self.lookup(&candidate.actuals.command)
            .await?
            .map(Outcome::Replay)
            .ok_or(Failure::Unavailable)
    }
}

#[cfg(test)]
mod tests;
