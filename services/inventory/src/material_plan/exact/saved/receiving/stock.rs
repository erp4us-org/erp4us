use super::{Binding, Lot, Progress, Quantity, Reject, VERSION, field, quantity, record};
pub(super) use crate::exact_stock::Balance;
use crate::values::StockQuantity;
use crate::{
    material_plan::{PlanPath, admitted_path, key, plans},
    stock_admission::{Denied, exact},
    stock_identity::CatalogStock,
};
use mongodb::{
    ClientSession, Database,
    bson::{Document, doc},
    error::{Error, Result},
};
use std::time::Duration;

const BALANCES: &str = "balances";
pub(super) const MOVEMENTS: &str = "stock_movements";

pub(super) fn read_balance(
    row: &Document,
    stock: &CatalogStock<'_>,
    increment: &Quantity,
) -> Result<Balance> {
    Balance::read(row, stock)
        .filter(|balance| &balance.increment == increment)
        .ok_or_else(|| Error::custom(Reject::InvalidState))
}

pub(super) async fn increase(
    db: &Database,
    stock: &CatalogStock<'_>,
    lot: &Lot,
    progress: &Progress,
    session: &mut ClientSession,
) -> Result<Balance> {
    let increment = &lot.binding.source.conversion.stock_increment;
    let fresh = exact::lock(db, stock, increment.unit.as_str(), session).await?;
    let balances = db.collection::<Document>(BALANCES);
    let id = stock.balance_id();
    let invalid = || Error::custom(Reject::InvalidState);
    let mut balance = if fresh {
        let checked_plan = checked_zero_coverage_plan(db, stock, lot, session).await?;
        exact::prove_empty(db, stock, checked_plan.as_ref(), session).await?;
        let zero = quantity(0, increment.unit.as_str()).ok_or_else(invalid)?;
        Balance {
            on_hand: zero.clone(),
            available: zero,
            increment: increment.clone(),
        }
    } else {
        let row = balances
            .find_one(doc! {"_id": &id})
            .session(&mut *session)
            .await?
            .ok_or_else(invalid)?;
        read_balance(&row, stock, increment)?
    };
    let delta = lot.stock.on_increment(increment).ok_or_else(invalid)?;
    let physical = balance
        .on_hand
        .on_increment(increment)
        .ok_or_else(invalid)?
        + delta;
    let available = balance
        .available
        .on_increment(increment)
        .ok_or_else(invalid)?;
    let held = progress.held.on_increment(increment).ok_or_else(invalid)?;
    if physical < available + held {
        return Err(invalid());
    }
    balance.on_hand = quantity(physical, increment.unit.as_str()).ok_or_else(invalid)?;
    let row = balance.document(&id)?;
    if fresh {
        balances.insert_one(row).session(session).await?;
    } else {
        balances
            .replace_one(doc! {"_id": id}, row)
            .session(session)
            .await?;
    }
    Ok(balance)
}

// The bound exact plan is itself a commitment record. Exclude only that
// checked plan, and only when it holds no opening stock for this destination.
async fn checked_zero_coverage_plan(
    db: &Database,
    stock: &CatalogStock<'_>,
    lot: &Lot,
    session: &mut ClientSession,
) -> Result<Option<Document>> {
    let binding = &lot.binding;
    let scope = erp4us_identity::Scope {
        tenant: stock.tenant,
        organization: stock.organization,
        actor: lot.actor,
    };
    let denied = || Error::custom(Denied::HistoricalStock);
    let id = key(scope, binding.sales_order, binding.sales_line).map_err(|_| denied())?;
    let Some(row) = plans(db)
        .find_one(doc! {"_id": &id})
        .max_time(Duration::from_secs(2))
        .session(session)
        .await?
    else {
        // The isolated #414 fixture has no saved plan.
        return Ok(None);
    };
    admitted_path(&row, PlanPath::Exact).map_err(|_| denied())?;
    let plan =
        super::super::read(&row, binding.sales_order, binding.sales_line).map_err(|_| denied())?;
    if Binding::checked(
        &plan,
        binding.plan,
        binding.purchase_order,
        binding.source.clone(),
    )
    .as_ref()
        != Some(binding)
        || plan.evidence.leaves.iter().any(|leaf| {
            leaf.sku == stock.sku
                && leaf.revision.as_deref() == stock.revision
                && leaf.covered_stock.on_increment(&leaf.stock_increment) != Some(0)
        })
    {
        return Err(denied());
    }
    Ok(Some(id))
}

pub(super) fn movement_id(stock: &CatalogStock<'_>, lot: &Lot) -> Document {
    doc! {"stock": stock.balance_id(), "kind": "purchase-receipt", "receiptId": lot.request.receipt.to_string()}
}

fn movement(stock: &CatalogStock<'_>, lot: &Lot) -> Result<Document> {
    Ok(doc! {
        "_id": movement_id(stock, lot), "schemaVersion": VERSION,
        "actor": lot.actor.to_string(), "sequence": lot.sequence,
        "planId": lot.binding.plan.to_string(), "demandId": lot.binding.source.demand_id.to_string(),
        "allocationId": lot.request.allocation.to_string(), "purchaseOrderId": lot.request.order.to_string(),
        "purchaseLineId": lot.request.line.to_string(), "exactDelta": record(&lot.stock)?,
    })
}

pub(super) fn read_movement(
    row: &Document,
    stock: &CatalogStock<'_>,
    lot: &Lot,
) -> Result<Quantity> {
    if row != &movement(stock, lot)? {
        return Err(Error::custom(Reject::InvalidState));
    }
    field(row, "exactDelta")
}

pub(super) async fn insert_movement(
    db: &Database,
    stock: &CatalogStock<'_>,
    lot: &Lot,
    session: &mut ClientSession,
) -> Result<()> {
    db.collection::<Document>(MOVEMENTS)
        .insert_one(movement(stock, lot)?)
        .session(session)
        .await?;
    Ok(())
}
