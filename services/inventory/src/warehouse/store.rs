use super::{Layout, Location, Reject, Warehouse};
use crate::{preview, stock_admission};
use erp4us_identity::Scope;
use futures_util::{FutureExt, TryStreamExt};
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{self, Document, doc},
    error::{Error, ErrorKind, Result, WriteFailure},
    options::{Hint, IndexOptions},
};
use std::{io, time::Duration};
use uuid::Uuid;

const CODE_INDEX: &str = "warehouse_code_scope_v1";
const STOCK_INDEX: &str = "warehouse_stock_location_v1";

fn layouts(db: &Database) -> Collection<Document> {
    db.collection("warehouse_layouts")
}

pub(super) fn balances(db: &Database) -> Collection<Document> {
    db.collection("balances")
}

pub(super) fn key(scope: Scope, warehouse: Uuid) -> Document {
    let mut key = preview::scoped(scope.tenant, scope.organization);
    key.insert("warehouseId", warehouse.to_string());
    key
}

fn scoped_warehouse(key: &Document) -> Document {
    doc! {
        "_id.tenantId": key.get("tenantId"),
        "_id.organizationId": key.get("organizationId"),
        "_id.warehouseId": key.get("warehouseId"),
    }
}

fn decode(row: Document) -> Result<Layout> {
    if row.get_i32("schemaVersion") != Ok(1) {
        return Err(Error::custom("Unsupported warehouse layout"));
    }
    bson::from_document(row).map_err(Error::custom)
}

pub(crate) async fn provision() -> io::Result<()> {
    let db = preview::open().await?;
    tokio::time::timeout(Duration::from_secs(30), async {
        layouts(&db)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"_id.tenantId": 1, "_id.organizationId": 1, "warehouse.code": 1})
                    .options(
                        IndexOptions::builder()
                            .name(CODE_INDEX.to_owned())
                            .unique(true)
                            .build(),
                    )
                    .build(),
            )
            .await?;
        balances(&db)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"_id.tenantId": 1, "_id.organizationId": 1, "_id.warehouseId": 1, "_id.locationId": 1})
                    .options(IndexOptions::builder().name(STOCK_INDEX.to_owned()).build())
                    .build(),
            )
            .await?;
        Ok::<(), Error>(())
    })
    .await
    .map_err(|_| io::Error::other("Inventory warehouse index provision timed out"))?
    .map_err(|_| io::Error::other("Inventory warehouse index provision failed"))
}

pub(super) async fn load(db: &Database, key: &Document) -> Result<Layout> {
    decode(
        layouts(db)
            .find_one(doc! {"_id": key})
            .await?
            .ok_or_else(|| Error::custom(Reject::Missing))?,
    )
}

pub(super) async fn list(
    db: &Database,
    scope: Scope,
    prefix: &str,
    after: &str,
    limit: i64,
) -> Result<Vec<Warehouse>> {
    // Codes use a fixed ASCII alphabet. "~" sorts above every allowed code byte.
    let cursor = layouts(db)
        .find(doc! {
            "_id.tenantId": scope.tenant.to_string(),
            "_id.organizationId": scope.organization.to_string(),
            "warehouse.code": {"$gte": prefix, "$lt": format!("{prefix}~"), "$gt": after},
        })
        .hint(Hint::Name(CODE_INDEX.into()))
        .sort(doc! {"warehouse.code": 1})
        .limit(limit)
        .await?;
    cursor
        .map_ok(decode)
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|layout| layout.map(|value| value.warehouse))
        .collect()
}

async fn has_stock(
    db: &Database,
    key: &Document,
    location: Option<Uuid>,
    session: Option<&mut ClientSession>,
) -> Result<bool> {
    let mut selector = scoped_warehouse(key);
    if let Some(location) = location {
        selector.insert("_id.locationId", location.to_string());
    }
    let balances = balances(db);
    let find = balances
        .find_one(selector)
        .hint(Hint::Name(STOCK_INDEX.into()))
        .projection(doc! {"_id": 1});
    match session {
        Some(session) => find.session(session).await,
        None => find.await,
    }
    .map(|row| row.is_some())
}

pub(super) async fn create(
    db: &Database,
    key: Document,
    layout: Layout,
    known_runtime_warehouse: bool,
) -> Result<Warehouse> {
    // A hinted read fails closed if provisioning has not installed uniqueness.
    let mut selector = scoped_warehouse(&key);
    selector.remove("_id.warehouseId");
    selector.insert("warehouse.code", &layout.warehouse.code);
    if layouts(db)
        .find_one(selector)
        .hint(Hint::Name(CODE_INDEX.into()))
        .projection(doc! {"_id": 1})
        .await?
        .is_some()
    {
        return Err(Error::custom(Reject::Conflict));
    }
    if layout.warehouse.linked_existing
        && !known_runtime_warehouse
        && !has_stock(db, &key, None, None).await?
    {
        return Err(Error::custom(Reject::Missing));
    }
    layouts(db)
        .insert_one(record(&key, &layout)?)
        .await
        .map_err(|error| {
            if matches!(&*error.kind, ErrorKind::Write(WriteFailure::WriteError(write)) if write.code == 11000) {
                Error::custom(Reject::Conflict)
            } else {
                error
            }
        })?;
    Ok(layout.warehouse)
}

fn record(key: &Document, layout: &Layout) -> Result<Document> {
    let mut record = bson::to_document(layout).map_err(Error::custom)?;
    record.insert("_id", key);
    record.insert("schemaVersion", 1);
    Ok(record)
}

async fn lock(
    db: &Database,
    key: &Document,
    session: &mut ClientSession,
) -> Result<Option<Document>> {
    layouts(db)
        .find_one_and_update(
            doc! {"_id": key},
            doc! {"$set": {"writeToken": Uuid::new_v4().to_string()}},
        )
        .session(session)
        .await
}

pub(crate) async fn lock_for_stock(
    db: &Database,
    stock: &Document,
    session: &mut ClientSession,
) -> Result<()> {
    let mut key = Document::new();
    for field in ["tenantId", "organizationId", "warehouseId"] {
        key.insert(field, stock.get_str(field).map_err(Error::custom)?);
    }
    if let Some(row) = lock(db, &key, session).await?
        && !decode(row)?.warehouse.active
    {
        return Err(Error::custom(Reject::Conflict));
    }
    Ok(())
}

pub(super) enum Edit {
    Warehouse {
        name: String,
        active: bool,
    },
    CreateLocation {
        id: Uuid,
        code: String,
        name: String,
        parent_id: Option<Uuid>,
    },
    EditLocation {
        id: Uuid,
        name: String,
        parent_id: Option<Uuid>,
        active: bool,
    },
}

pub(super) async fn edit(
    db: &Database,
    key: Document,
    expected: i32,
    edit: Edit,
) -> Result<Layout> {
    stock_admission::transaction(db, (db, key, edit), |session, (db, key, edit)| {
        async move {
            let mut layout = decode(
                lock(db, key, session)
                    .await?
                    .ok_or_else(|| Error::custom(Reject::Missing))?,
            )?;
            layout.advance(expected).map_err(Error::custom)?;
            match edit {
                Edit::Warehouse { name, active } => {
                    if !active
                        && (layout.warehouse.linked_existing
                            || layout.locations.iter().any(|location| location.active)
                            || has_stock(db, key, None, Some(session)).await?)
                    {
                        return Err(Error::custom(Reject::Conflict));
                    }
                    layout.warehouse.name.clone_from(name);
                    layout.warehouse.active = *active;
                }
                Edit::CreateLocation {
                    id,
                    code,
                    name,
                    parent_id,
                } => {
                    layout
                        .put_location(Location {
                            id: *id,
                            code: code.clone(),
                            name: name.clone(),
                            parent_id: *parent_id,
                            active: true,
                        })
                        .map_err(Error::custom)?;
                }
                Edit::EditLocation {
                    id,
                    name,
                    parent_id,
                    active,
                } => {
                    let mut location = layout.location(*id).map_err(Error::custom)?.clone();
                    if !active && has_stock(db, key, Some(*id), Some(session)).await? {
                        return Err(Error::custom(Reject::Conflict));
                    }
                    location.name.clone_from(name);
                    location.parent_id = *parent_id;
                    location.active = *active;
                    layout.put_location(location).map_err(Error::custom)?;
                }
            }
            layouts(db)
                .replace_one(doc! {"_id": key}, record(key, &layout)?)
                .session(session)
                .await?;
            Ok(layout)
        }
        .boxed()
    })
    .await
}
