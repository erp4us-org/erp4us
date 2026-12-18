use super::*;
use crate::order_receipt::releases::{Initial, Initials as Versions};
use crate::preview::scoped;

fn warehouse() -> Warehouse {
    Warehouse {
        tenant: Uuid::new_v4(),
        organization: Uuid::new_v4(),
        id: Uuid::new_v4(),
    }
}

fn owner(wh: Warehouse) -> (Uuid, Uuid) {
    (wh.tenant, wh.organization)
}

fn batch(warehouse: Warehouse, skus: &[String]) -> Versions {
    Versions {
        tenant_id: warehouse.tenant,
        organization_id: warehouse.organization,
        items: skus
            .iter()
            .map(|sku| Initial {
                sku: sku.clone(),
                article_id: Uuid::new_v4(),
                version_id: Uuid::new_v4(),
            })
            .collect(),
    }
}

#[test]
fn owner_must_match_the_scope_and_each_requested_sku_at_most_once() {
    let wh = warehouse();
    let skus = ["A".into(), "B".into()];
    assert!(batch(wh, &skus).checked(owner(warehouse()), &skus).is_err());
    assert!(batch(wh, &skus).checked(owner(wh), &skus[..1]).is_err());
    let mut repeated = batch(wh, &skus);
    repeated.items[1].sku = "A".into();
    assert!(repeated.checked(owner(wh), &skus).is_err());
    let mut legacy = batch(wh, &skus);
    legacy.items[0].version_id = legacy.items[0].article_id;
    assert!(legacy.checked(owner(wh), &skus).is_ok());
}

#[tokio::test]
#[ignore = "requires a disposable MongoDB replica set"]
async fn migrate_existing_stock_in_pages() {
    let db =
        mongodb::Client::with_uri_str(std::env::var("INVENTORY_RECEIPT_TEST_MONGO_URI").unwrap())
            .await
            .unwrap()
            .default_database()
            .unwrap();
    let wh = warehouse();
    let make_page = |after| {
        let mut key = scoped(wh.tenant, wh.organization);
        key.insert("commandId", Uuid::new_v4().to_string());
        Page {
            key,
            warehouse: wh,
            actor: Uuid::new_v4(),
            after,
        }
    };
    let page = make_page(None);
    let balances = db.collection::<Document>("balances");
    let mut rows: Vec<_> = (0..=50)
        .map(|i| {
            doc! {
                "_id": wh.stock_key(&format!("PART-{i:02}"), None),
                "available": 3, "onHand": 5, "schemaVersion": 1,
            }
        })
        .collect();
    let foreign = Warehouse {
        organization: Uuid::new_v4(),
        ..wh
    }
    .stock_key("PART-01", None);
    rows.push(doc! {"_id": &foreign, "available": 2});
    balances.insert_many(rows).await.unwrap();
    let stock = wh.stock_key("PART-01", None);
    let line = crate::line_key(
        &scoped(wh.tenant, wh.organization),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let reservations = crate::preview::reservations(&db);
    reservations
        .insert_one(doc! {"_id": &line, "stock": &stock, "reserved": 2, "requested": 2})
        .await
        .unwrap();
    db.collection::<Document>("purchase_receipts")
        .insert_one(doc! {
            "_id": &page.key, "lines": [{"sku": "PART-02", "articleVersion": {"label": "v2.0"}}]
        })
        .await
        .unwrap();
    let skus = page.candidates(&db).await.unwrap();
    let versions = batch(wh, &skus[1..BATCH])
        .checked(owner(wh), &skus)
        .unwrap();
    let apply = || {
        stock_admission::transaction(
            &db,
            (&db, &page, &skus, &versions),
            |session, (db, page, skus, versions)| page.apply(db, skus, versions, session).boxed(),
        )
    };
    let (a, b) = tokio::try_join!(apply(), apply()).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.unresolved, ["PART-00", "PART-02"]);
    assert_eq!((a.balances, a.reservations), (48, 1));
    assert_eq!(a.next_after_sku.as_deref(), Some("PART-49"));
    let next = make_page(a.next_after_sku);
    assert_eq!(next.candidates(&db).await.unwrap(), ["PART-50"]);
    assert_eq!(
        page.candidates(&db).await.unwrap(),
        ["PART-00", "PART-02", "PART-50"]
    );
    let balance = balances
        .find_one(doc! {"_id": stock})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(balance.get_i32("available"), Ok(3));
    assert_eq!(balance.get_i32("onHand"), Ok(5));
    let held = reservations
        .find_one(doc! {"_id": line})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held.get_i32("reserved"), Ok(2));
    assert!(crate::sales_order::plain(&held));
    assert!(crate::sales_order::plain_or_shipped(&held));
    assert_eq!(
        balance.get_document("articleVersion").unwrap(),
        &versions["PART-01"]
    );
    assert_eq!(balance.get("articleVersion"), held.get("articleVersion"));
    assert!(
        !balances
            .find_one(doc! {"_id": foreign})
            .await
            .unwrap()
            .unwrap()
            .contains_key("articleVersion")
    );
}
