//! No HTTP, broker or CLI entry point. The rehearsal provides owner-authored
//! gross and already-covered evidence; it does not reserve or post stock.

use super::{Allocation, Basis, Evidence, Intent, Leaf, MAX_ALLOCATIONS, View, read};
use crate::{
    material_plan::{
        self, CONFLICT, CREATE, Demand, PlanPath, PlanView, UNAVAILABLE, admitted_path,
        claim_reservation, key, planning_status, plans,
    },
    preview,
    query::{Inventory, authorize},
};
use axum::http::{HeaderMap, StatusCode};
use erp4us_identity::Scope;
use futures_util::FutureExt;
use mongodb::{
    Database, IndexModel,
    bson::{self, Document, doc},
    error::{Error, ErrorKind, WriteFailure},
    options::IndexOptions,
};
use uuid::Uuid;

mod handoff;
mod peer;
mod tests;

fn duplicate(error: &Error) -> bool {
    matches!(&*error.kind, ErrorKind::Write(WriteFailure::WriteError(e)) if e.code == 11000)
}

async fn initialize(db: &Database) -> mongodb::error::Result<()> {
    // Both indexes are scoped across plans. A multikey index does not detect
    // repetition inside a single document; View::remaining checks that case.
    for field in [
        "exactSavedPlan.allocations.commandId",
        "exactSavedPlan.allocations.allocationId",
    ] {
        let exists = doc! {field: {"$exists": true}};
        plans(db)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"_id.tenantId": 1, "_id.organizationId": 1, field: 1})
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(exists)
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Line {
    order: Uuid,
    line: Uuid,
}

async fn admit(
    state: &Inventory,
    headers: &HeaderMap,
    line: Line,
    evidence: Evidence,
) -> Result<(Uuid, bool), StatusCode> {
    let scope = authorize(&state.auth, headers, CREATE)?;
    if matches!(evidence.basis, Basis::Material { .. }) {
        authorize(&state.auth, headers, "manufacturing.plan.read")?;
    }
    let id = key(scope, line.order, line.line)?;
    evidence.checked().ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let view = View {
        plan_id: Uuid::new_v4(),
        order_id: line.order,
        line_id: line.line,
        evidence,
        allocations: vec![],
    };
    match persist(&state.db, &id, scope, &view).await {
        // A service-only admission has no reservation row to contend on.
        // Concurrent inserts use the same unique _id; reopen the winner.
        Err(error) if duplicate(&error) => persist(&state.db, &id, scope, &view).await,
        result => result,
    }
    .map_err(planning_status)
}

async fn allocation_evidence(
    state: &Inventory,
    headers: &HeaderMap,
    line: Line,
    plan_id: Uuid,
    allocation_id: Uuid,
) -> Result<(Allocation, Leaf), StatusCode> {
    let view = material_plan::read(state, headers, line.order, line.line, PlanPath::Exact).await?;
    let PlanView::ExactSaved(saved) = view else {
        return Err(UNAVAILABLE);
    };
    if saved.plan_id != plan_id {
        return Err(StatusCode::NOT_FOUND);
    }
    select_allocation(saved, allocation_id)
}

fn select_allocation(saved: View, allocation_id: Uuid) -> Result<(Allocation, Leaf), StatusCode> {
    let allocation = saved
        .allocations
        .into_iter()
        .find(|allocation| allocation.allocation_id == allocation_id)
        .ok_or(StatusCode::NOT_FOUND)?;
    let leaf = saved
        .evidence
        .leaves
        .into_iter()
        .find(|leaf| leaf.demand_id == Some(allocation.intent.demand_id))
        .ok_or(UNAVAILABLE)?;
    Ok((allocation, leaf))
}

async fn persist(
    db: &Database,
    id: &Document,
    scope: Scope,
    candidate: &View,
) -> mongodb::error::Result<(Uuid, bool)> {
    let plans = plans(db);
    let reservations = preview::reservations(db);
    db.client()
        .start_session()
        .await?
        .start_transaction()
        .and_run((&plans, &reservations, id, candidate), |session, ctx| {
            let &(plans, reservations, id, candidate) = &*ctx;
            async move {
                if let Some(record) = plans
                    .find_one(doc! {"_id": id})
                    .session(&mut *session)
                    .await?
                {
                    admitted_path(&record, PlanPath::Exact).map_err(Error::custom)?;
                    let saved = read(&record, candidate.order_id, candidate.line_id)
                        .map_err(Error::custom)?;
                    if record.get_str("createdBy") != Ok(scope.actor.to_string().as_str())
                        || saved.evidence != candidate.evidence
                    {
                        return Err(Error::custom(CONFLICT));
                    }
                    return Ok((saved.plan_id, false));
                }
                let row = reservations
                    .find_one(doc! {"_id": id})
                    .session(&mut *session)
                    .await?;
                match &candidate.evidence.basis {
                    Basis::Material {
                        bom,
                        warehouse_id,
                        pieces,
                    } => {
                        let row = row.ok_or_else(|| Error::custom(StatusCode::NOT_FOUND))?;
                        let demand =
                            Demand::read(scope, candidate.order_id, candidate.line_id, &row)
                                .ok_or_else(|| Error::custom(UNAVAILABLE))?;
                        if demand.event != candidate.evidence.source_event_id
                            || demand.root.sku != bom.sku
                            || demand.root.revision.as_ref() != Some(&bom.revision)
                            || demand.pieces != *pieces
                            || demand.warehouse.id != *warehouse_id
                        {
                            return Err(Error::custom(CONFLICT));
                        }
                        claim_reservation(session, reservations, id, &demand, candidate.plan_id)
                            .await?;
                    }
                    Basis::ServiceOnly if row.is_some() => return Err(Error::custom(CONFLICT)),
                    Basis::ServiceOnly => {}
                }
                plans
                    .insert_one(doc! {
                        "_id": id, "schemaVersion": 2, "planningPath": "exact-v2",
                        "createdBy": scope.actor.to_string(),
                        "exactSavedPlan": bson::to_document(candidate).map_err(Error::custom)?,
                    })
                    .session(session)
                    .await?;
                Ok((candidate.plan_id, true))
            }
            .boxed()
        })
        .await
}

async fn allocate(
    state: &Inventory,
    headers: &HeaderMap,
    line: Line,
    plan_id: Uuid,
    command_id: Uuid,
    intent: Intent,
) -> Result<Allocation, StatusCode> {
    // Rehearsal only: no allocation grant is registered. Production
    // admission will need its reviewed operation-specific authority.
    let scope = authorize(&state.auth, headers, CREATE)?;
    let id = key(scope, line.order, line.line)?;
    if plan_id.is_nil() || command_id.is_nil() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let allocation = Allocation {
        allocation_id: Uuid::new_v4(),
        command_id,
        actor_id: scope.actor,
        intent,
    };
    let plans = plans(&state.db);
    state
        .db
        .client()
        .start_session()
        .await
        .map_err(planning_status)?
        .start_transaction()
        .and_run((&plans, &id, &allocation), |session, ctx| {
            let &(plans, id, allocation) = &*ctx;
            async move {
                let record = plans
                    .find_one(doc! {"_id": id})
                    .session(&mut *session)
                    .await?
                    .ok_or_else(|| Error::custom(StatusCode::NOT_FOUND))?;
                admitted_path(&record, PlanPath::Exact).map_err(Error::custom)?;
                let saved = read(&record, line.order, line.line).map_err(Error::custom)?;
                if saved.plan_id != plan_id {
                    return Err(Error::custom(CONFLICT));
                }
                if let Some(previous) = saved
                    .allocations
                    .iter()
                    .find(|previous| previous.command_id == command_id)
                {
                    return if previous.actor_id == scope.actor
                        && previous.intent == allocation.intent
                    {
                        Ok(previous.clone())
                    } else {
                        Err(Error::custom(CONFLICT))
                    };
                }
                let remaining = saved
                    .remaining()
                    .ok_or_else(|| Error::custom(UNAVAILABLE))?;
                let (leaf, budget) = remaining
                    .get(&allocation.intent.demand_id)
                    .ok_or_else(|| Error::custom(StatusCode::NOT_FOUND))?;
                let stock = allocation
                    .intent
                    .checked(leaf)
                    .ok_or_else(|| Error::custom(StatusCode::UNPROCESSABLE_ENTITY))?;
                if stock > *budget || saved.allocations.len() >= MAX_ALLOCATIONS {
                    return Err(Error::custom(CONFLICT));
                }
                // Every allocation spends the same saved-plan document. Mongo
                // retries a write conflict with a fresh budget and command read.
                plans
                    .update_one(
                        doc! {"_id": id},
                        doc! {"$push": {"exactSavedPlan.allocations":
                        bson::to_document(allocation).map_err(Error::custom)?}},
                    )
                    .session(session)
                    .await?;
                Ok(allocation.clone())
            }
            .boxed()
        })
        .await
        .map_err(|error| {
            if duplicate(&error) {
                CONFLICT
            } else {
                planning_status(error)
            }
        })
}
