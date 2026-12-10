//! Isolated Procurement observation of committed exact Inventory receipts.
//! The caller binds the durable to its exclusive Inventory publisher and tenant.

use super::{super::exact_read, ORDERS};
use crate::{
    Scope,
    supplier_quotes::exact_order::receipt::{self, Limit, Posted},
    terms_store::{
        DB_TIMEOUT, TransactionError, WriteGuard, ensure_collection, majority_collection,
        scoped_plan,
    },
};
use erp4us_messaging::{Envelope, HeaderMap};
use futures_util::FutureExt;
use mongodb::{
    ClientSession, Database, IndexModel,
    bson::{self, Document, doc},
    options::IndexOptions,
};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;

const INBOX: &str = "exact_purchase_receipt_inbox";
const OBSERVATIONS: &str = "exact_purchase_receipt_observations";

pub(super) mod joined;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    Recorded,
    Replay,
    Conflict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    Invalid,
    Unavailable,
}

#[derive(Default, Deserialize, Serialize)]
struct Summary {
    highest: i32,
    count: i32,
    // At most eighteen whole and six fractional digits; BSON integers are
    // too narrow. The persisted string is an integer in millionths of stock.
    accepted_microunits: String,
    blocked: bool,
}

impl Summary {
    fn stage(&mut self, sequence: i32, limit: Limit) -> Option<Outcome> {
        let highest = self.highest.max(sequence);
        let count = self.count.checked_add(1)?;
        let accepted: u128 = if self.count == 0 {
            0
        } else {
            self.accepted_microunits.parse().ok()?
        };
        let total = accepted.checked_add(limit.accepted)?;
        let missing = u128::try_from(highest.checked_sub(count)?).ok()?;
        if total + missing * limit.minimum_step > limit.ordered {
            self.blocked = true;
            return Some(Outcome::Conflict);
        }
        self.highest = highest;
        self.count = count;
        self.accepted_microunits = total.to_string();
        Some(Outcome::Recorded)
    }

    fn observed(&self) -> Option<(i32, u128)> {
        // Distinct positive sequences cover the entire prefix exactly when
        // count == highest. While there is a gap, none of the sum is exposed.
        if self.blocked || self.count != self.highest || self.count == 0 {
            return None;
        }
        Some((self.highest, self.accepted_microunits.parse().ok()?))
    }
}

pub(crate) struct Observer {
    db: Database,
    guard: WriteGuard,
}

impl Observer {
    pub(crate) async fn open(db: &Database) -> Result<Self, Failure> {
        for collection in [INBOX, OBSERVATIONS] {
            ensure_collection(db, collection)
                .await
                .map_err(|_| Failure::Unavailable)?;
        }
        let unique = |keys| {
            IndexModel::builder()
                .keys(keys)
                .options(IndexOptions::builder().unique(true).build())
                .build()
        };
        db.collection::<Document>(INBOX)
            .create_indexes([
                unique(doc! {"_id.tenantId": 1, "_id.organizationId": 1, "receiptId": 1}),
                unique(doc! {"line": 1, "sequence": 1}),
            ])
            .max_time(DB_TIMEOUT)
            .await
            .map_err(|_| Failure::Unavailable)?;
        let guard = WriteGuard::open(db)
            .await
            .map_err(|_| Failure::Unavailable)?;
        Ok(Self {
            db: db.clone(),
            guard,
        })
    }

    pub(crate) async fn record(
        &self,
        scope: Scope,
        subject: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Outcome, Failure> {
        let event = receipt::decode(scope, subject, headers, body).map_err(|_| Failure::Invalid)?;
        self.guard
            .write(
                (scope, event.payload.plan_id),
                Instant::now() + DB_TIMEOUT,
                Failure::Unavailable,
                &(self, scope, event, body),
                |(observer, scope, event, body), session| {
                    observer.apply(*scope, event, body, session).boxed()
                },
            )
            .await
    }

    async fn apply(
        &self,
        scope: Scope,
        event: &Envelope<Posted>,
        body: &[u8],
        session: &mut ClientSession,
    ) -> Result<Outcome, TransactionError<Failure>> {
        let fact = &event.payload;
        let order_key = exact_read::key(
            erp4us_identity::Scope {
                tenant: scope.tenant_id,
                organization: scope.organization_id,
                actor: Uuid::nil(),
            },
            fact.purchase_order_id,
        );
        let order = self
            .db
            .collection::<Document>(ORDERS)
            .find_one(doc! {"_id": order_key})
            .session(&mut *session)
            .await?
            .ok_or(TransactionError::Rule(Failure::Invalid))?;
        let order =
            exact_read::checked_order(&order, fact.purchase_order_id).map_err(|status| {
                TransactionError::Rule(if status == axum::http::StatusCode::NOT_FOUND {
                    Failure::Invalid
                } else {
                    Failure::Unavailable
                })
            })?;
        let limit = receipt::check_order(fact, &order)
            .map_err(|_| TransactionError::Rule(Failure::Invalid))?;
        let line = line_key(
            scope,
            fact.plan_id,
            fact.purchase_order_id,
            fact.purchase_line_id,
        );
        let id = doc! {
            "tenantId": scope.tenant_id.to_string(), "organizationId": scope.organization_id.to_string(),
            "messageId": event.message_id.to_string(),
        };
        let inbox = self.db.collection::<Document>(INBOX);
        let message = inbox
            .find_one(doc! {"_id": &id})
            .session(&mut *session)
            .await?;
        if let Some(message) = message.as_ref()
            && message.get_str("body").map(str::as_bytes) == Ok(body)
        {
            return Ok(Outcome::Replay);
        }
        let reused = message.is_some() || inbox.find_one(doc! {"$or": [
            {"_id.tenantId": scope.tenant_id.to_string(), "_id.organizationId": scope.organization_id.to_string(),
             "receiptId": fact.receipt_id.to_string()},
            {"line": &line, "sequence": fact.receipt_sequence},
        ]}).session(&mut *session).await?.is_some();
        let observations = self.db.collection::<Document>(OBSERVATIONS);
        let mut summary = observations
            .find_one(doc! {"_id": &line})
            .session(&mut *session)
            .await?
            .map(bson::from_document::<Summary>)
            .transpose()
            .map_err(|_| TransactionError::Rule(Failure::Unavailable))?
            .unwrap_or_default();
        if summary.blocked {
            return Ok(Outcome::Conflict);
        }
        let outcome = if reused {
            summary.blocked = true;
            Outcome::Conflict
        } else {
            summary
                .stage(fact.receipt_sequence, limit)
                .ok_or(TransactionError::Rule(Failure::Unavailable))?
        };
        if outcome == Outcome::Recorded {
            let body =
                std::str::from_utf8(body).map_err(|_| TransactionError::Rule(Failure::Invalid))?;
            inbox
                .insert_one(doc! {
                    "_id": id, "line": &line, "sequence": fact.receipt_sequence,
                    "receiptId": fact.receipt_id.to_string(), "body": body,
                })
                .session(&mut *session)
                .await?;
        }
        let mut saved = bson::to_document(&summary)
            .map_err(|_| TransactionError::Rule(Failure::Unavailable))?;
        saved.insert("_id", line.clone());
        observations
            .replace_one(doc! {"_id": line}, saved)
            .upsert(true)
            .session(session)
            .await?;
        Ok(outcome)
    }

    pub(super) async fn read(
        &self,
        scope: Scope,
        plan: Uuid,
        order: Uuid,
        line: Uuid,
    ) -> Result<Option<(i32, u128)>, Failure> {
        let row = self
            .db
            .collection_with_options::<Document>(OBSERVATIONS, majority_collection())
            .find_one(doc! {"_id": line_key(scope, plan, order, line)})
            .max_time(DB_TIMEOUT)
            .await
            .map_err(|_| Failure::Unavailable)?;
        Ok(row
            .map(bson::from_document::<Summary>)
            .transpose()
            .map_err(|_| Failure::Unavailable)?
            .and_then(|summary| summary.observed()))
    }
}

fn line_key(scope: Scope, plan: Uuid, order: Uuid, line: Uuid) -> Document {
    let mut key = scoped_plan(scope, plan);
    key.insert("purchaseOrderId", order.to_string());
    key.insert("purchaseLineId", line.to_string());
    key
}
