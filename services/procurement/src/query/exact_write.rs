//! Internal rehearsal. No routes, grants or subscriptions bind these writes.

use super::{
    Approval, Auth, HeaderMap, READ_PARTNERS_PERMISSION, READ_PERMISSION, SAVE_TIMEOUT, StatusCode,
    WRITE_TERMS_PERMISSION, authorize, canonical_identity,
    configured_quote_http::ARTICLE_READ,
    exact_read::{checked_order, key as order_key},
    purchase_identity,
    supplier_quote_http::{READ as READ_QUOTES, ROLES_READ},
};
use crate::{
    Scope,
    budget_approvals::{self, Intent, Record, Review},
    budget_policy::{Policy, PolicySnapshot},
    drafts::{DRAFTS, EXACT_PATH, INBOX},
    supplier_quotes::{
        exact_order::{
            OfferPin, Order,
            issue::{Allocation, Command, SelectedQuote},
        },
        store::Store as Quotes,
    },
    terms_store::{
        DB_TIMEOUT, TransactionError, WriteGuard, duplicate_key, ensure_collection,
        majority_collection,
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
    offer_pin: OfferPin,
}

#[derive(Deserialize, Serialize)]
struct Terms {
    selection: Selection,
    allocation: Allocation,
    quote: SelectedQuote,
    #[serde(with = "crate::material_plan::canonical_id")]
    editor: Uuid,
    #[serde(with = "crate::material_plan::canonical_id")]
    policy_id: Uuid,
    policy_revision: i32,
    policy_snapshot: PolicySnapshot,
}

impl Terms {
    fn review<'a>(&self, scope: Scope, policy: &'a Policy) -> Result<Review<'a, ()>, WriteError> {
        let target = self.selection.target;
        if policy.snapshot() != self.policy_snapshot {
            return Err(WriteError::Rule(CONFLICT));
        }
        let review = Review::for_target(
            scope,
            budget_approvals::Target {
                proposal_id: target.draft_id,
                plan_id: target.plan_id,
                revision: target.terms_revision,
                editor: self.editor,
            },
            (),
            self.quote
                .budget_amount()
                .map_err(|_| WriteError::Rule(INVALID))?,
            policy,
        )
        .map_err(approval_error)?;
        if review.version() != (target.terms_revision, self.policy_id, self.policy_revision) {
            return Err(WriteError::Rule(CONFLICT));
        }
        Ok(review)
    }

    fn matches(&self, command: Command) -> bool {
        let target = self.selection.target;
        (
            target.plan_id,
            target.allocation_id,
            target.draft_id,
            target.terms_revision,
        ) == (
            command.plan_id,
            command.allocation_id,
            command.draft_id,
            command.terms_revision,
        )
    }
}

fn approval_error(error: budget_approvals::Failure) -> WriteError {
    WriteError::Rule(error.into())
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

pub(super) struct Store {
    db: Database,
    quotes: Quotes,
    pub(super) guard: WriteGuard,
}

impl Store {
    async fn open(db: Database) -> Result<Self, StatusCode> {
        for name in [DRAFTS, INBOX, ALLOCATIONS, CLAIMS, ORDERS] {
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
        let quotes = Quotes::open_configured(&db)
            .await
            .map_err(|_| UNAVAILABLE)?;
        Ok(Self { db, guard, quotes })
    }

    pub(super) fn collection(&self, name: &str) -> Collection<Document> {
        self.db.collection(name)
    }

    pub(super) async fn persist_allocation(
        &self,
        scope: Scope,
        allocation: &Allocation,
        session: &mut ClientSession,
    ) -> Result<(), WriteError> {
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
            if !saved.contains_key("commercialTerms") {
                return Err(WriteError::Rule(UNAVAILABLE));
            }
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

        let (terms, decisions) = self.claim_record(scope, command.draft_id, session).await?;
        if !terms.matches(command) {
            return Err(WriteError::Rule(CONFLICT));
        }
        if terms.editor == identity.actor
            || decisions
                .iter()
                .any(|decision| decision.actor_id() == identity.actor)
        {
            return Err(WriteError::Rule(StatusCode::FORBIDDEN));
        }
        let review = terms.review(scope, policy)?;
        review
            .require_complete(&decisions)
            .map_err(approval_error)?;
        self.check_current(scope, &terms, now, session).await?;
        let (_, policy_id, policy_revision) = review.version();
        let order = terms
            .quote
            .clone()
            .issue(
                command,
                terms.allocation.clone(),
                (policy_id, policy_revision),
                now,
            )
            .map_err(|_| WriteError::Rule(INVALID))?;
        orders
            .insert_one(doc! {
                "_id": order_key(identity, order.purchase_order_id),
                "planningPath": EXACT_PATH, "schemaVersion": 2,
                "commandId": command.command_id.to_string(),
                "draftId": command.draft_id.to_string(),
                "allocationId": command.allocation_id.to_string(),
                "issuer": issuer, "command": encode(&command)?,
                "commercialTerms": encode(&terms)?,
                "decisions": bson::to_bson(&decisions).map_err(|_| WriteError::Rule(UNAVAILABLE))?,
                "issuedOrder": encode(&order)?,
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
        policy: &Policy,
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
                &(self, scope, identity.actor, selection, policy, now),
                |&(store, scope, actor, selection, policy, now), session| {
                    Box::pin(store.claim_in(scope, actor, selection, (policy, now), session))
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
        (policy, now): (&Policy, Timestamp),
        session: &mut ClientSession,
    ) -> Result<Uuid, WriteError> {
        let claims = self.collection(CLAIMS);
        let target = selection.target;
        if let Some(record) = claims
            .find_one(command_key(scope, target.command_id))
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?
        {
            if record.get_i32("schemaVersion") != Ok(2) {
                return Err(WriteError::Rule(UNAVAILABLE));
            }
            let terms: Terms = decode(&record, "terms")?;
            if terms.selection == selection && terms.editor == actor {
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
        let quote = self
            .quotes
            .exact_in(scope, selection.quote_id, session)
            .await
            .map_err(|error| WriteError::Rule(error.into()))?;
        if allocation.plan_id != target.plan_id
            || allocation.allocation_id != target.allocation_id
            || quote.draft.id() != selection.quote_id
            || quote.offer.pin() != selection.offer_pin
        {
            return Err(WriteError::Rule(INVALID));
        }
        quote
            .check(&allocation, scope, now)
            .map_err(|_| WriteError::Rule(INVALID))?;
        let (currency, cents, _) = quote
            .budget_amount()
            .map_err(|_| WriteError::Rule(INVALID))?;
        let required = policy
            .requirements(scope, currency, cents)
            .map_err(|_| WriteError::Rule(INVALID))?;
        let terms = Terms {
            selection,
            allocation,
            quote,
            editor: actor,
            policy_id: required.policy_id(),
            policy_revision: required.policy_revision(),
            policy_snapshot: policy.snapshot(),
        };
        claims
            .insert_one(doc! {
                "_id": scoped(scope, target.draft_id),
                "schemaVersion": 2,
                "commandId": target.command_id.to_string(),
                "allocationId": target.allocation_id.to_string(),
                "terms": encode(&terms)?, "decisions": [],
            })
            .session(session)
            .await
            .map_err(insert_error)?;
        Ok(target.draft_id)
    }

    async fn approve(
        &self,
        auth: &Auth,
        headers: &HeaderMap,
        target: Command,
        intent: Intent,
        policy: &Policy,
        now: Timestamp,
    ) -> Result<Approval, StatusCode> {
        authorize(auth, headers, READ_PERMISSION)?;
        let command = intent.authorizing_operation()?;
        let identity =
            canonical_identity(authorize(auth, headers, command.permission())?, headers)?;
        let deadline = Instant::now() + SAVE_TIMEOUT;
        timeout_at(
            deadline,
            self.guard.write(
                (identity.into(), target.plan_id),
                deadline,
                UNAVAILABLE,
                &(self, identity, target, &command, policy, now),
                |&(store, identity, target, command, policy, now), session| {
                    Box::pin(store.approve_in(identity, target, command, (policy, now), session))
                },
            ),
        )
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    async fn approve_in(
        &self,
        identity: erp4us_identity::Scope,
        target: Command,
        command: &budget_approvals::Command,
        (policy, now): (&Policy, Timestamp),
        session: &mut ClientSession,
    ) -> Result<Approval, WriteError> {
        let scope = identity.into();
        let (terms, decisions) = self.claim_record(scope, target.draft_id, session).await?;
        if !terms.matches(target) {
            return Err(WriteError::Rule(CONFLICT));
        }
        let review = terms.review(scope, policy)?;
        if let Some(record) = decisions
            .iter()
            .find(|row| row.intent.command_id == command.intent.command_id)
        {
            return record
                .clone()
                .replay(command, identity.actor, &review)
                .map_err(approval_error);
        }
        self.check_current(scope, &terms, now, session).await?;
        let record = review
            .decide(&decisions, command, identity.actor)
            .map_err(approval_error)?;
        let updated = self
            .collection(CLAIMS)
            .update_one(
                doc! {"_id": scoped(scope, target.draft_id)},
                doc! {"$push": {"decisions": encode(&record)?}},
            )
            .session(session)
            .await?;
        if updated.matched_count != 1 {
            return Err(WriteError::Rule(UNAVAILABLE));
        }
        Ok(record.original_result)
    }

    async fn check_current(
        &self,
        scope: Scope,
        terms: &Terms,
        now: Timestamp,
        session: &mut ClientSession,
    ) -> Result<(), WriteError> {
        let selection = terms.selection;
        let allocation: Allocation = self
            .load(
                ALLOCATIONS,
                scope,
                selection.target.allocation_id,
                "allocation",
                session,
            )
            .await?;
        let quote = self
            .quotes
            .exact_in(scope, selection.quote_id, session)
            .await
            .map_err(|error| WriteError::Rule(error.into()))?;
        if allocation != terms.allocation
            || quote != terms.quote
            || allocation.plan_id != selection.target.plan_id
            || allocation.allocation_id != selection.target.allocation_id
            || quote.draft.id() != selection.quote_id
            || quote.offer.pin() != selection.offer_pin
        {
            return Err(WriteError::Rule(INVALID));
        }
        quote
            .check(&allocation, scope, now)
            .map_err(|_| WriteError::Rule(INVALID))
    }

    async fn claim_record(
        &self,
        scope: Scope,
        id: Uuid,
        session: &mut ClientSession,
    ) -> Result<(Terms, Vec<Record>), WriteError> {
        let record = self
            .collection(CLAIMS)
            .find_one(doc! {"_id": scoped(scope, id)})
            .max_time(DB_TIMEOUT)
            .session(session)
            .await?
            .ok_or(WriteError::Rule(StatusCode::NOT_FOUND))?;
        if record.get_i32("schemaVersion") != Ok(2) {
            return Err(WriteError::Rule(UNAVAILABLE));
        }
        let terms: Terms = decode(&record, "terms")?;
        if terms.selection.target.draft_id != id {
            return Err(WriteError::Rule(UNAVAILABLE));
        }
        let decisions = record
            .get_array("decisions")
            .map_err(|_| WriteError::Rule(UNAVAILABLE))?;
        if decisions.len() > crate::budget_policy::MAX_STAGES {
            return Err(WriteError::Rule(UNAVAILABLE));
        }
        let decisions = bson::from_bson(bson::Bson::Array(decisions.clone()))
            .map_err(|_| WriteError::Rule(UNAVAILABLE))?;
        Ok((terms, decisions))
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
