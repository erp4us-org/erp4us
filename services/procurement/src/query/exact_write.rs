//! Internal rehearsal. No routes, grants or subscriptions bind these writes.

use super::{
    Auth, HeaderMap, READ_PARTNERS_PERMISSION, READ_PERMISSION, SAVE_TIMEOUT, StatusCode,
    WRITE_TERMS_PERMISSION, authorize, canonical_identity,
    configured_quote_http::ARTICLE_READ,
    exact_read::{checked_order, key as order_key},
    purchase_identity,
    supplier_quote_http::{READ as READ_QUOTES, ROLES_READ},
};
use crate::{
    Scope,
    budget_policy::Policy,
    drafts::{DRAFTS, EXACT_PATH},
    supplier_quotes::exact_order::{
        Order,
        issue::{Allocation, Command, SyntheticApproval, SyntheticQuote},
    },
    terms_store::{
        DB_TIMEOUT, TransactionError, WriteGuard, duplicate_key, ensure_collection,
        majority_collection, scoped_plan,
    },
};
use jiff::Timestamp;
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{self, Document, doc},
    options::IndexOptions,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

const ALLOCATIONS: &str = "exact_buy_allocations";
const CLAIMS: &str = "exact_allocation_claims";
const TERMS: &str = "synthetic_exact_approved_terms";
const QUOTES: &str = "synthetic_exact_saved_quotes";
const ORDERS: &str = "exact_issued_orders";
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const INVALID: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
const CONFLICT: StatusCode = StatusCode::CONFLICT;
type WriteError = TransactionError<StatusCode>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Selection {
    target: Command,
    #[serde(with = "crate::material_plan::canonical_id")]
    quote_id: Uuid,
}

fn scoped(scope: Scope, id: Uuid) -> Document {
    doc! {
        "tenantId": scope.tenant_id.to_string(),
        "organizationId": scope.organization_id.to_string(),
        "id": id.to_string(),
    }
}

fn command_key(scope: Scope, command_id: Uuid) -> Document {
    doc! {
        "_id.tenantId": scope.tenant_id.to_string(),
        "_id.organizationId": scope.organization_id.to_string(),
        "commandId": command_id.to_string(),
    }
}

fn encode(value: &impl Serialize) -> Result<Document, WriteError> {
    bson::to_document(value).map_err(|_| WriteError::Rule(UNAVAILABLE))
}

fn decode<T: DeserializeOwned>(record: &Document, field: &str) -> Result<T, WriteError> {
    let payload = record
        .get_document(field)
        .map_err(|_| WriteError::Rule(UNAVAILABLE))?;
    bson::from_document(payload.clone()).map_err(|_| WriteError::Rule(UNAVAILABLE))
}

fn insert_error(error: mongodb::error::Error) -> WriteError {
    if duplicate_key(&error) {
        WriteError::Rule(CONFLICT)
    } else {
        error.into()
    }
}

struct Store {
    db: Database,
    guard: WriteGuard,
}

impl Store {
    async fn open(db: Database) -> Result<Self, StatusCode> {
        for name in [DRAFTS, ALLOCATIONS, CLAIMS, TERMS, QUOTES, ORDERS] {
            ensure_collection(&db, name)
                .await
                .map_err(|_| UNAVAILABLE)?;
        }
        for (collection, fields) in [
            (ORDERS, &["commandId", "allocationId", "draftId"][..]),
            (CLAIMS, &["commandId", "allocationId"][..]),
        ] {
            let records = db.collection_with_options::<Document>(collection, majority_collection());
            for field in fields {
                let mut keys = doc! {"_id.tenantId": 1, "_id.organizationId": 1};
                keys.insert(*field, 1);
                records
                    .create_index(
                        IndexModel::builder()
                            .keys(keys)
                            .options(IndexOptions::builder().unique(true).build())
                            .build(),
                    )
                    .await
                    .map_err(|_| UNAVAILABLE)?;
            }
        }
        let guard = WriteGuard::open(&db).await.map_err(|_| UNAVAILABLE)?;
        Ok(Self { db, guard })
    }

    fn collection(&self, name: &str) -> Collection<Document> {
        self.db.collection(name)
    }

    // Called with already scoped evidence from the synthetic Inventory owner,
    // never with the buyer's request body or a foreign database connection.
    async fn admit(&self, scope: Scope, allocation: &Allocation) -> Result<(), StatusCode> {
        allocation.check().map_err(|_| INVALID)?;
        let deadline = Instant::now() + SAVE_TIMEOUT;
        timeout_at(
            deadline,
            self.guard.write(
                (scope, allocation.plan_id),
                deadline,
                UNAVAILABLE,
                &(self, scope, allocation),
                |&(store, scope, allocation), session| {
                    Box::pin(store.admit_in(scope, allocation, session))
                },
            ),
        )
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    async fn admit_in(
        &self,
        scope: Scope,
        allocation: &Allocation,
        session: &mut ClientSession,
    ) -> Result<(), WriteError> {
        let plans = self.collection(DRAFTS);
        let plan = scoped_plan(scope, allocation.plan_id);
        let stored = plans
            .find_one(doc! {"_id": &plan})
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?;
        match stored {
            Some(record)
                if record.get_str("planningPath") == Ok(EXACT_PATH)
                    && record.get_i32("schemaVersion") == Ok(2) =>
            {
                ()
            }
            Some(_) => return Err(WriteError::Rule(CONFLICT)),
            None => {
                plans
                    .insert_one(doc! {
                        "_id": plan, "planningPath": EXACT_PATH, "schemaVersion": 2,
                    })
                    .session(&mut *session)
                    .await
                    .map_err(insert_error)?;
            }
        }
        let allocations = self.collection(ALLOCATIONS);
        let key = scoped(scope, allocation.allocation_id);
        if let Some(record) = allocations
            .find_one(doc! {"_id": &key})
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?
        {
            return if decode::<Allocation>(&record, "allocation")? == *allocation {
                Ok(())
            } else {
                Err(WriteError::Rule(CONFLICT))
            };
        }
        allocations
            .insert_one(doc! {"_id": key, "allocation": encode(allocation)?})
            .session(session)
            .await
            .map_err(insert_error)?;
        Ok(())
    }

    async fn issue(
        &self,
        auth: &Auth,
        headers: &HeaderMap,
        command: Command,
        policy: &Policy,
        now: Timestamp,
    ) -> Result<Order, StatusCode> {
        let identity = purchase_identity(auth, headers, true)?;
        let deadline = Instant::now() + SAVE_TIMEOUT;
        timeout_at(
            deadline,
            self.guard.write(
                (identity.into(), command.plan_id),
                deadline,
                UNAVAILABLE,
                &(self, identity, command, policy, now),
                |&(store, identity, command, policy, now), session| {
                    Box::pin(store.issue_in(identity, command, policy, now, session))
                },
            ),
        )
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    async fn issue_in(
        &self,
        identity: erp4us_identity::Scope,
        command: Command,
        policy: &Policy,
        now: Timestamp,
        session: &mut ClientSession,
    ) -> Result<Order, WriteError> {
        let scope = identity.into();
        let issuer = identity.actor.to_string();
        let orders = self.collection(ORDERS);
        if let Some(saved) = orders
            .find_one(command_key(scope, command.command_id))
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?
        {
            if decode::<Command>(&saved, "command")? != command
                || saved.get_str("issuer") != Ok(issuer.as_str())
            {
                return Err(WriteError::Rule(CONFLICT));
            }
            let id = saved
                .get_document("_id")
                .and_then(|key| key.get_str("purchaseOrderId"))
                .ok()
                .and_then(crate::material_plan::canonical_uuid)
                .ok_or(WriteError::Rule(UNAVAILABLE))?;
            return checked_order(&saved, id).map_err(WriteError::Rule);
        }

        let allocation = self
            .load(
                ALLOCATIONS,
                scope,
                command.allocation_id,
                "allocation",
                session,
            )
            .await?;
        let claim = self.claim_record(scope, command.draft_id, session).await?;
        let selection: Selection = decode(&claim, "selection")?;
        if selection.target.plan_id != command.plan_id
            || selection.target.allocation_id != command.allocation_id
            || selection.target.draft_id != command.draft_id
            || selection.target.terms_revision != command.terms_revision
        {
            return Err(WriteError::Rule(CONFLICT));
        }
        let terms: SyntheticApproval = self
            .load(TERMS, scope, command.draft_id, "approval", session)
            .await?;
        let quote: SyntheticQuote = self
            .load(QUOTES, scope, selection.quote_id, "quote", session)
            .await?;
        if claim.get_str("editor") != Ok(terms.editor.to_string().as_str())
            || selection.quote_id != quote.quote_id
            || decode::<SyntheticQuote>(&claim, "quote")? != quote
        {
            return Err(WriteError::Rule(INVALID));
        }
        let order = terms
            .issue(command, allocation, quote, scope, policy, now)
            .map_err(|_| WriteError::Rule(INVALID))?;
        orders
            .insert_one(doc! {
                "_id": order_key(identity, order.purchase_order_id),
                "planningPath": EXACT_PATH, "schemaVersion": 2,
                "commandId": command.command_id.to_string(),
                "draftId": command.draft_id.to_string(),
                "allocationId": command.allocation_id.to_string(),
                "issuer": issuer, "command": encode(&command)?,
                "approval": encode(&terms)?, "issuedOrder": encode(&order)?,
            })
            .session(session)
            .await
            .map_err(insert_error)?;
        Ok(order)
    }

    async fn claim(
        &self,
        auth: &Auth,
        headers: &HeaderMap,
        selection: Selection,
        now: Timestamp,
    ) -> Result<Uuid, StatusCode> {
        let identity = canonical_identity(authorize(auth, headers, READ_PERMISSION)?, headers)?;
        for grant in [
            WRITE_TERMS_PERMISSION,
            READ_QUOTES,
            ARTICLE_READ,
            ROLES_READ,
            READ_PARTNERS_PERMISSION,
        ] {
            authorize(auth, headers, grant)?;
        }
        let scope = identity.into();
        let target = selection.target;
        if target.terms_revision != 1 {
            return Err(INVALID);
        }
        let deadline = Instant::now() + SAVE_TIMEOUT;
        timeout_at(
            deadline,
            self.guard.write(
                (scope, target.plan_id),
                deadline,
                UNAVAILABLE,
                &(self, scope, identity.actor, selection, now),
                |&(store, scope, actor, selection, now), session| {
                    Box::pin(store.claim_in(scope, actor, selection, now, session))
                },
            ),
        )
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    async fn claim_in(
        &self,
        scope: Scope,
        actor: Uuid,
        selection: Selection,
        now: Timestamp,
        session: &mut ClientSession,
    ) -> Result<Uuid, WriteError> {
        let claims = self.collection(CLAIMS);
        let target = selection.target;
        let editor = actor.to_string();
        if let Some(record) = claims
            .find_one(command_key(scope, target.command_id))
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?
        {
            if record.get_i32("schemaVersion") != Ok(1) {
                return Err(WriteError::Rule(UNAVAILABLE));
            }
            if decode::<Selection>(&record, "selection")? == selection
                && record.get_str("editor") == Ok(editor.as_str())
            {
                return Ok(target.draft_id);
            }
            return Err(WriteError::Rule(CONFLICT));
        }
        let allocation: Allocation = self
            .load(
                ALLOCATIONS,
                scope,
                target.allocation_id,
                "allocation",
                session,
            )
            .await?;
        let quote: SyntheticQuote = self
            .load(QUOTES, scope, selection.quote_id, "quote", session)
            .await?;
        if allocation.plan_id != target.plan_id
            || allocation.allocation_id != target.allocation_id
            || quote.quote_id != selection.quote_id
        {
            return Err(WriteError::Rule(INVALID));
        }
        quote
            .check(&allocation, now)
            .map_err(|_| WriteError::Rule(INVALID))?;
        claims
            .insert_one(doc! {
                "_id": scoped(scope, target.draft_id),
                "schemaVersion": 1,
                "commandId": target.command_id.to_string(),
                "allocationId": target.allocation_id.to_string(),
                "selection": encode(&selection)?,
                "editor": editor,
                "quote": encode(&quote)?,
            })
            .session(session)
            .await
            .map_err(insert_error)?;
        Ok(target.draft_id)
    }

    async fn claim_record(
        &self,
        scope: Scope,
        id: Uuid,
        session: &mut ClientSession,
    ) -> Result<Document, WriteError> {
        let record = self
            .collection(CLAIMS)
            .find_one(doc! {"_id": scoped(scope, id)})
            .max_time(DB_TIMEOUT)
            .session(session)
            .await?
            .ok_or(WriteError::Rule(StatusCode::NOT_FOUND))?;
        if record.get_i32("schemaVersion") != Ok(1) {
            return Err(WriteError::Rule(UNAVAILABLE));
        }
        Ok(record)
    }

    async fn load<T: DeserializeOwned>(
        &self,
        collection: &str,
        scope: Scope,
        id: Uuid,
        field: &str,
        session: &mut ClientSession,
    ) -> Result<T, WriteError> {
        let record = self
            .collection(collection)
            .find_one(doc! {"_id": scoped(scope, id)})
            .max_time(DB_TIMEOUT)
            .session(session)
            .await?
            .ok_or(WriteError::Rule(StatusCode::NOT_FOUND))?;
        decode(&record, field)
    }
}

mod tests;
