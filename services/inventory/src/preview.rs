use crate::{
    allocate, consumer::ConfirmedOrder, line_key, stock_admission, stock_identity::CatalogStock,
};
use erp4us_messaging::Envelope;
use erp4us_service_runtime::{config, mongo};
use futures_util::FutureExt;
use mongodb::{
    Client, Collection, Database,
    bson::{DateTime, Document, doc},
    error::Error,
};
use std::{env, io, time::Duration};
use uuid::Uuid;

#[derive(Debug)]
pub(super) enum Rule {
    ConflictingLine,
    ConflictingMessage,
    InvalidQuantity,
    UnconfiguredStock,
}

pub(super) fn required(key: &'static str) -> io::Result<String> {
    config::required(key).map_err(io::Error::other)
}

pub(super) fn uuid_env(name: &'static str) -> io::Result<Uuid> {
    let id: Uuid = config::parse(name).map_err(io::Error::other)?;
    if id.is_nil() {
        return Err(io::Error::other(config::ConfigError::Invalid(name)));
    }
    Ok(id)
}

pub(super) async fn open_client() -> io::Result<Client> {
    mongo::open_client(&required("INVENTORY_MONGO_URI")?, Duration::from_secs(5))
        .await
        .map_err(io::Error::other)
}

pub(super) async fn open() -> io::Result<Database> {
    Ok(open_client().await?.database("inventory"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Warehouse {
    pub tenant: Uuid,
    pub organization: Uuid,
    pub id: Uuid,
}

pub(super) const AUTOMATION_WAREHOUSE: Warehouse = Warehouse {
    tenant: uuid::uuid!("ddcae139-c1e8-47d2-8b48-349cb6f30ce5"),
    organization: uuid::uuid!("feb9ba8d-4caa-458d-9f07-fa3aa38e2ea1"),
    id: uuid::uuid!("a295097f-937a-4fcb-99c8-6bf86ca3ad98"),
};
pub(super) const AUTOMATION_PRODUCT: &str = "NM2-AUT-00002";
pub(super) const AUTOMATION_COMPONENT: &str = "NM2-AUT-00001";
pub(super) const AUTOMATION_REVISION: &str = "A";

#[cfg(any(test, feature = "preview-execution-proof"))]
const EXECUTION_WAREHOUSE: Warehouse = Warehouse {
    tenant: uuid::uuid!("ddcae139-c1e8-47d2-8b48-349cb6f30ce5"),
    organization: uuid::uuid!("3e793fb5-75a7-45f6-8f66-45a58fcec674"),
    id: uuid::uuid!("49e7372b-0b8d-4363-b610-99ce38348825"),
};

fn execution_setting(value: Result<&str, &env::VarError>) -> io::Result<bool> {
    match value {
        Err(env::VarError::NotPresent) | Ok("0") => Ok(false),
        Ok("1") if cfg!(feature = "preview-execution-proof") => Ok(true),
        _ => Err(io::Error::other(
            "Inventory execution requires the dedicated proof build and ERP4US_PREVIEW_EXECUTION=1",
        )),
    }
}

pub(super) fn execution_warehouse() -> io::Result<Option<Warehouse>> {
    let enabled = execution_setting(env::var("ERP4US_PREVIEW_EXECUTION").as_deref())?;
    #[cfg(feature = "preview-execution-proof")]
    if enabled {
        return checked_execution_warehouse(Warehouse::load()?).map(Some);
    }
    #[cfg(not(feature = "preview-execution-proof"))]
    let _ = enabled;
    Ok(None)
}

#[cfg(any(test, feature = "preview-execution-proof"))]
fn checked_execution_warehouse(warehouse: Warehouse) -> io::Result<Warehouse> {
    if warehouse != EXECUTION_WAREHOUSE {
        return Err(io::Error::other(
            "Inventory execution scope is not NovaMotion",
        ));
    }
    Ok(warehouse)
}

pub(super) fn automation_warehouse() -> io::Result<Option<Warehouse>> {
    match env::var("ERP4US_INVENTORY_AUTOMATION_PROOF").as_deref() {
        Err(env::VarError::NotPresent) | Ok("0") => Ok(None),
        Ok("1") => checked_automation_warehouse(Warehouse::load()?).map(Some),
        _ => Err(io::Error::other(
            "Invalid ERP4US_INVENTORY_AUTOMATION_PROOF setting",
        )),
    }
}

fn checked_automation_warehouse(warehouse: Warehouse) -> io::Result<Warehouse> {
    if warehouse != AUTOMATION_WAREHOUSE {
        return Err(io::Error::other(
            "Inventory Automation proof warehouse mismatch",
        ));
    }
    Ok(warehouse)
}

pub(super) fn automation_production_enabled(
    automation: Option<Warehouse>,
    legacy: Option<Warehouse>,
) -> io::Result<bool> {
    match env::var("ERP4US_AUTOMATION_PRODUCTION_PROOF").as_deref() {
        Err(env::VarError::NotPresent) | Ok("0") => Ok(false),
        Ok("1")
            if cfg!(feature = "preview-execution-proof")
                && automation == Some(AUTOMATION_WAREHOUSE)
                && legacy.is_none() =>
        {
            Ok(true)
        }
        _ => Err(io::Error::other(
            "Automation production requires the execution proof build and exclusive Automation warehouse",
        )),
    }
}

pub(super) fn scoped(tenant: Uuid, organization: Uuid) -> Document {
    doc! { "tenantId": tenant.to_string(), "organizationId": organization.to_string() }
}

impl Warehouse {
    pub(super) fn load_legacy() -> io::Result<Self> {
        let warehouse = Self::load()?;
        if warehouse.organization == AUTOMATION_WAREHOUSE.organization
            || warehouse.id == AUTOMATION_WAREHOUSE.id
        {
            return Err(io::Error::other(
                "Inventory Automation warehouse requires the explicit Automation proof opt-in",
            ));
        }
        Ok(warehouse)
    }

    pub(super) fn load() -> io::Result<Self> {
        Ok(Self {
            tenant: uuid_env("INVENTORY_TENANT_ID")?,
            organization: uuid_env("INVENTORY_ORGANIZATION_ID")?,
            id: uuid_env("INVENTORY_WAREHOUSE_ID")?,
        })
    }

    pub(super) fn stock_key(&self, sku: &str, revision: Option<&str>) -> Document {
        CatalogStock {
            tenant: self.tenant,
            organization: self.organization,
            warehouse: self.id,
            sku,
            revision,
        }
        .balance_id()
    }
}

pub(super) async fn seed(execution: Option<Warehouse>) -> io::Result<()> {
    let warehouse = match execution {
        Some(warehouse) => warehouse,
        None => Warehouse::load_legacy()?,
    };
    let physical = execution.is_some() || cfg!(any(test, feature = "preview-receiving-proof"));
    let seed = async {
        let db = open().await?;
        let result = if warehouse == AUTOMATION_WAREHOUSE {
            seed_catalog(
                &db,
                warehouse,
                true,
                [
                    (AUTOMATION_PRODUCT, Some(AUTOMATION_REVISION), 0),
                    (AUTOMATION_COMPONENT, None, 2),
                ],
            )
            .await
        } else {
            seed_warehouse(&db, warehouse, physical).await
        };
        result.map_err(|_| io::Error::other("Inventory preview seed unavailable"))
    };
    if execution.is_some() {
        tokio::time::timeout(std::time::Duration::from_secs(30), seed)
            .await
            .map_err(|_| io::Error::other("Inventory execution seed timed out"))?
    } else {
        seed.await
    }
}

pub(super) async fn seed_warehouse(
    db: &Database,
    warehouse: Warehouse,
    physical: bool,
) -> mongodb::error::Result<()> {
    // Only the explicitly seeded catalog/warehouse pairs are eligible. The
    // NovaMotion starts with no finished modules or subassemblies. A separate
    // stocked product exercises partial finished-goods allocation.
    // Material opening stock is physical on-hand, not outstanding receipts.
    seed_catalog(
        db,
        warehouse,
        physical,
        [
            ("NM-1000", Some("A"), 0),
            ("NM-2000", Some("A"), 6),
            ("NM-1100", Some("A"), 0),
            ("NM-1200", Some("A"), 0),
            ("NM-PROFILE", None, 20),
            ("NM-ENDPLATE", None, 8),
            ("NM-SCREW", None, 120),
            ("NM-MOTOR", None, 4),
            ("NM-COUPLING", None, 10),
            ("NM-SPINDLE", None, 0),
            ("NM-RAIL", None, 12),
            ("NM-SENSOR", None, 10),
            ("NM-CABLE", None, 10),
            ("NM-PACK", None, 10),
        ],
    )
    .await
}

async fn seed_catalog(
    db: &Database,
    warehouse: Warehouse,
    physical: bool,
    catalog: impl IntoIterator<Item = (&'static str, Option<&'static str>, i32)>,
) -> mongodb::error::Result<()> {
    for (sku, revision, opening) in catalog {
        seed_balance(db, warehouse.stock_key(sku, revision), opening, physical).await?;
    }
    Ok(())
}

pub(super) fn accepts_product(warehouse: Warehouse, confirmation: &ConfirmedOrder) -> bool {
    warehouse != AUTOMATION_WAREHOUSE
        || (confirmation.sku == AUTOMATION_PRODUCT
            && confirmation.product_revision == AUTOMATION_REVISION)
}

pub(super) async fn seed_balance(
    db: &Database,
    key: Document,
    opening: i32,
    physical: bool,
) -> mongodb::error::Result<()> {
    stock_admission::transaction(db, (db, key), |session, (db, key)| async move {
        let balances = db.collection::<Document>("balances");
        if balances.find_one(doc! {"_id": key}).session(&mut *session).await?.is_some() {
            return Ok(());
        }
        stock_admission::legacy(db, key, session).await?;
        let mut balance = doc! {"_id": key, "available": opening, "expected": 0, "schemaVersion": 1};
        // Initialize only alongside the opening movement, never on a re-seed
        // of a legacy row. Default builds still create the existing shape.
        if physical {
            balance.insert("onHand", opening);
        }
        balances.insert_one(balance).session(&mut *session).await?;
        if opening > 0 {
            db.collection::<Document>("stock_movements").insert_one(doc! {
                "_id": {"stock": key, "kind": "preview-opening"},
                "quantity": opening, "actor": "inventory.preview-seed", "createdAt": DateTime::now(),
                "schemaVersion": 1,
            }).session(session).await?;
        }
        Ok(())
    }.boxed()).await
}

pub(super) async fn reserve_confirmed(
    db: &Database,
    warehouse: Warehouse,
    event: &Envelope<ConfirmedOrder>,
) -> mongodb::error::Result<()> {
    let payload = &event.payload;
    let requested = payload
        .quantity()
        .ok_or_else(|| Error::custom(Rule::InvalidQuantity))?;
    let scope = scoped(warehouse.tenant, warehouse.organization);
    let line = line_key(&scope, payload.order_id, payload.line_id);
    let stock = warehouse.stock_key(&payload.sku, Some(&payload.product_revision));
    let mut inbox_key = scope;
    inbox_key.insert("messageId", event.message_id.to_string());
    let context = (db, inbox_key, stock, line, event);
    stock_admission::transaction(db, context, |session, (db, inbox_key, stock, line, event)| async move {
        let intent = doc! { "line": line, "stock": stock, "requested": requested };
        let inbox = db.collection::<Document>("sales_inbox");
        if let Some(receipt) = inbox.find_one(doc! {"_id": inbox_key}).session(&mut *session).await? {
            if receipt.get_document("intent") != Ok(&intent) {
                return Err(Error::custom(Rule::ConflictingMessage));
            }
            return Ok(());
        }
        let existing = reservations(db).find_one(doc! {"_id": line}).session(&mut *session).await?;
        let located = existing.as_ref()
            .map(|row| crate::warehouse::order_admission::matches_confirmation(row, event))
            .transpose()?
            .flatten();
        match located {
            Some(false) => return Err(Error::custom(Rule::ConflictingLine)),
            Some(true) => (),
            None => {
                if db.collection::<Document>("balances").find_one(doc! {"_id": stock}).session(&mut *session).await?.is_none() {
                    return Err(Error::custom(Rule::UnconfiguredStock));
                }
                allocate(session, db, stock, line, requested).await?;
                // Preserve the first source even if the producer redelivers the same
                // commercial line under another message ID.
                reservations(db).update_one(doc! {"_id": line, "sourceEventId": {"$exists": false}}, doc! {"$set": {
                    "sourceEventId": event.message_id.to_string(), "actor": "inventory.sales-confirmed",
                }}).session(&mut *session).await?;
            }
        }
        inbox.insert_one(doc! {
            "_id": inbox_key, "intent": &intent, "correlationId": event.correlation_id.to_string(),
            "processedAt": DateTime::now(), "schemaVersion": 1,
        }).session(session).await.map_err(stock_admission::retry_first_write)?;
        Ok(())
    }.boxed()).await
}

pub(super) fn reservations(db: &Database) -> Collection<Document> {
    db.collection("reservations")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_requires_the_feature_and_exact_opt_in() {
        assert!(!execution_setting(Err(&env::VarError::NotPresent)).unwrap());
        assert!(!execution_setting(Ok("0")).unwrap());
        assert!(execution_setting(Ok("true")).is_err());
        if cfg!(feature = "preview-execution-proof") {
            assert!(execution_setting(Ok("1")).unwrap());
        } else {
            assert!(execution_setting(Ok("1")).is_err());
        }
    }

    #[test]
    fn execution_denies_each_scope_override() {
        assert!(checked_execution_warehouse(EXECUTION_WAREHOUSE).is_ok());
        let foreign = Uuid::from_u128(42);
        for warehouse in [
            Warehouse {
                tenant: foreign,
                ..EXECUTION_WAREHOUSE
            },
            Warehouse {
                organization: foreign,
                ..EXECUTION_WAREHOUSE
            },
            Warehouse {
                id: foreign,
                ..EXECUTION_WAREHOUSE
            },
        ] {
            assert!(checked_execution_warehouse(warehouse).is_err());
        }
    }

    #[test]
    fn automation_scope_is_an_exact_tuple_separate_from_legacy() {
        assert!(checked_automation_warehouse(AUTOMATION_WAREHOUSE).is_ok());
        assert!(checked_execution_warehouse(AUTOMATION_WAREHOUSE).is_err());
        for warehouse in [
            Warehouse {
                tenant: Uuid::from_u128(42),
                ..AUTOMATION_WAREHOUSE
            },
            Warehouse {
                organization: EXECUTION_WAREHOUSE.organization,
                ..AUTOMATION_WAREHOUSE
            },
            Warehouse {
                id: EXECUTION_WAREHOUSE.id,
                ..AUTOMATION_WAREHOUSE
            },
            EXECUTION_WAREHOUSE,
        ] {
            assert!(checked_automation_warehouse(warehouse).is_err());
        }
    }
}
