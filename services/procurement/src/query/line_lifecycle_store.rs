use crate::{
    Scope,
    material_plan::canonical_id,
    purchase_batch::IssueFailure,
    terms_store::{DB_TIMEOUT, majority_collection, scoped_plan},
};
use mongodb::{
    Collection, Database,
    bson::{DateTime, Document, doc},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const COLLECTION: &str = "synthetic_purchase_line_lifecycle";

pub(super) struct IssuedLine {
    pub scope: Scope,
    pub plan_id: Uuid,
    pub batch_id: Uuid,
    pub purchase_order_id: Uuid,
    pub purchase_line_id: Uuid,
    pub issued_at: DateTime,
}

impl IssuedLine {
    fn key(&self) -> Document {
        let mut key = scoped_plan(self.scope, self.plan_id);
        key.insert("batchId", self.batch_id.to_string());
        key.insert("purchaseOrderId", self.purchase_order_id.to_string());
        key.insert("purchaseLineId", self.purchase_line_id.to_string());
        doc! { "_id": key }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Closed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    SyntheticProcurementFixture,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fact {
    pub schema_version: i32,
    pub revision: i32,
    pub state: State,
    pub source: Source,
    #[serde(with = "canonical_id")]
    pub source_id: Uuid,
    pub recorded_at: DateTime,
    pub valid_until: DateTime,
}

#[derive(Deserialize)]
struct Record {
    fact: Fact,
}

impl Fact {
    fn check(&self, line: &IssuedLine) -> Result<(), IssueFailure> {
        // The isolated proof supports one immutable attestation, never a transition.
        if self.schema_version != 1
            || self.revision != 1
            || self.source_id.is_nil()
            || self.recorded_at < line.issued_at
            || self.valid_until <= self.recorded_at
        {
            return Err(IssueFailure::Unavailable);
        }
        Ok(())
    }
}

fn collection(db: &Database) -> Collection<Record> {
    db.collection_with_options(COLLECTION, majority_collection())
}

pub(super) async fn read(db: &Database, line: &IssuedLine) -> Result<Option<Fact>, IssueFailure> {
    let Some(record) = collection(db)
        .find_one(line.key())
        .max_time(DB_TIMEOUT)
        .await
        .map_err(|_| IssueFailure::Unavailable)?
    else {
        return Ok(None);
    };
    record.fact.check(line)?;
    let now = DateTime::now();
    if now < record.fact.recorded_at || now >= record.fact.valid_until {
        return Ok(None);
    }
    Ok(Some(record.fact))
}

// Only the disposable replica-set fixture can append these facts. There is no
// runtime producer or business policy authorizing closure or cancellation.
#[cfg(test)]
pub(super) async fn attest_fixture(
    db: &Database,
    line: &IssuedLine,
    fact: &Fact,
) -> Result<(), IssueFailure> {
    use mongodb::{bson::to_document, options::ReturnDocument};

    fact.check(line)?;
    let fact_document = to_document(fact).map_err(|_| IssueFailure::Unavailable)?;
    let record = collection(db)
        .find_one_and_update(
            line.key(),
            doc! { "$setOnInsert": { "fact": fact_document } },
        )
        .upsert(true)
        .return_document(ReturnDocument::After)
        .max_time(DB_TIMEOUT)
        .await
        .map_err(|_| IssueFailure::Unavailable)?
        .ok_or(IssueFailure::Unavailable)?;
    if record.fact != *fact {
        return Err(IssueFailure::Conflict);
    }
    Ok(())
}
