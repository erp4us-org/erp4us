//! Bin effects of a verified lot, inside Inventory's existing receipt transaction.

pub(crate) use super::stock::CountState;
use super::{Reject, stock, store};
use crate::netting::Item;
use erp4us_identity::Scope;
use mongodb::{ClientSession, Database, bson::Document, error::Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) enum Denied {
    Missing,
    Unavailable,
}

pub(crate) struct LockedBin(Document);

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
    let bin = layout
        .location(location)
        .map_err(mongodb::error::Error::custom)?;
    if !layout.warehouse.active || !bin.active {
        return Err(mongodb::error::Error::custom(Reject::Conflict));
    }
    Ok(LockedBin(
        stock::stock_key(scope, warehouse, item).located_balance_id(location),
    ))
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
