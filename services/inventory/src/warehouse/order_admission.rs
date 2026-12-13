//! A located admission owns the same scoped Sales line key as a legacy
//! reservation. Only one representation can claim that line.
mod sales;
pub(super) mod settlement;
#[cfg(test)]
mod fulfillment;

use super::{Reject, stock, store};
use crate::{consumer::ConfirmedOrder, line_key, netting::Item, preview, stock_admission};
use erp4us_identity::Scope;
use erp4us_messaging::Envelope;
use futures_util::FutureExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, DateTime, Document, doc},
    error::{Error, Result},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) use sales::{read_confirmed, sales_peer};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    pub warehouse_id: Uuid,
    pub expected_warehouse_revision: i32,
    pub expected_order_revision: u32,
}

pub(crate) struct ConfirmedLine {
    pub order_id: Uuid,
    pub line_id: Uuid,
    pub order_revision: u32,
    pub confirmation_event_id: Uuid,
    pub item: Item,
    pub requested: i32,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Admission {
    order_id: Uuid,
    line_id: Uuid,
    order_revision: u32,
    confirmation_event_id: Uuid,
    warehouse_id: Uuid,
    warehouse_revision: i32,
    sku: String,
    product_revision: String,
    unit: String,
    requested: String,
    allocated: String,
    shortage: String,
    commitments: Vec<Commitment>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Commitment {
    location_id: Uuid,
    quantity: String,
}

fn key(scope: Scope, order: Uuid, line: Uuid) -> Document {
    line_key(
        &preview::scoped(scope.tenant, scope.organization),
        order,
        line,
    )
}

fn admission(row: &Document) -> Result<Option<Admission>> {
    row.get("locatedAdmission")
        .cloned()
        .map(bson::from_bson)
        .transpose()
        .map_err(Error::custom)
}

fn replay(row: &Document, scope: Scope, command: &Command) -> Result<Admission> {
    let result = admission(row)?.ok_or_else(|| Error::custom(Reject::Conflict))?;
    if row.get_str("actor") != Ok(scope.actor.to_string().as_str())
        || result.warehouse_id != command.warehouse_id
        || result.warehouse_revision != command.expected_warehouse_revision
        || result.order_revision != command.expected_order_revision
    {
        return Err(Error::custom(Reject::Conflict));
    }
    Ok(result)
}

pub(super) async fn lookup(
    db: &Database,
    scope: Scope,
    order: Uuid,
    line: Uuid,
    command: Option<&Command>,
) -> Result<Option<Admission>> {
    let row = preview::reservations(db)
        .find_one(doc! {"_id": key(scope, order, line)})
        .await?;
    match (row, command) {
        (Some(row), None) => admission(&row),
        (Some(row), Some(command))
            if row.contains_key("locatedAdmission")
                && row.get_str("actor") == Ok(scope.actor.to_string().as_str()) =>
        {
            replay(&row, scope, command).map(Some)
        }
        // A caller without Sales read access must not be able to probe whether
        // someone else already admitted this line. Check with Sales first.
        _ => Ok(None),
    }
}

pub(crate) fn matches_confirmation(
    row: &Document,
    event: &Envelope<ConfirmedOrder>,
) -> Result<Option<bool>> {
    Ok(admission(row)?.map(|result| {
        result.confirmation_event_id == event.message_id
            && result.sku == event.payload.sku
            && result.product_revision == event.payload.product_revision
            && Some(result.requested) == event.payload.quantity().map(|n| n.to_string())
    }))
}

pub(super) async fn admit(
    db: &Database,
    scope: Scope,
    command: Command,
    line: ConfirmedLine,
) -> Result<(Admission, bool)> {
    stock_admission::transaction(db, (db, scope, command, line), |session, ctx| {
        admit_once(session, ctx).boxed()
    })
    .await
}

async fn admit_once(
    session: &mut ClientSession,
    (db, scope, command, line): &(&Database, Scope, Command, ConfirmedLine),
) -> Result<(Admission, bool)> {
    let reservations = preview::reservations(db);
    let key = key(*scope, line.order_id, line.line_id);
    if let Some(row) = reservations
        .find_one(doc! {"_id": &key})
        .session(&mut *session)
        .await?
    {
        return Ok((replay(&row, *scope, command)?, false));
    }
    let warehouse = command.warehouse_id;
    let layout = store::load_for_update(db, &store::key(*scope, warehouse), session).await?;
    if !layout.warehouse.active || layout.warehouse.revision != command.expected_warehouse_revision
    {
        return Err(Error::custom(Reject::Conflict));
    }
    let product_revision = line
        .item
        .revision
        .clone()
        .ok_or_else(|| Error::custom(Reject::Invalid))?;
    let stock = stock::stock_key(*scope, warehouse, &line.item);
    stock_admission::legacy(db, &stock.balance_id(), session)
        .await
        .map_err(|error| {
            if error.get_custom::<stock_admission::Denied>()
                == Some(&stock_admission::Denied::IncompatibleRepresentation)
            {
                Error::custom(Reject::Conflict)
            } else {
                error
            }
        })?;
    let mut locations = layout.locations;
    locations.sort_unstable_by(|a, b| a.code.cmp(&b.code));
    let mut shortage = line.requested;
    let mut commitments = Vec::new();
    for location in locations.into_iter().filter(|location| location.active) {
        if shortage == 0 {
            break;
        }
        let bucket = stock.located_balance_id(location.id);
        let quantity = stock::hold(db, session, &bucket, shortage).await?;
        if quantity > 0 {
            shortage -= quantity;
            commitments.push(Commitment {
                location_id: location.id,
                quantity: quantity.to_string(),
            });
        }
    }
    let result = Admission {
        order_id: line.order_id,
        line_id: line.line_id,
        order_revision: line.order_revision,
        confirmation_event_id: line.confirmation_event_id,
        warehouse_id: warehouse,
        warehouse_revision: layout.warehouse.revision,
        sku: line.item.sku.clone(),
        product_revision,
        unit: "EA".into(),
        requested: line.requested.to_string(),
        allocated: (line.requested - shortage).to_string(),
        shortage: shortage.to_string(),
        commitments,
    };
    // Keep this row out of legacy reads and posting paths, which require
    // sourceEventId and the legacy stock/reserved/outstanding fields.
    reservations
        .insert_one(doc! {
            "_id": key,
            "locatedAdmission": bson::to_document(&result).map_err(Error::custom)?,
            "actor": scope.actor.to_string(), "createdAt": DateTime::now(), "schemaVersion": 1,
        })
        .session(session)
        .await
        .map_err(stock_admission::retry_first_write)?;
    Ok((result, true))
}
