use super::{
    super::relay::{checked_handoff, project},
    Line, allocation_evidence,
};
use crate::{
    material_plan::{
        CONFLICT, PlanPath, UNAVAILABLE, admitted_path,
        exact::{
            Quantity,
            saved::{Sourcing, read},
        },
        handoff::{Handoff, MAX_PAYLOAD, SEND, envelope, sales_correlation},
        key, plans,
    },
    query::{Inventory, authorize},
};
use axum::http::{HeaderMap, StatusCode};
use mongodb::{
    bson::{self, doc},
    options::{ReadConcern, WriteConcern},
};
use serde::Serialize;
use uuid::Uuid;

pub(super) async fn prepare(
    state: &Inventory,
    headers: &HeaderMap,
    line: Line,
) -> Result<Handoff, StatusCode> {
    let scope = authorize(&state.auth, headers, SEND)?;
    let id = key(scope, line.order, line.line)?;
    let records = plans(&state.db);
    let filter = doc! {"_id": &id};
    let row = records
        .find_one(filter.clone())
        .read_concern(ReadConcern::majority())
        .await
        .map_err(|_| UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    admitted_path(&row, PlanPath::Exact)?;
    let saved = read(&row, line.order, line.line)?;
    let payload = project(&saved)?;
    if row.contains_key("exactHandoff") {
        return checked_handoff(&row, scope.tenant, scope.organization, &saved, &payload)
            .map(|(handoff, _)| handoff);
    }
    let causation = saved.evidence.source_event_id;
    let correlation = sales_correlation(&state.db, scope, causation).await?;
    let event = envelope(scope, payload, causation, correlation)?;
    let json = serde_json::to_string(&event).map_err(|_| UNAVAILABLE)?;
    if json.len() > MAX_PAYLOAD {
        return Err(CONFLICT);
    }
    let handoff = Handoff {
        event_id: event.message_id,
        pending: true,
        envelope: json,
    };
    // Demand and admitted allocations are immutable. Later allocations do
    // not change the event; only the first authorized sender installs it.
    let record = bson::to_document(&handoff).map_err(|_| UNAVAILABLE)?;
    let outcome = records
        .update_one(
            doc! {"_id": &id, "planningPath": "exact-v2", "schemaVersion": 2,
            "exactSavedPlan.planId": saved.plan_id.to_string(),
            "exactHandoff": {"$exists": false}},
            doc! {"$set": {"exactHandoff": record}},
        )
        .write_concern(WriteConcern::majority())
        .await
        .map_err(|_| UNAVAILABLE)?;
    if outcome.matched_count == 1 {
        return Ok(handoff);
    }
    let winner = records
        .find_one(filter)
        .read_concern(ReadConcern::majority())
        .await
        .map_err(|_| UNAVAILABLE)?
        .ok_or(UNAVAILABLE)?;
    admitted_path(&winner, PlanPath::Exact)?;
    checked_handoff(
        &winner,
        scope.tenant,
        scope.organization,
        &saved,
        &event.payload,
    )
    .map(|(handoff, _)| handoff)
}

#[derive(Serialize)]
struct AllocationEvidence {
    schema_version: u32,
    tenant_id: Uuid,
    organization_id: Uuid,
    allocation: BuyAllocation,
}

#[derive(Serialize)]
struct BuyAllocation {
    plan_id: Uuid,
    allocation_id: Uuid,
    demand_id: Uuid,
    supplier_id: Uuid,
    sku: String,
    revision: Option<String>,
    ordered_purchase: Quantity,
    ordered_stock: Quantity,
    conversion: Conversion,
}

#[derive(Serialize)]
struct Conversion {
    kind: &'static str,
    article_id: Uuid,
    unit_roles_revision: i32,
    purchase_increment: Quantity,
    stock_increment: Quantity,
    from: Quantity,
    to: Quantity,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule_revision: Option<i32>,
}

pub(super) async fn buy_evidence(
    state: &Inventory,
    headers: &HeaderMap,
    line: Line,
    plan_id: Uuid,
    allocation_id: Uuid,
) -> Result<Vec<u8>, StatusCode> {
    let scope = authorize(&state.auth, headers, crate::material_plan::READ)?;
    let (allocation, leaf) =
        allocation_evidence(state, headers, line, plan_id, allocation_id).await?;
    let Sourcing::Buy {
        supplier_id,
        purchase,
        purchase_increment,
        pack,
    } = allocation.intent.sourcing
    else {
        return Err(StatusCode::NOT_FOUND);
    };
    let from = Quantity {
        value: "1".into(),
        unit: purchase.unit.clone(),
    };
    let conversion = Conversion {
        kind: if pack.is_some() {
            "fixed-pack"
        } else {
            "inherited"
        },
        article_id: leaf.article_id,
        unit_roles_revision: leaf.unit_roles_revision,
        purchase_increment,
        stock_increment: leaf.stock_increment,
        to: pack
            .as_ref()
            .map_or_else(|| from.clone(), |pack| pack.stock_per_pack.clone()),
        from,
        rule_id: pack.as_ref().map(|pack| pack.rule_id),
        rule_revision: pack.map(|pack| pack.rule_revision),
    };
    serde_json::to_vec(&AllocationEvidence {
        schema_version: 1,
        tenant_id: scope.tenant,
        organization_id: scope.organization,
        allocation: BuyAllocation {
            plan_id,
            allocation_id,
            demand_id: allocation.intent.demand_id,
            supplier_id,
            sku: leaf.sku,
            revision: leaf.revision,
            ordered_purchase: purchase,
            ordered_stock: allocation.intent.allocated_stock,
            conversion,
        },
    })
    .map_err(|_| UNAVAILABLE)
}
