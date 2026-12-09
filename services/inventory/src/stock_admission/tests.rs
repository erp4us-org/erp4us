use super::*;
use crate::{line_key, preview::Warehouse};
use futures_util::FutureExt;
use mongodb::Client;

const EXACT: &str = "synthetic-exact-kg";

async fn exact(db: &Database, warehouse: Warehouse, sku: &str) -> Result<()> {
    let stock = crate::stock_identity::CatalogStock {
        tenant: warehouse.tenant,
        organization: warehouse.organization,
        warehouse: warehouse.id,
        sku,
        revision: None,
    };
    let guards = guards(db);
    let balances = db.collection::<Document>("balances");
    let reservations = db.collection::<Document>("reservations");
    let id = stock.balance_id();
    let key = stock.key();
    // This is a synthetic admission contender on a fresh fixture, not an
    // exact writer or a migration of previously admitted stock.
    transaction(
        db,
        (guards, balances, reservations, id, key),
        |session, (guards, balances, reservations, id, key)| {
            async move {
                touch(guards, key, EXACT, session).await?;
                if balances
                    .find_one(doc! {"_id": id})
                    .session(&mut *session)
                    .await?
                    .is_some()
                    || reservations
                        .find_one(doc! {"stock": id})
                        .session(session)
                        .await?
                        .is_some()
                {
                    return Err(Error::custom(Denied::IncompatibleRepresentation));
                }
                Ok(())
            }
            .boxed()
        },
    )
    .await
}

fn incompatible(error: &Error) -> bool {
    error.get_custom::<Denied>() == Some(&Denied::IncompatibleRepresentation)
}

fn line(warehouse: Warehouse) -> Document {
    line_key(
        &crate::preview::scoped(warehouse.tenant, warehouse.organization),
        Uuid::new_v4(),
        Uuid::new_v4(),
    )
}

#[test]
fn canonical_catalog_address_preserves_order_and_legacy_discriminator() {
    let tenant = Uuid::new_v4();
    let organization = Uuid::new_v4();
    let warehouse = Uuid::new_v4();
    for (revision, stored) in [(None, mongodb::bson::Bson::Null), (Some("A"), "A".into())] {
        let stock = crate::stock_identity::CatalogStock {
            tenant,
            organization,
            warehouse,
            sku: "SCOPED",
            revision,
        };
        let expected = doc! {
            "tenantId": tenant.to_string(), "organizationId": organization.to_string(),
            "warehouseId": warehouse.to_string(), "catalogSku": "SCOPED",
            "productRevision": stored, "unit": "EA",
        };
        assert!(stock.balance_id().iter().eq(expected.iter()));
        assert!(
            canonical_id(&expected)
                .unwrap()
                .iter()
                .eq(stock.key().iter())
        );
        let mut shadow = expected;
        shadow.insert("unit", "KG");
        assert!(canonical_id(&shadow).is_none());
    }
}

#[tokio::test]
#[ignore = "requires a disposable MongoDB replica set"]
async fn mongo_missing_balance_admission_serializes_with_legacy_zero_allocation() {
    let uri = std::env::var("INVENTORY_RECEIPT_TEST_MONGO_URI").unwrap();
    let db = Client::with_uri_str(uri)
        .await
        .unwrap()
        .default_database()
        .unwrap();
    let warehouse = Warehouse {
        tenant: Uuid::new_v4(),
        organization: Uuid::new_v4(),
        id: Uuid::new_v4(),
    };
    let admissions = guards(&db);
    let reservations = db.collection::<Document>("reservations");
    let balances = db.collection::<Document>("balances");
    let ledger = db.collection::<Document>("stock_movements");
    let sku = "RACE";
    let stock = warehouse.stock_key(sku, None);
    let legacy_line = line(warehouse);
    let reserve = || crate::reserve(db.clone(), legacy_line.clone(), stock.clone(), 5);
    let (legacy, exact_race) = tokio::join!(reserve(), exact(&db, warehouse, sku));
    let winner = match (legacy, exact_race) {
        (Ok(allocation), Err(error)) if incompatible(&error) => {
            assert_eq!((allocation.reserved, allocation.outstanding), (0, 5));
            let replay = reserve().await.unwrap();
            assert_eq!((replay.reserved, replay.outstanding), (0, 5));
            LEGACY
        }
        (Err(error), Ok(())) if incompatible(&error) => {
            exact(&db, warehouse, sku).await.unwrap();
            assert!(reserve().await.is_err_and(|error| incompatible(&error)));
            EXACT
        }
        _ => panic!("exactly one representation must commit"),
    };
    let guard = admissions
        .find_one(doc! {"_id": canonical_id(&stock).unwrap()})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(guard.get_str("representation"), Ok(winner));
    assert_eq!(
        reservations
            .count_documents(doc! {"stock": &stock})
            .await
            .unwrap(),
        u64::from(winner == LEGACY)
    );

    // Two initial contenders for the same representation converge, and
    // a later legacy writer must not create even a zero-quantity hold.
    let (one, two) = tokio::join!(
        exact(&db, warehouse, "EXACT"),
        exact(&db, warehouse, "EXACT")
    );
    one.unwrap();
    two.unwrap();
    let exact_stock = warehouse.stock_key("EXACT", None);
    assert!(
        crate::reserve(db.clone(), line(warehouse), exact_stock.clone(), 5)
            .await
            .is_err_and(|error| incompatible(&error))
    );
    assert!(
        crate::preview::seed_balance(&db, exact_stock.clone(), 12, true)
            .await
            .is_err_and(|error| incompatible(&error))
    );
    assert_eq!(
        reservations
            .count_documents(doc! {"stock": exact_stock})
            .await
            .unwrap(),
        0
    );

    // Pin a legacy transaction to a snapshot taken before exact admission.
    // A snapshot read of an absent balance alone cannot prevent a stale hold.
    let stale_stock = warehouse.stock_key("STALE", None);
    let mut stale = db.client().start_session().await.unwrap();
    stale
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .await
        .unwrap();
    assert_eq!(
        balances
            .find_one(doc! {"_id": &stale_stock})
            .session(&mut stale)
            .await
            .unwrap(),
        None
    );
    exact(&db, warehouse, "STALE").await.unwrap();
    let stale_line = line(warehouse);
    assert!(
        crate::allocate(&mut stale, &db, &stale_stock, &stale_line, 5)
            .await
            .is_err()
    );
    stale.abort_transaction().await.unwrap();
    assert_eq!(
        reservations
            .find_one(doc! {"_id": stale_line})
            .await
            .unwrap(),
        None
    );

    for other in [
        Warehouse {
            tenant: Uuid::new_v4(),
            ..warehouse
        },
        Warehouse {
            organization: Uuid::new_v4(),
            ..warehouse
        },
        Warehouse {
            id: Uuid::new_v4(),
            ..warehouse
        },
    ] {
        let id = line(other);
        let stock = other.stock_key("EXACT", None);
        let reserve = || crate::reserve(db.clone(), id.clone(), stock.clone(), 5);
        let (one, two) = tokio::join!(reserve(), reserve());
        for result in [one.unwrap(), two.unwrap()] {
            assert_eq!((result.reserved, result.outstanding), (0, 5));
        }
        assert_eq!(
            reservations
                .count_documents(doc! {"stock": stock})
                .await
                .unwrap(),
            1
        );
        assert!(
            exact(&db, other, "EXACT")
                .await
                .is_err_and(|error| incompatible(&error))
        );
    }
    // No guard operation posts physical stock, including an alternate
    // storage key for KG or a manufactured opening movement.
    assert_eq!(balances.count_documents(doc! {}).await.unwrap(), 0);
    assert_eq!(ledger.count_documents(doc! {}).await.unwrap(), 0);
}
