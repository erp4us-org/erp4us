use crate::{
    Scope,
    material_plan::canonical_id,
    purchase_batch::IssueFailure,
    supplier_confirmation::{Command, DeliveryEvidence, Recorded, State, Target},
    terms_store::{
        DB_TIMEOUT, TransactionError, WriteGuard, ensure_collection, majority_collection,
        scoped_plan,
    },
};
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{DateTime, Document, doc},
    error::Error as MongoError,
    options::IndexOptions,
};
use serde::{Deserialize, Serialize};
use std::io;
use tokio::time::Instant;
use uuid::Uuid;

const CONFIRMATIONS: &str = "supplier_confirmation_revisions";

#[derive(Clone)]
pub(super) struct Store(Collection<Record>);

pub(super) enum Save {
    Created(Recorded),
    Replay(Recorded),
}

#[derive(Deserialize, Serialize)]
struct Record {
    schema_version: i32,
    scope: Document,
    target: Target,
    #[serde(with = "canonical_id")]
    actor_id: Uuid,
    command: Command,
    result: Recorded,
}

impl Record {
    fn check(&self) -> Result<(), IssueFailure> {
        if self.schema_version != 1 {
            return Err(IssueFailure::Unavailable);
        }
        Ok(())
    }
}

impl Store {
    pub(super) async fn open(db: &Database) -> io::Result<Self> {
        let initialize_error = |_| io::Error::other("Cannot initialize supplier confirmations");
        ensure_collection(db, CONFIRMATIONS)
            .await
            .map_err(initialize_error)?;
        let collection = db.collection_with_options(CONFIRMATIONS, majority_collection());
        let unique = |keys| {
            IndexModel::builder()
                .keys(keys)
                .options(IndexOptions::builder().unique(true).build())
                .build()
        };
        collection
            .create_indexes([
                unique(doc! {"scope": 1, "command.command_id": 1}),
                unique(doc! {"scope": 1, "target.purchase_order_id": 1, "target.purchase_line_id": 1, "result.revision": -1}),
            ])
            .max_time(DB_TIMEOUT)
            .await
            .map_err(initialize_error)?;
        Ok(Self(collection))
    }

    async fn latest(
        &self,
        scope: Scope,
        target: Target,
        session: Option<&mut ClientSession>,
    ) -> Result<Option<Record>, MongoError> {
        let find = self
            .0
            .find_one(doc! {
                "scope": scoped_plan(scope, target.plan_id),
                "target.purchase_order_id": target.purchase_order_id.to_string(),
                "target.purchase_line_id": target.purchase_line_id.to_string(),
            })
            .sort(doc! {"result.revision": -1})
            .max_time(DB_TIMEOUT);
        match session {
            Some(session) => find.session(session).await,
            None => find.await,
        }
    }

    pub(super) async fn state(&self, scope: Scope, target: Target) -> Result<State, IssueFailure> {
        let record = self
            .latest(scope, target, None)
            .await
            .map_err(|_| IssueFailure::Unavailable)?;
        state(record)
    }

    pub(super) async fn delivery_evidence(
        &self,
        scope: Scope,
        target: Target,
        ordered_pieces: &str,
        issued_at: DateTime,
    ) -> Result<DeliveryEvidence, IssueFailure> {
        let Some(record) = self
            .latest(scope, target, None)
            .await
            .map_err(|_| IssueFailure::Unavailable)?
        else {
            return Ok(DeliveryEvidence::Unknown);
        };
        record.check()?;
        if record.scope != scoped_plan(scope, target.plan_id) || record.target != target {
            return Err(IssueFailure::Unavailable);
        }
        record
            .result
            .delivery_evidence(&record.command, ordered_pieces, issued_at)
    }

    // The caller has verified the evidence and exact line against immutable issuance.
    pub(super) async fn save(
        &self,
        guard: &WriteGuard,
        identity: erp4us_identity::Scope,
        target: Target,
        command: Command,
        deadline: Instant,
    ) -> Result<Save, IssueFailure> {
        guard
            .write(
                (identity.into(), target.plan_id),
                deadline,
                IssueFailure::Unavailable,
                &(self, identity, target, command),
                |(store, identity, target, command), session| {
                    Box::pin(store.apply(*identity, *target, command, session))
                },
            )
            .await
    }

    async fn apply(
        &self,
        identity: erp4us_identity::Scope,
        target: Target,
        command: &Command,
        session: &mut ClientSession,
    ) -> Result<Save, TransactionError<IssueFailure>> {
        let scope = scoped_plan(identity.into(), target.plan_id);
        if let Some(record) = self
            .0
            .find_one(doc! {"scope": &scope, "command.command_id": command.command_id.to_string()})
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?
        {
            record.check().map_err(TransactionError::Rule)?;
            if record.actor_id != identity.actor
                || record.target != target
                || &record.command != command
            {
                return Err(TransactionError::Rule(IssueFailure::Conflict));
            }
            return Ok(Save::Replay(record.result));
        }
        let latest = self
            .latest(identity.into(), target, Some(&mut *session))
            .await?;
        let result = state(latest)
            .and_then(|state| state.record(command, DateTime::now()))
            .map_err(TransactionError::Rule)?;
        // One append commits the new state, provenance and exact command receipt.
        // Use the canonical command representation for both storage and replay comparison.
        let record = Record {
            schema_version: 1,
            scope,
            target,
            actor_id: identity.actor,
            command: command.clone(),
            result,
        };
        self.0.insert_one(&record).session(session).await?;
        Ok(Save::Created(record.result))
    }
}

fn state(record: Option<Record>) -> Result<State, IssueFailure> {
    match record {
        Some(record) => {
            record.check()?;
            Ok(record.result.state())
        }
        None => Ok(State::default()),
    }
}
