//! The exact outbox is separate from the live v1 relay.

use super::{Line, allocation_evidence};
use crate::{
    material_plan::{
        CONFLICT, PlanPath, UNAVAILABLE, admitted_path,
        exact::{
            Demand, Plan, Quantity,
            saved::{Basis, Sourcing, View, read},
        },
        handoff::{Handoff, MAX_PAYLOAD, SEND, envelope, sales_correlation},
        key, plans,
    },
    query::{Inventory, authorize},
};
use axum::http::{HeaderMap, StatusCode};
use erp4us_identity::Scope;
use erp4us_messaging::{Contract, Delivery, Envelope, Error, Kind, Layer, Route};
use mongodb::{
    bson::{self, Document, doc},
    options::{ReadConcern, WriteConcern},
};
use serde::Serialize;
use uuid::Uuid;

impl Contract for Plan {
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
    const DELIVERY: Delivery = Delivery::JetStream("ERP4US_BUSINESS_EVENTS_V2");

    fn validate(&self) -> Result<(), Error> {
        self.valid()
            .then_some(())
            .ok_or(Error::InvalidEnvelope("exact plan shortage"))
    }
}

fn project(saved: &View) -> Result<Plan, StatusCode> {
    let Basis::Material { bom, .. } = &saved.evidence.basis else {
        return Err(CONFLICT);
    };
    if !saved
        .allocations
        .iter()
        .any(|allocation| matches!(allocation.intent.sourcing, Sourcing::Buy { .. }))
    {
        return Err(CONFLICT);
    }
    let demand_rows = saved
        .evidence
        .leaves
        .iter()
        .filter_map(|leaf| {
            Some(Demand {
                demand_id: leaf.demand_id?,
                sku: leaf.sku.clone(),
                revision: leaf.revision.clone(),
                net_shortage_stock: leaf.net_shortage_stock.clone(),
                stock_increment: leaf.stock_increment.clone(),
                article_id: leaf.article_id,
                unit_roles_revision: leaf.unit_roles_revision,
            })
        })
        .collect();
    Ok(Plan {
        plan_id: saved.plan_id,
        order_id: saved.order_id,
        line_id: saved.line_id,
        bom: bom.clone(),
        demand_rows,
    })
}

fn pending(
    row: &Document,
    scope: Scope,
    saved: &View,
    payload: &Plan,
) -> Result<Handoff, StatusCode> {
    let handoff: Handoff = bson::from_document(
        row.get_document("exactHandoff")
            .map_err(|_| UNAVAILABLE)?
            .clone(),
    )
    .map_err(|_| UNAVAILABLE)?;
    if !handoff.pending || handoff.envelope.len() > MAX_PAYLOAD {
        return Err(UNAVAILABLE);
    }
    let event: Envelope<Plan> = serde_json::from_str(&handoff.envelope).map_err(|_| UNAVAILABLE)?;
    event.validate().map_err(|_| UNAVAILABLE)?;
    if event.message_id != handoff.event_id
        || event.source_service != "erp4us.inventory"
        || event.tenant_id != Some(scope.tenant)
        || event.organization_id != Some(scope.organization)
        || event.causation_id != Some(saved.evidence.source_event_id)
        || event.payload != *payload
    {
        return Err(UNAVAILABLE);
    }
    Ok(handoff)
}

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
        return pending(&row, scope, &saved, &payload);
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
    pending(&winner, scope, &saved, &event.payload)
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
