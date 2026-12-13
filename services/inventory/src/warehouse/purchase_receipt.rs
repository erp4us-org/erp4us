//! Bin effects of a verified lot, inside Inventory's existing receipt transaction.

pub(crate) use super::stock::CountState;
use super::{Reject, stock, store};
use crate::netting::Item;
use erp4us_identity::Scope;
use mongodb::{
    ClientSession, Database,
    bson::Document,
    error::{Error, Result},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) enum Denied {
    Missing,
    Unavailable,
}

pub(crate) struct LockedBin(Document);

fn active_location(layout: &super::Layout, warehouse: Uuid, location: Uuid) -> Result<()> {
    if layout.warehouse.id != warehouse {
        return Err(Error::custom("Mismatched warehouse layout"));
    }
    let bin = layout.location(location).map_err(Error::custom)?;
    if !layout.warehouse.active || !bin.active {
        return Err(Error::custom(Reject::Conflict));
    }
    Ok(())
}

pub(crate) fn denial(error: &mongodb::error::Error) -> Option<Denied> {
    match error.get_custom::<Reject>()? {
        Reject::Missing => Some(Denied::Missing),
        Reject::Conflict => Some(Denied::Unavailable),
        Reject::Invalid => None,
    }
}

pub(crate) async fn lock_destination(
    db: &Database,
    session: &mut ClientSession,
    scope: Scope,
    warehouse: Uuid,
    location: Uuid,
    item: &Item,
) -> Result<LockedBin> {
    let layout = store::load_for_update(db, &store::key(scope, warehouse), session).await?;
    active_location(&layout, warehouse, location)?;
    Ok(LockedBin(
        stock::stock_key(scope, warehouse, item).located_balance_id(location),
    ))
}

#[cfg(any(test, feature = "preview-execution-proof"))]
pub(crate) async fn observe_held(
    db: &Database,
    session: &mut ClientSession,
    scope: Scope,
    warehouse: Uuid,
    item: &Item,
    quantities: &std::collections::BTreeMap<Uuid, i32>,
) -> Result<()> {
    if quantities.is_empty() {
        return Ok(());
    }
    let layout = store::snapshot(db, &store::key(scope, warehouse), session)
        .await?
        .ok_or_else(|| Error::custom(Reject::Missing))?;
    let stock = stock::stock_key(scope, warehouse, item);
    for (&location, &pieces) in quantities {
        active_location(&layout, warehouse, location)?;
        let balance = stock::count_state(db, session, &stock.located_balance_id(location)).await?;
        if !balance.is_some_and(|balance| balance.reserved >= pieces) {
            return Err(Error::custom(Reject::Conflict));
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "preview-execution-proof"))]
pub(crate) async fn consume_held(
    db: &Database,
    session: &mut ClientSession,
    scope: Scope,
    warehouse: Uuid,
    item: &Item,
    quantities: &std::collections::BTreeMap<Uuid, i32>,
) -> Result<()> {
    let layout = store::load_for_update(db, &store::key(scope, warehouse), session).await?;
    let stock = stock::stock_key(scope, warehouse, item);
    for (&location, &pieces) in quantities {
        active_location(&layout, warehouse, location)?;
        stock::settle_hold(db, session, &stock.located_balance_id(location), 0, -pieces).await?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BinStock {
    pub(crate) before: Option<CountState>,
    pub(crate) after: CountState,
}

impl BinStock {
    pub(crate) fn matches(&self, pieces: i32) -> bool {
        let (physical, reserved, revision) = match &self.before {
            Some(before)
                if before.physical >= before.reserved
                    && before.reserved >= 0
                    && before.stock_revision >= 0 =>
            {
                (before.physical, before.reserved, before.stock_revision)
            }
            Some(_) => return false,
            None => (0, 0, 0),
        };
        physical.checked_add(pieces) == Some(self.after.physical)
            && reserved.checked_add(pieces) == Some(self.after.reserved)
            && revision.checked_add(1) == Some(self.after.stock_revision)
    }
}

pub(crate) async fn receive(
    db: &Database,
    session: &mut ClientSession,
    locked_bin: &LockedBin,
    quantity: i32,
) -> Result<BinStock> {
    let (before, after) = stock::receive_held(db, session, &locked_bin.0, quantity)
        .await?
        .located_states()?;
    Ok(BinStock { before, after })
}
