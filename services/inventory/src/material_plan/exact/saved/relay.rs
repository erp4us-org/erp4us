use super::{Basis, Sourcing, View, read};
use crate::{
    material_plan::{
        CONFLICT, PlanPath, UNAVAILABLE, admitted_path,
        exact::{Demand, Plan},
        handoff::{DEADLINE, Handoff, MAX_PAYLOAD, SOURCE, poll},
        plans,
    },
    preview,
};
use axum::http::StatusCode;
use erp4us_messaging::{
    ConnectOptions, Connection, Contract, Delivery, Envelope, Error, JetStream, Kind, Layer, Route,
};
use mongodb::{
    Database, IndexModel,
    bson::{self, DateTime, Document, doc},
    options::{IndexOptions, ReadConcern, WriteConcern},
};
use std::{io, time::Duration};
use tokio::time::timeout;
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

pub(super) fn project(saved: &View) -> Result<Plan, StatusCode> {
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

pub(super) fn checked_handoff(
    row: &Document,
    tenant: Uuid,
    organization: Uuid,
    saved: &View,
    payload: &Plan,
) -> Result<(Handoff, Envelope<Plan>), StatusCode> {
    let handoff: Handoff = bson::from_document(
        row.get_document("exactHandoff")
            .map_err(|_| UNAVAILABLE)?
            .clone(),
    )
    .map_err(|_| UNAVAILABLE)?;
    if handoff.envelope.len() > MAX_PAYLOAD {
        return Err(UNAVAILABLE);
    }
    let event: Envelope<Plan> = serde_json::from_str(&handoff.envelope).map_err(|_| UNAVAILABLE)?;
    event.validate().map_err(|_| UNAVAILABLE)?;
    // The pinned SDK encodes the typed envelope on publish. Only accept the
    // canonical encoding installed by the owner so the transmitted bytes match.
    if event.message_id != handoff.event_id
        || event.source_service != SOURCE
        || event.tenant_id != Some(tenant)
        || event.organization_id != Some(organization)
        || event.causation_id != Some(saved.evidence.source_event_id)
        || event.payload != *payload
        || serde_json::to_string(&event).map_err(|_| UNAVAILABLE)? != handoff.envelope
    {
        return Err(UNAVAILABLE);
    }
    Ok((handoff, event))
}

pub(super) async fn publish_next(
    db: &Database,
    broker: &JetStream,
    tenant: Uuid,
    organization: Uuid,
) -> Result<bool, &'static str> {
    let rows = plans(db);
    let Some(row) = rows
        .find_one(doc! {
            "_id.tenantId": tenant.to_string(), "_id.organizationId": organization.to_string(),
            "planningPath": "exact-v2", "exactHandoff.pending": true,
        })
        .sort(doc! {"exactHandoff.event_id": 1})
        .read_concern(ReadConcern::majority())
        .max_time(DEADLINE)
        .await
        .map_err(|_| "read")?
    else {
        return Ok(false);
    };
    let id = row.get_document("_id").map_err(|_| "identity")?;
    let line_id = |field| {
        id.get_str(field)
            .ok()
            .and_then(|value| Uuid::try_parse(value).ok())
            .ok_or("identity")
    };
    admitted_path(&row, PlanPath::Exact).map_err(|_| "decode")?;
    let saved = read(&row, line_id("orderId")?, line_id("lineId")?).map_err(|_| "decode")?;
    let payload = project(&saved).map_err(|_| "projection")?;
    let (pending, event) =
        checked_handoff(&row, tenant, organization, &saved, &payload).map_err(|_| "envelope")?;
    timeout(DEADLINE, broker.publish(&event))
        .await
        .map_err(|_| "timeout")?
        .map_err(|_| "ack")?;
    rows.update_one(doc! {
        "_id": id, "planningPath": "exact-v2", "schemaVersion": 2,
        "exactHandoff.event_id": pending.event_id.to_string(), "exactHandoff.pending": true,
        "exactHandoff.envelope": &pending.envelope,
    }, doc! {"$set": {"exactHandoff.pending": false, "exactHandoff.published_at": DateTime::now()}})
        .write_concern(WriteConcern::majority())
        .await.map_err(|_| "mark")?;
    Ok(true)
}

pub(crate) async fn run() -> io::Result<()> {
    let tenant = preview::uuid_env("INVENTORY_TENANT_ID")?;
    let organization = preview::uuid_env("INVENTORY_ORGANIZATION_ID")?;
    let db = preview::open().await?;
    let broker = Connection::connect(
        &preview::required("NATS_URL")?,
        ConnectOptions::with_user_and_password(
            "inventory_exact_plan_relay".into(),
            preview::required("NATS_PASSWORD")?,
        )
        .custom_inbox_prefix("_INBOX.inventory_exact_plan_relay")
        .connection_timeout(Duration::from_secs(2))
        .retry_on_initial_connect(),
    )
    .await
    .map_err(|_| io::Error::other("Could not initialize Inventory exact plan relay"))?;
    let jetstream = broker.jetstream(DEADLINE);
    plans(&db)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"_id.tenantId": 1, "_id.organizationId": 1, "exactHandoff.event_id": 1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"planningPath": "exact-v2", "exactHandoff.pending": true},
                        )
                        .build(),
                )
                .build(),
        )
        .await
        .map_err(|_| io::Error::other("Could not initialize Inventory exact plan outbox index"))?;
    poll(async || publish_next(&db, &jetstream, tenant, organization).await).await
}
