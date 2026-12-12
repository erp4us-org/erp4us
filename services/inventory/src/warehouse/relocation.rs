//! Atomic transfers of located stock between two warehouses of one scope.
//! Holds, the unlocated pool and ownership stay untouched: only free
//! physical stock moves from one bin to another.
use super::{Reject, stock, store};
use crate::{netting::Item, stock_admission};
use erp4us_identity::Scope;
use futures_util::FutureExt;
use mongodb::{
    ClientSession, Database,
    bson::{DateTime, doc},
    error::{Error, Result},
};
use uuid::Uuid;

pub(super) struct Site {
    pub warehouse: Uuid,
    pub location: Uuid,
    pub expected_revision: i32,
}

pub(super) struct Relocation {
    pub movement_id: Uuid,
    pub source: Site,
    pub destination: Site,
    pub item: Item,
    pub quantity: i32,
    pub business_reference: String,
}

pub(super) async fn post(
    db: &Database,
    scope: Scope,
    command: Relocation,
) -> Result<(stock::Posted, bool)> {
    let movement_id = command.movement_id;
    let created =
        stock_admission::transaction(db, (db, scope, command), |session, (db, scope, command)| {
            post_once(db, session, *scope, command).boxed()
        })
        .await?;
    Ok((stock::Posted { movement_id }, created))
}

async fn post_once(
    db: &Database,
    session: &mut ClientSession,
    scope: Scope,
    command: &Relocation,
) -> Result<bool> {
    let (from, to) = (&command.source, &command.destination);
    let source_key = store::key(scope, from.warehouse);
    let destination_key = store::key(scope, to.warehouse);
    // Both warehouse fences are taken in one global order.
    let (source_layout, destination_layout) = if from.warehouse < to.warehouse {
        let source = store::load_for_update(db, &source_key, session).await?;
        (
            source,
            store::load_for_update(db, &destination_key, session).await?,
        )
    } else {
        let destination = store::load_for_update(db, &destination_key, session).await?;
        (
            store::load_for_update(db, &source_key, session).await?,
            destination,
        )
    };
    let from_stock = stock::stock_key(scope, from.warehouse, &command.item);
    let to_stock = stock::stock_key(scope, to.warehouse, &command.item);
    let intent = doc! {
        "source": from_stock.located_balance_id(from.location),
        "destination": to_stock.located_balance_id(to.location),
        "quantity": command.quantity,
        "businessReference": &command.business_reference,
        "warehouseRevision": from.expected_revision,
        "destinationWarehouseRevision": to.expected_revision,
        "actor": scope.actor.to_string(),
    };
    let ledger = store::ledger(db);
    let issue = store::movement_key(&source_key, store::TRANSFER, command.movement_id);
    if let Some(row) = ledger
        .find_one(doc! {"_id": &issue})
        .session(&mut *session)
        .await?
    {
        if row.get_i32("schemaVersion") == Ok(stock::SCHEMA)
            && row.get_document("intent") == Ok(&intent)
        {
            return Ok(false);
        }
        return Err(Error::custom(Reject::Conflict));
    }
    store::reject_reused_movement_id(
        &ledger,
        session,
        &source_key,
        store::TRANSFER,
        command.movement_id,
    )
    .await?;
    store::reject_reused_movement_id(
        &ledger,
        session,
        &destination_key,
        store::RECEIPT,
        command.movement_id,
    )
    .await?;
    for (layout, site) in [(&source_layout, from), (&destination_layout, to)] {
        let location = layout.location(site.location).map_err(Error::custom)?;
        if !layout.warehouse.active
            || !location.active
            || layout.warehouse.revision != site.expected_revision
        {
            return Err(Error::custom(Reject::Conflict));
        }
    }
    let source = intent.get_document("source").map_err(Error::custom)?;
    let destination = intent.get_document("destination").map_err(Error::custom)?;
    stock::shift(db, session, source, true, -command.quantity).await?;
    stock::shift(db, session, destination, true, command.quantity).await?;
    let now = DateTime::now();
    // The receipt row makes the movement visible in the destination journal.
    // Replay is decided by the issue row, which is always written with it.
    let receipt = store::movement_key(&destination_key, store::RECEIPT, command.movement_id);
    for (id, intent) in [(issue, intent.clone()), (receipt, intent)] {
        ledger
            .insert_one(doc! {
                "_id": id, "intent": intent, "schemaVersion": stock::SCHEMA, "createdAt": now,
            })
            .session(&mut *session)
            .await?;
    }
    Ok(true)
}
