use super::{
    DB_LIMIT, Failure, PlanRow, PlanRowKey, SalesLine, Step, StockKey, Store, primary, records,
    row_key, sales_key,
    shortage_paths::{PathRead, PreparedPaths},
};
use crate::{material_plan::ALLOCATION_PROOF_FIELD, netting::Item, receipt::Reject};
use mongodb::{
    ClientSession,
    bson::{Bson, Document, doc},
};
use serde::Serialize;
use std::collections::BTreeMap;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const MAX_MATERIALS: usize = 256;
pub(super) const RECEIPT_GUARD: &str = "purchaseReceiptGuard";
pub(super) const ROW_TOKEN: &str = "materialAllocationToken";

struct Proof<'a> {
    epoch: Uuid,
    plan_id: Uuid,
    last: Option<Uuid>,
    rows: &'a Document,
}

fn proof(reservation: &Document) -> Result<Proof<'_>, Reject> {
    let metadata = match reservation.get(ALLOCATION_PROOF_FIELD) {
        None => return Err(Reject::PlanIneligible),
        Some(Bson::Document(metadata)) => metadata,
        Some(_) => return Err(Reject::InvalidState),
    };
    let epoch = records::id(metadata, "epoch")?;
    let plan_id = records::id(metadata, "planId")?;
    let rows = metadata
        .get_document("rows")
        .map_err(|_| Reject::InvalidState)?;
    if metadata.get_i32("schemaVersion") != Ok(1) || rows.len() > MAX_MATERIALS {
        return Err(Reject::InvalidState);
    }
    let last = match (metadata.get("lastReceipt"), reservation.get(RECEIPT_GUARD)) {
        (Some(Bson::Null), None) if rows.is_empty() => None,
        (Some(value), Some(guard)) if value == guard && rows.values().any(|v| v == guard) => {
            Some(records::id(metadata, "lastReceipt")?)
        }
        _ => return Err(Reject::InvalidState),
    };
    Ok(Proof {
        epoch,
        plan_id,
        last,
        rows,
    })
}

/// A legacy writer (or a partially restored row) cannot advance this witness
/// past a gap: the receipt still posts, but its guard invalidates the read.
pub(super) fn can_advance(
    reservation: &Document,
    row: &PlanRowKey,
    previous: Option<&Document>,
) -> bool {
    if row.stock.item.revision.is_some() {
        return false;
    }
    let Ok(proof) = proof(reservation) else {
        return false;
    };
    if proof.plan_id != row.plan {
        return false;
    }
    let sku = &row.stock.item.sku;
    match (proof.rows.get(sku), previous) {
        (None, None) => proof.rows.len() < MAX_MATERIALS,
        (Some(Bson::String(expected)), Some(receipt)) => {
            records::id(proof.rows, sku).is_ok()
                && receipt.get_str(ROW_TOKEN) == Ok(expected.as_str())
        }
        _ => false,
    }
}

#[derive(Serialize)]
pub(in crate::receipt) struct MaterialAllocation {
    order_id: Uuid,
    line_id: Uuid,
    plan_id: Uuid,
    warehouse_id: Uuid,
    product_sku: String,
    product_revision: String,
    allocation_revision: Uuid,
    snapshot_at: String,
    unit: &'static str,
    materials: Vec<MaterialRow>,
}

#[derive(Serialize)]
struct MaterialRow {
    sku: String,
    required: String,
    held: String,
    missing: String,
}

impl Store {
    pub(in crate::receipt) async fn material_allocation(
        &self,
        sales: SalesLine,
        epoch: Uuid,
    ) -> Result<MaterialAllocation, Failure> {
        self.read_snapshot(async |session| {
            self.read_material_allocation(session, sales, epoch)
                .await
                .map(|(view, _)| view)
        })
        .await
    }

    pub(in crate::receipt) async fn shortage_paths(
        &self,
        sales: SalesLine,
        epoch: Uuid,
        sku: String,
        allocation_revision: &str,
    ) -> Result<PathRead, Failure> {
        self.read_snapshot(async |session| {
            let (view, record) = self.read_material_allocation(session, sales, epoch).await?;
            if view.allocation_revision.to_string() != allocation_revision {
                return Ok(PathRead::RevisionChanged);
            }
            let row = view
                .materials
                .iter()
                .find(|row| row.sku == sku)
                .ok_or(Reject::NotFound)?;
            if row.missing == "0" {
                return Ok(PathRead::NoShortage);
            }
            let root = Item {
                sku: view.product_sku,
                revision: Some(view.product_revision),
            };
            let evidence = PreparedPaths::from_record(
                record,
                root,
                view.plan_id,
                view.allocation_revision,
                sku,
            )?;
            Ok(PathRead::Current(evidence))
        })
        .await
    }

    async fn read_material_allocation(
        &self,
        session: &mut ClientSession,
        sales: SalesLine,
        epoch: Uuid,
    ) -> Result<(MaterialAllocation, Document), Step> {
        let selector = doc! {"_id": sales_key(sales)};
        let reservation = self
            .db
            .collection::<Document>("reservations")
            .find_one(selector.clone())
            .max_time(DB_LIMIT)
            .selection_criteria(primary())
            .session(&mut *session)
            .await?
            .ok_or(Reject::NotFound)?;
        let proof = proof(&reservation)?;
        if proof.epoch != epoch {
            return Err(Reject::PlanIneligible.into());
        }
        let record = self
            .db
            .collection::<Document>("material_plans")
            .find_one(selector)
            .max_time(DB_LIMIT)
            .selection_criteria(primary())
            .session(&mut *session)
            .await?
            .ok_or(Reject::InvalidState)?;
        let (plan, plan_id, warehouse_id) = records::plan_header(&record, sales)?;
        if proof.plan_id != plan_id {
            return Err(Reject::InvalidState.into());
        }
        let (root, guard) = records::waiting_guard(plan, sales, plan_id, warehouse_id)?;
        if !records::is_waiting(&reservation, &guard) {
            return Err(Reject::PlanIneligible.into());
        }
        let originals = leaf_rows(plan, sales, plan_id, warehouse_id)?;
        let mut holds = self.received_holds(session, &originals, &proof).await?;
        let materials = originals
            .into_iter()
            .map(|(sku, row)| {
                let held = holds.remove(&sku).unwrap_or(row.original.held);
                MaterialRow {
                    sku,
                    required: row.original.requested.to_string(),
                    held: held.to_string(),
                    missing: (row.original.requested - held).to_string(),
                }
            })
            .collect();
        // Use the replica-set timestamp that all of these reads share, not the
        // web server's response time or the time of the last posted receipt.
        let snapshot = session.snapshot_time().ok_or(Reject::InvalidState)?;
        let snapshot_at = OffsetDateTime::from_unix_timestamp(i64::from(snapshot.time))
            .map_err(|_| Reject::InvalidState)?
            .format(&Rfc3339)
            .map_err(|_| Reject::InvalidState)?;
        let view = MaterialAllocation {
            order_id: sales.order,
            line_id: sales.line,
            plan_id,
            warehouse_id,
            product_sku: root.sku,
            product_revision: root.revision.ok_or(Reject::InvalidState)?,
            allocation_revision: proof.last.unwrap_or(plan_id),
            snapshot_at,
            unit: "EA",
            materials,
        };
        Ok((view, record))
    }

    async fn received_holds(
        &self,
        session: &mut ClientSession,
        originals: &BTreeMap<String, PlanRow>,
        proof: &Proof<'_>,
    ) -> Result<BTreeMap<String, i32>, Step> {
        let mut held = BTreeMap::new();
        if !originals.is_empty() {
            let keys: Vec<_> = originals.values().map(|row| row_key(&row.key)).collect();
            let mut cursor = self
                .db
                .collection::<Document>(super::LINES)
                .find(doc! {"_id": {"$in": keys}})
                .max_time(DB_LIMIT)
                .selection_criteria(primary())
                .session(&mut *session)
                .await?;
            while let Some(record) = cursor.next(&mut *session).await {
                let record = record?;
                let (line, allocation) = records::read_line(&record)?;
                let row = line.binding.row;
                let sku = &row.key.stock.item.sku;
                if originals.get(sku) != Some(&row)
                    || records::id(proof.rows, sku)? != records::id(&record, ROW_TOKEN)?
                    || held.insert(sku.clone(), allocation.held).is_some()
                {
                    return Err(Reject::InvalidState.into());
                }
            }
        }
        if held.len() != proof.rows.len() {
            return Err(Reject::InvalidState.into());
        }
        Ok(held)
    }
}

fn leaf_rows(
    plan: &Document,
    sales: SalesLine,
    plan_id: Uuid,
    warehouse: Uuid,
) -> Result<BTreeMap<String, PlanRow>, Reject> {
    let materials = plan
        .get_array("materials")
        .map_err(|_| Reject::InvalidState)?;
    if materials.len() > MAX_MATERIALS {
        return Err(Reject::InvalidState);
    }
    let mut originals = BTreeMap::new();
    for record in materials {
        let record = record.as_document().ok_or(Reject::InvalidState)?;
        let item = records::item(record)?;
        let sku = item.sku.clone();
        let original = records::material_quantities(record)?;
        if item.revision.is_some()
            || original.requested == 0
            || original.held.checked_add(original.buy) != Some(original.requested)
        {
            return Err(Reject::InvalidState);
        }
        let row = PlanRow {
            key: PlanRowKey {
                sales,
                plan: plan_id,
                stock: StockKey {
                    scope: sales.scope,
                    warehouse,
                    item,
                },
            },
            original,
        };
        if originals.insert(sku, row).is_some() {
            return Err(Reject::InvalidState);
        }
    }
    Ok(originals)
}
