//! Exact demand admission, independent of any purchasing document.

#[cfg(test)]
use super::exact_write::Store;
use crate::{
    Scope,
    budget_policy::JsonObject,
    drafts::{DRAFTS, EXACT_PATH, INBOX, scoped_key},
    material_plan::{canonical_id, canonical_uuid, required_revision, revision, sku},
    query::{SAVE_TIMEOUT, StatusCode},
    supplier_quotes::{Quantity, object, stock_shortage_valid},
    terms_store::{DB_TIMEOUT, TransactionError, WriteGuard, duplicate_key, scoped_plan},
};
use erp4us_messaging::{
    Contract, Delivery, Envelope, Error, HeaderMap as WireHeaders, Kind, Layer, Route,
    Scope as SubjectScope,
};
use mongodb::{
    ClientSession, Database,
    bson::{Document, doc},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use tokio::time::Instant;
use uuid::Uuid;

const INVENTORY: &str = "erp4us.inventory";
const MAX_BODY_BYTES: usize = 7 * 1024;
pub(crate) const STREAM: &str = "ERP4US_BUSINESS_EVENTS_V2";
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const INVALID: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
const CONFLICT: StatusCode = StatusCode::CONFLICT;
type WriteError = TransactionError<StatusCode>;

pub(crate) fn subject(scope: Scope) -> Result<String, Error> {
    Netted::ROUTE.subject(1, SubjectScope::Tenant(scope.tenant_id), 2)
}

fn insert_error(error: mongodb::error::Error) -> WriteError {
    if duplicate_key(&error) {
        WriteError::Rule(CONFLICT)
    } else {
        error.into()
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Netted {
    #[serde(with = "canonical_id")]
    plan_id: Uuid,
    #[serde(with = "canonical_id")]
    order_id: Uuid,
    #[serde(with = "canonical_id")]
    line_id: Uuid,
    #[serde(deserialize_with = "object")]
    bom: Bom,
    #[serde(deserialize_with = "demand_rows")]
    demand_rows: Vec<Demand>,
}

fn demand_rows<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<Demand>, D::Error> {
    Vec::<JsonObject<Demand>>::deserialize(input)
        .map(|rows| rows.into_iter().map(|JsonObject(row)| row).collect())
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bom {
    sku: String,
    revision: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Demand {
    #[serde(with = "canonical_id")]
    demand_id: Uuid,
    sku: String,
    #[serde(deserialize_with = "required_revision")]
    revision: Option<String>,
    #[serde(with = "canonical_id")]
    article_id: Uuid,
    unit_roles_revision: i32,
    #[serde(deserialize_with = "object")]
    net_shortage_stock: Quantity,
    #[serde(deserialize_with = "object")]
    stock_increment: Quantity,
}

impl Contract for Netted {
    const ROUTE: Route<'static> = Route {
        layer: Layer::Business,
        domain: "inventory",
        kind: Kind::Event,
        resource: "material-plan",
        action: "netted",
    };
    const SCHEMA_VERSION: &'static str = "2.0.0";
    const PROTOCOL_SUPPORT: &'static str = "=1.0.0";
    const SCHEMA_SUPPORT: &'static str = "=2.0.0";
    const DELIVERY: Delivery = Delivery::JetStream(STREAM);

    fn validate(&self) -> Result<(), Error> {
        let invalid = || Error::InvalidEnvelope("exact plan shortage");
        if !sku(&self.bom.sku)
            || !revision(&self.bom.revision)
            || !(1..=32).contains(&self.demand_rows.len())
        {
            return Err(invalid());
        }
        let mut previous = None;
        let mut ids = BTreeSet::new();
        for row in &self.demand_rows {
            let item = (row.sku.as_str(), row.revision.as_deref());
            if !sku(item.0)
                || item.1.is_some_and(|pin| !revision(pin))
                || previous.is_some_and(|prior| prior >= item)
                || !ids.insert(row.demand_id)
                || row.unit_roles_revision < 1
                || !stock_shortage_valid(&row.net_shortage_stock, &row.stock_increment)
            {
                return Err(invalid());
            }
            previous = Some(item);
        }
        Ok(())
    }
}

#[cfg(test)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllocationEvidence {
    schema_version: u32,
    #[serde(with = "canonical_id")]
    tenant_id: Uuid,
    #[serde(with = "canonical_id")]
    organization_id: Uuid,
    #[serde(deserialize_with = "object")]
    allocation: crate::supplier_quotes::exact_order::issue::Allocation,
}

/// This scope and publisher come from the trusted delivery/peer binding,
/// independently of the payload and envelope. The joined fixture supplies
/// them in place of a deployed v2 broker ACL and peer authorization.
#[derive(Clone, Copy)]
pub(crate) struct InventoryBinding<'a> {
    pub(crate) scope: Scope,
    pub(crate) publisher: &'a str,
}

impl InventoryBinding<'_> {
    fn authorized(self) -> Result<Scope, StatusCode> {
        if self.publisher != INVENTORY
            || self.scope.tenant_id.is_nil()
            || self.scope.organization_id.is_nil()
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(self.scope)
    }

    fn event(
        self,
        subject: &str,
        headers: &WireHeaders,
        bytes: &[u8],
    ) -> Result<Envelope<Netted>, StatusCode> {
        let scope = self.authorized()?;
        if bytes.len() > MAX_BODY_BYTES || self::subject(scope).as_deref().ok() != Some(subject) {
            return Err(INVALID);
        }
        let event = Envelope::<Netted>::decode(subject, headers, bytes).map_err(|_| INVALID)?;
        if event.source_service != self.publisher
            || event.tenant_id != Some(scope.tenant_id)
            || event.organization_id != Some(scope.organization_id)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if event.causation_id.is_none()
            || event
                .actor
                .as_ref()
                .and_then(|actor| canonical_uuid(&actor.id))
                .is_none()
        {
            return Err(INVALID);
        }
        Ok(event)
    }
}

pub(crate) struct Admission<'a> {
    pub(crate) db: &'a Database,
    pub(crate) guard: &'a WriteGuard,
}

impl Admission<'_> {
    pub(crate) async fn register(
        &self,
        binding: InventoryBinding<'_>,
        subject: &str,
        headers: &WireHeaders,
        bytes: &[u8],
    ) -> Result<(), StatusCode> {
        let event = binding.event(subject, headers, bytes)?;
        let scope = binding.scope;
        let deadline = Instant::now() + SAVE_TIMEOUT;
        self.guard
            .write(
                (scope, event.payload.plan_id),
                deadline,
                UNAVAILABLE,
                &(self.db, scope, &event),
                |&(db, scope, event), session| {
                    Box::pin(Self::register_in(db, scope, event, session))
                },
            )
            .await
    }

    async fn register_in(
        db: &Database,
        scope: Scope,
        event: &Envelope<Netted>,
        session: &mut ClientSession,
    ) -> Result<(), WriteError> {
        let plans = db.collection::<Document>(DRAFTS);
        let inbox = db.collection::<Document>(INBOX);
        let plan_id = event.payload.plan_id;
        let plan_key = scoped_plan(scope, plan_id);
        let message_key = scoped_key(scope, "messageId", event.message_id);
        let body = serde_json::to_string(event).map_err(|_| WriteError::Rule(UNAVAILABLE))?;
        let plan = plans
            .find_one(doc! {"_id": &plan_key})
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?;
        let receipt = inbox
            .find_one(doc! {"_id": &message_key})
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?;
        if let Some(record) = plan {
            if record.get_str("planningPath") != Ok(EXACT_PATH)
                || record.get_i32("schemaVersion") != Ok(2)
                || record.get_str("exactNetted") != Ok(body.as_str())
            {
                return Err(WriteError::Rule(CONFLICT));
            }
            return if receipt.is_some_and(|receipt| {
                receipt.get_i32("schemaVersion") == Ok(2)
                    && receipt.get_str("planId") == Ok(plan_id.to_string().as_str())
            }) {
                Ok(())
            } else {
                Err(WriteError::Rule(UNAVAILABLE))
            };
        }
        if receipt.is_some() {
            return Err(WriteError::Rule(CONFLICT));
        }
        let actor = event.actor.as_ref().ok_or(WriteError::Rule(INVALID))?;
        let causation = event.causation_id.ok_or(WriteError::Rule(INVALID))?;
        plans
            .insert_one(doc! {
                "_id": plan_key, "planningPath": EXACT_PATH, "schemaVersion": 2, "exactNetted": body,
            })
            .session(&mut *session)
            .await
            .map_err(insert_error)?;
        // Keep the shared inbox receipt shape readable by the v1 consumer:
        // schema 2 compares unequal to v1 even on a reused message ID.
        inbox
            .insert_one(doc! {
                "_id": message_key, "planId": plan_id.to_string(), "schemaVersion": 2,
                "origin": {
                    "actorId": &actor.id, "actorKind": &actor.kind,
                    "correlationId": event.correlation_id.to_string(), "causationId": causation.to_string(),
                    "timestamp": &event.timestamp, "serviceVersion": event.service_version.to_string(),
                },
            })
            .session(session)
            .await
            .map_err(insert_error)?;
        Ok(())
    }
}

#[cfg(test)]
impl Store {
    pub(super) async fn register_buy(
        &self,
        binding: InventoryBinding<'_>,
        requested: (Uuid, Uuid),
        bytes: &[u8],
    ) -> Result<(), StatusCode> {
        let scope = binding.authorized()?;
        if bytes.len() > MAX_BODY_BYTES {
            return Err(INVALID);
        }
        let JsonObject(evidence): JsonObject<AllocationEvidence> =
            serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        if evidence.tenant_id != scope.tenant_id
            || evidence.organization_id != scope.organization_id
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let allocation = evidence.allocation;
        if evidence.schema_version != 1
            || requested != (allocation.plan_id, allocation.allocation_id)
        {
            return Err(INVALID);
        }
        allocation.check().map_err(|_| INVALID)?;
        let deadline = Instant::now() + SAVE_TIMEOUT;
        tokio::time::timeout_at(
            deadline,
            self.guard.write(
                (scope, allocation.plan_id),
                deadline,
                UNAVAILABLE,
                &(self, scope, &allocation),
                |&(store, scope, allocation), session| {
                    Box::pin(store.register_buy_in(scope, allocation, session))
                },
            ),
        )
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    async fn register_buy_in(
        &self,
        scope: Scope,
        allocation: &crate::supplier_quotes::exact_order::issue::Allocation,
        session: &mut ClientSession,
    ) -> Result<(), WriteError> {
        let plan = self
            .collection(DRAFTS)
            .find_one(doc! {"_id": scoped_plan(scope, allocation.plan_id)})
            .max_time(DB_TIMEOUT)
            .session(&mut *session)
            .await?
            .ok_or(WriteError::Rule(StatusCode::NOT_FOUND))?;
        if plan.get_str("planningPath") != Ok(EXACT_PATH) || plan.get_i32("schemaVersion") != Ok(2)
        {
            return Err(WriteError::Rule(CONFLICT));
        }
        let event: Envelope<Netted> = serde_json::from_str(
            plan.get_str("exactNetted")
                .map_err(|_| WriteError::Rule(UNAVAILABLE))?,
        )
        .map_err(|_| WriteError::Rule(UNAVAILABLE))?;
        if event.payload.plan_id != allocation.plan_id
            || event.tenant_id != Some(scope.tenant_id)
            || event.organization_id != Some(scope.organization_id)
        {
            return Err(WriteError::Rule(UNAVAILABLE));
        }
        let row = event
            .payload
            .demand_rows
            .iter()
            .find(|row| row.demand_id == allocation.demand_id)
            .ok_or(WriteError::Rule(INVALID))?;
        if !allocation.matches_demand(
            (&row.sku, row.revision.as_deref()),
            row.article_id,
            row.unit_roles_revision,
            &row.stock_increment,
            &row.net_shortage_stock,
        ) {
            return Err(WriteError::Rule(INVALID));
        }
        self.persist_allocation(scope, allocation, session).await
    }
}
