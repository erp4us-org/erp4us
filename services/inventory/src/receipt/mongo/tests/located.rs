use super::*;
use crate::{
    query::Inventory,
    receipt::{Bin, fixture_auth, fixture_headers},
    stock_identity::CatalogStock,
};
use axum::{
    Router,
    http::{Method, StatusCode},
};

const BIN_A: Uuid = Uuid::from_u128(40);
const BIN_B: Uuid = Uuid::from_u128(41);

fn bin(location_id: Uuid) -> Option<Bin> {
    Some(Bin {
        warehouse_id: WAREHOUSE,
        location_id,
    })
}

async fn prepare_at(
    store: &Store,
    prior: Option<Uuid>,
    issued: &IssuedLine<'_>,
    stock: &StockKey,
    command: Command,
) -> Result<Prepare, Failure> {
    let mut request = preparation(command, prior);
    request.bin = command.bin;
    store.prepare(request, issued, stock).await
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_located_receipts_preserve_holds_and_share_the_pool_receipt_limit() {
    let (_, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    let mut first = command(SCOPE, 11, "4");
    first.bin = bin(BIN_A);
    let stock = stock(first, "NM-ENDPLATE");
    let issued = source(first, &stock.item);
    let pool_id = stock_key(&stock);
    seed_tracked_endplates(&db, first, &pool_id).await;
    let layout_id = doc! {
        "tenantId": SCOPE.tenant.to_string(), "organizationId": SCOPE.organization.to_string(),
        "warehouseId": WAREHOUSE.to_string(),
    };
    let layouts = db.collection::<Document>("warehouse_layouts");
    layouts
        .insert_one(doc! {
            "_id": &layout_id, "schemaVersion": 1,
            "warehouse": {"id": WAREHOUSE.to_string(), "code": "WAREHOUSE", "name": "Warehouse",
                          "active": true, "revision": 1, "linked_existing": true},
            "locations": [
                {"id": BIN_A.to_string(), "code": "A", "name": "A", "active": true},
                {"id": BIN_B.to_string(), "code": "B", "name": "B", "active": true},
            ],
        })
        .await
        .unwrap();
    let key = CatalogStock {
        tenant: SCOPE.tenant,
        organization: SCOPE.organization,
        warehouse: WAREHOUSE,
        sku: &stock.item.sku,
        revision: None,
    };
    let balances = db.collection::<Document>("balances");
    let bin_a_id = key.located_balance_id(BIN_A);
    let bin_b_id = key.located_balance_id(BIN_B);
    balances
        .insert_one(doc! {"_id": &bin_a_id, "schemaVersion": SCHEMA, "onHand": 3, "available": 2})
        .await
        .unwrap();
    let balance = |id: &Document| balances.find_one(doc! {"_id": id}).into_future();
    let original_bin_a = balance(&bin_a_id).await.unwrap().unwrap();
    let original_pool = balance(&pool_id).await.unwrap().unwrap();

    let api = crate::warehouse::routes(Router::new()).with_state(Inventory {
        db: db.clone(),
        auth: fixture_auth(
            SCOPE,
            None,
            &[
                "inventory.warehouse-stock.count.record",
                "inventory.warehouse-stock.count.reconcile",
                "inventory.warehouse-stock.transfer",
            ],
        ),
        stock_warehouse: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut server = tokio::task::JoinSet::new();
    server.spawn(async { axum::serve(listener, api).await });
    let root = format!("/v1/inventory/warehouses/{WAREHOUSE}");
    let counts = format!("{root}/stock-counts");
    let transfers = format!("{root}/stock-transfers");
    let call =
        |method, path, body| super::call(address, method, path, fixture_headers(SCOPE), Some(body));
    let count_id = Uuid::new_v4();
    let (status, _, _) = call(Method::POST, &counts, json!({
        "count_id": count_id, "location_id": BIN_A, "sku": stock.item.sku, "revision": null, "unit": "EA",
        "snapshot": {"warehouse_revision": 1, "stock_revision": 0},
        "observed_physical": "6", "reason": "Test observation"
    })).await;
    assert_eq!(status, StatusCode::CREATED);

    let outside = Command {
        bin: Some(Bin {
            warehouse_id: Uuid::new_v4(),
            location_id: BIN_A,
        }),
        ..first
    };
    assert_eq!(
        prepare_at(&store, None, &issued, &stock, outside).await,
        Err(Failure::Rejected(Reject::NotFound))
    );
    let wrong_unit = IssuedLine {
        unit: "KG",
        ..issued.clone()
    };
    assert_eq!(
        prepare_at(&store, None, &wrong_unit, &stock, first).await,
        Err(Failure::Rejected(Reject::InvalidSource))
    );
    let wrong_revision = Item {
        revision: Some("A".into()),
        ..stock.item.clone()
    };
    let wrong_source = IssuedLine {
        item: &wrong_revision,
        ..issued.clone()
    };
    assert!(matches!(
        prepare_at(&store, None, &wrong_source, &stock, first).await,
        Err(Failure::Rejected(_))
    ));

    let Prepare::Created(first) = prepare_at(&store, None, &issued, &stock, first)
        .await
        .unwrap()
    else {
        panic!("expected prepared lot");
    };
    let first = first.command;
    assert_eq!(
        balance(&bin_a_id).await.unwrap(),
        Some(original_bin_a.clone())
    );
    assert_eq!(
        db.collection::<Document>(LINES)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );

    // A prepared intent is not permission to post to a now-inactive bin.
    let set_active = |active| {
        layouts
            .update_one(
                doc! {"_id": &layout_id},
                doc! {"$set": {"locations.0.active": active}},
            )
            .into_future()
    };
    set_active(false).await.unwrap();
    let post = |command: Command| store.post(command.into(), &issued, &stock, ActorKind::User);
    assert_eq!(
        post(first).await,
        Err(Failure::Rejected(Reject::DestinationUnavailable))
    );
    assert_eq!(balance(&bin_a_id).await.unwrap(), Some(original_bin_a));
    set_active(true).await.unwrap();

    // Competing duplicate confirmation and transfer share the warehouse fence.
    // The incoming lot cannot make the attempted three-piece transfer eligible.
    let (one, two, (status, _, _)) = tokio::join!(
        post(first),
        post(first),
        call(
            Method::POST,
            &transfers,
            json!({
                "movement_id": Uuid::new_v4(), "source_location_id": BIN_A, "destination_location_id": BIN_B,
                "expected_revision": 1, "sku": stock.item.sku, "revision": null, "quantity": "3",
                "business_reference": "MOVE-TEST"
            })
        )
    );
    assert_eq!(status, StatusCode::CONFLICT);
    let posted = match (one.unwrap(), two.unwrap()) {
        (Post::Created(posted), Post::Replay(replay))
        | (Post::Replay(replay), Post::Created(posted)) => {
            assert_eq!(replay, posted);
            posted
        }
        _ => panic!("expected exactly one post and one replay"),
    };
    let snapshot = posted.bin_stock.unwrap();
    assert!(snapshot.matches(4));
    assert_eq!(
        (
            snapshot.after.physical,
            snapshot.after.reserved,
            snapshot.after.stock_revision
        ),
        (7, 5, 1)
    );
    assert!(balance(&bin_b_id).await.unwrap().is_none());
    assert_eq!(balance(&pool_id).await.unwrap(), Some(original_pool));
    let reconciliation = format!("{counts}/{count_id}/reconciliation");
    let (status, _, body) = call(
        Method::PUT,
        &reconciliation,
        json!({
            "movement_id": Uuid::new_v4(), "reason": "Old count"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "stale_snapshot");

    // The same line can take a distinct unlocated lot; its physical check
    // accounts only for the holds actually in the pool.
    let pool = prepare_new(
        &store,
        command(SCOPE, 12, "2"),
        Some(first.receipt_id),
        &stock,
    )
    .await;
    assert!(matches!(post(pool).await.unwrap(), Post::Created(_)));
    assert_eq!(
        balance(&pool_id).await.unwrap().unwrap().get_i32("onHand"),
        Ok(10)
    );
    let last = Command {
        bin: bin(BIN_B),
        ..command(SCOPE, 13, "6")
    };
    let Prepare::Created(last) = prepare_at(&store, Some(pool.receipt_id), &issued, &stock, last)
        .await
        .unwrap()
    else {
        panic!("expected prepared lot");
    };
    let last = last.command;
    let ledger = db.collection::<Document>(LEDGER);
    let movement_id = doc! {"stock": &pool_id, "kind": "purchase-receipt", "receiptId": last.receipt_id.to_string()};
    ledger.insert_one(doc! {"_id": &movement_id}).await.unwrap();
    assert_eq!(post(last).await, Err(Failure::Unavailable));
    assert!(balance(&bin_b_id).await.unwrap().is_none());
    assert!(
        store
            .reopen(last.selection())
            .await
            .unwrap()
            .unwrap()
            .confirmed
            .is_none()
    );
    assert_eq!(
        store
            .allocation(last.sales, PLAN, PURCHASE)
            .await
            .unwrap()
            .unwrap()
            .open,
        6
    );
    ledger.delete_one(doc! {"_id": &movement_id}).await.unwrap();
    let Post::Created(last_saved) = post(last).await.unwrap() else {
        panic!("expected post after rollback")
    };
    assert_eq!(last_saved.effect.line.located, 10);
    assert_eq!(last_saved.effect.line_open, 0);
    for selected_bin in [None, bin(BIN_B)] {
        let excess = Command {
            bin: selected_bin,
            ..command(SCOPE, 14, "1")
        };
        assert_eq!(
            prepare_at(&store, Some(last.receipt_id), &issued, &stock, excess).await,
            Err(Failure::Rejected(Reject::OverReceipt))
        );
    }
    let checkpoint = store
        .receipt_checkpoint(last.selection(), &issued)
        .await
        .unwrap();
    assert_eq!((checkpoint.accepted, checkpoint.sequence), (12, 3));
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "purchase-receipt"})
            .await
            .unwrap(),
        3
    );
    if drop_database {
        db.drop().await.unwrap();
    }
}
