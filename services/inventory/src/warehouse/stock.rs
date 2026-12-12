use super::{Reject, store, transfer};
use crate::{legacy_stock, netting::Item, stock_admission, stock_identity::CatalogStock};
use erp4us_identity::Scope;
use futures_util::FutureExt;
use mongodb::{
    ClientSession, Database,
    bson::{DateTime, Document, doc},
    error::{Error, Result},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(super) const SCHEMA: i32 = 1;
pub(super) const KIND: &str = "location-placement";

struct Balance {
    available: i32,
    physical: Option<i32>,
}

impl Balance {
    fn read(row: &Document, located: bool) -> Result<Self> {
        let invalid = || Error::custom("Unsupported or inconsistent stock balance");
        let available = legacy_stock::available(row).map_err(|_| invalid())?;
        let physical = row
            .get("onHand")
            .map(|value| {
                value
                    .as_i32()
                    .filter(|n| *n >= available)
                    .ok_or_else(invalid)
            })
            .transpose()?;
        if located && (row.get_i32("schemaVersion") != Ok(SCHEMA) || physical != Some(available)) {
            return Err(invalid());
        }
        Ok(Self {
            available,
            physical,
        })
    }

    fn change(self, delta: i32) -> Result<(i32, i32)> {
        let conflict = || Error::custom(Reject::Conflict);
        let physical = self.physical.ok_or_else(conflict)?;
        let available = self.available.checked_add(delta).filter(|n| *n >= 0);
        match (available, physical.checked_add(delta)) {
            (Some(available), Some(physical)) => Ok((available, physical)),
            _ => Err(conflict()),
        }
    }
}

pub(super) fn stock_key(scope: Scope, warehouse: Uuid, item: &Item) -> CatalogStock<'_> {
    CatalogStock {
        tenant: scope.tenant,
        organization: scope.organization,
        warehouse,
        sku: &item.sku,
        revision: item.revision.as_deref(),
    }
}

#[derive(Serialize)]
pub(super) struct Observation {
    warehouse_id: Uuid,
    location_id: Option<Uuid>,
    #[serde(flatten)]
    item: Item,
    unit: &'static str,
    total: Option<Quantities>,
    buckets: Vec<Bucket>,
}

#[derive(Serialize)]
struct Bucket {
    location_id: Option<Uuid>,
    #[serde(flatten)]
    quantities: Quantities,
}

#[derive(Serialize)]
struct Quantities {
    physical: Option<String>,
    reserved: Option<String>,
    available: String,
}

impl Quantities {
    fn new(available: i64, physical: Option<i64>) -> Self {
        Self {
            physical: physical.map(|quantity| quantity.to_string()),
            reserved: physical.map(|quantity| (quantity - available).to_string()),
            available: available.to_string(),
        }
    }
}

pub(super) async fn observe(
    db: &Database,
    scope: Scope,
    warehouse: Uuid,
    item: Item,
    location: Option<Uuid>,
) -> Result<Observation> {
    let mut session = db.client().start_session().snapshot(true).await?;
    let layout = store::snapshot(db, &store::key(scope, warehouse), &mut session).await?;
    let stock = stock_key(scope, warehouse, &item);
    let lookup = match (location, &layout) {
        (Some(id), Some(layout)) => {
            layout.location(id).map_err(Error::custom)?;
            vec![stock.located_balance_id(id)]
        }
        (Some(_), None) => return Err(Error::custom(Reject::Missing)),
        (None, _) => std::iter::once(stock.balance_id())
            .chain(layout.iter().flat_map(|layout| {
                layout
                    .locations
                    .iter()
                    .map(|loc| stock.located_balance_id(loc.id))
            }))
            .collect(),
    };
    let balances = store::balances(db);
    let mut cursor = balances
        .find(doc! {"_id": {"$in": lookup}})
        .session(&mut session)
        .await?;
    let mut by_location = BTreeMap::new();
    while let Some(row) = cursor.next(&mut session).await {
        let row = row?;
        let key = row.get_document("_id").map_err(Error::custom)?;
        let location = key
            .get("locationId")
            .map(|value| {
                value
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
                    .ok_or_else(|| Error::custom("Invalid stock location"))
            })
            .transpose()?;
        by_location.insert(location, Balance::read(&row, location.is_some())?);
    }
    if layout.is_none() && by_location.is_empty() {
        return Err(Error::custom(Reject::Missing));
    }
    let mut available = 0_i64;
    let mut physical = Some(0_i64);
    let buckets: Vec<_> = by_location
        .into_iter()
        .map(|(location_id, balance)| {
            available += i64::from(balance.available);
            physical = physical
                .zip(balance.physical)
                .map(|(sum, n)| sum + i64::from(n));
            Bucket {
                location_id,
                quantities: Quantities::new(
                    i64::from(balance.available),
                    balance.physical.map(i64::from),
                ),
            }
        })
        .collect();
    Ok(Observation {
        warehouse_id: warehouse,
        location_id: location,
        item,
        unit: "EA",
        total: (!buckets.is_empty()).then(|| Quantities::new(available, physical)),
        buckets,
    })
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Direction {
    PutAway,
    ReturnToPool,
}

pub(super) struct Placement {
    pub movement_id: Uuid,
    pub location_id: Uuid,
    pub expected_revision: i32,
    pub item: Item,
    pub direction: Direction,
    pub quantity: i32,
}

#[derive(Serialize)]
pub(super) struct Posted {
    pub movement_id: Uuid,
}

pub(super) async fn place(
    db: &Database,
    scope: Scope,
    warehouse: Uuid,
    command: Placement,
) -> Result<(Posted, bool)> {
    let id = command.movement_id;
    let created = stock_admission::transaction(
        db,
        (db, scope, warehouse, command),
        |session, (db, scope, warehouse, command)| {
            place_once(db, session, *scope, *warehouse, command).boxed()
        },
    )
    .await?;
    Ok((Posted { movement_id: id }, created))
}

async fn place_once(
    db: &Database,
    session: &mut ClientSession,
    scope: Scope,
    warehouse: Uuid,
    command: &Placement,
) -> Result<bool> {
    let key = store::key(scope, warehouse);
    let mut movement_id = key.clone();
    movement_id.extend(doc! {"kind": KIND, "movementId": command.movement_id.to_string()});
    let stock = stock_key(scope, warehouse, &command.item);
    let pool = stock.balance_id();
    let located = stock.located_balance_id(command.location_id);
    let (source, destination) = match command.direction {
        Direction::PutAway => (&pool, &located),
        Direction::ReturnToPool => (&located, &pool),
    };
    let intent = doc! {
        "source": source, "destination": destination, "quantity": command.quantity,
        "warehouseRevision": command.expected_revision, "actor": scope.actor.to_string(),
    };
    let ledger = store::ledger(db);
    if let Some(row) = ledger
        .find_one(doc! {"_id": &movement_id})
        .session(&mut *session)
        .await?
    {
        if row.get_i32("schemaVersion") == Ok(SCHEMA) && row.get_document("intent") == Ok(&intent) {
            return Ok(false);
        }
        return Err(Error::custom(Reject::Conflict));
    }
    let layout = store::load_for_update(db, &key, session).await?;
    transfer::reject_reused_id(&ledger, session, &key, KIND, command.movement_id).await?;
    let location = layout
        .location(command.location_id)
        .map_err(Error::custom)?;
    if !layout.warehouse.active
        || !location.active
        || layout.warehouse.revision != command.expected_revision
    {
        return Err(Error::custom(Reject::Conflict));
    }
    stock_admission::legacy(db, &pool, session).await?;
    let delta = match command.direction {
        Direction::PutAway => -command.quantity,
        Direction::ReturnToPool => command.quantity,
    };
    shift(db, session, &pool, false, delta).await?;
    shift(db, session, &located, true, -delta).await?;
    ledger.insert_one(doc! {
        "_id": movement_id, "intent": intent, "schemaVersion": SCHEMA, "createdAt": DateTime::now(),
    }).session(session).await?;
    Ok(true)
}

pub(super) async fn shift(
    db: &Database,
    session: &mut ClientSession,
    key: &Document,
    located: bool,
    delta: i32,
) -> Result<()> {
    let balances = store::balances(db);
    let selector = doc! {"_id": key};
    let current = balances
        .find_one(selector.clone())
        .session(&mut *session)
        .await?;
    let (available, on_hand) = match current {
        Some(row) => Balance::read(&row, located)?.change(delta)?,
        None if located && delta > 0 => (delta, delta),
        None => return Err(Error::custom(Reject::Conflict)),
    };
    let counters = doc! {"available": available, "onHand": on_hand};
    balances
        .update_one(
            selector,
            doc! {
                "$set": counters, "$setOnInsert": {"schemaVersion": SCHEMA},
            },
        )
        .upsert(located)
        .session(session)
        .await?;
    Ok(())
}
