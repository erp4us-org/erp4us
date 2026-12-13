use super::super::production::{POSTINGS, ResultOfPosting};
use super::*;
use crate::{
    production_wire::posting::tests::fixture,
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
    let (uri, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    store.initialize_production_proof().await.unwrap();
    let mut first = command(SCOPE, 11, "4");
    first.bin = bin(BIN_A);
    let stock = stock(first, "NM-ENDPLATE");
    let issued = source(first, &stock.item);
    let pool_id = stock_key(&stock);
    seed_tracked_endplates(&db, first, &pool_id).await;
    let (mut event, _) = fixture();
    event.tenant_id = Some(SCOPE.tenant);
    event.organization_id = Some(SCOPE.organization);
    event.message_type = format!(
        "v1.business.{}.manufacturing.event.production-run.completion-recorded.v1",
        SCOPE.tenant
    );
    event.payload.plan_id = PLAN;
    event.payload.order_id = ORDER;
    event.payload.line_id = LINE;
    event.payload.sku = "NM-1000".into();
    let mut envelope = serde_json::to_value(&event).unwrap();
    envelope["payload"]["inputs"] =
        json!([{"sku": stock.item.sku, "revision": null, "pieces": "20"}]);
    let delivery = || serde_json::from_value(envelope.clone()).unwrap();
    let output = Item {
        sku: event.payload.sku.clone(),
        revision: Some("A".into()),
    };
    let reservation = sales_key(first.sales);
    let output_id = Warehouse {
        tenant: SCOPE.tenant,
        organization: SCOPE.organization,
        id: WAREHOUSE,
    }
    .stock_key(&output.sku, output.revision.as_deref());
    crate::preview::seed_balance(&db, output_id.clone(), 0, true)
        .await
        .unwrap();
    db.collection::<Document>("material_plans").update_one(doc! {"_id": &reservation}, doc! {
        "$set": {
            "plan.created_at": "2026-11-28T08:00:00Z",
            "plan.production": [{"sku": &output.sku, "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"}],
            "structure": [{"item": {"sku": &stock.item.sku, "revision": Bson::Null}, "per_parent": 2, "children": []}],
        },
        "$pop": {"plan.materials": 1},
    }).await.unwrap();
    let ready = || store.observe_before_production(SCOPE, ORDER, LINE, &output);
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
    let observed = ready().await.unwrap();
    assert_eq!(
        (
            observed.inputs[&stock.item].held,
            observed.inputs[&stock.item].missing
        ),
        (12, 8)
    );
    assert_eq!(
        store.post_production_proof(delivery()).await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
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

    let observed = ready().await.unwrap();
    assert_eq!(
        (
            observed.inputs[&stock.item].held,
            observed.inputs[&stock.item].missing
        ),
        (20, 0)
    );
    let mut wrong_line: Envelope<crate::production_wire::CompletionRecorded> = delivery();
    wrong_line.payload.line_id = Uuid::new_v4();
    assert_eq!(
        store.post_production_proof(wrong_line).await,
        Err(Failure::Rejected(Reject::NotFound))
    );
    let mut stale: Envelope<crate::production_wire::CompletionRecorded> = delivery();
    stale.payload.plan_id = Uuid::new_v4();
    assert_eq!(
        store.post_production_proof(stale).await,
        Err(Failure::Rejected(Reject::InvalidSource))
    );
    let mut wrong_org: Envelope<crate::production_wire::CompletionRecorded> = delivery();
    wrong_org.organization_id = Some(Uuid::new_v4());
    assert_eq!(
        store.post_production_proof(wrong_org).await,
        Err(Failure::Rejected(Reject::NotFound))
    );

    let before_a = balance(&bin_a_id).await.unwrap();
    let before_b = balance(&bin_b_id).await.unwrap();
    let before_pool = balance(&pool_id).await.unwrap();
    let before_output = balance(&output_id).await.unwrap();
    set_active(false).await.unwrap();
    assert_eq!(ready().await, Err(Failure::Rejected(Reject::InvalidState)));
    assert_eq!(
        store.post_production_proof(delivery()).await,
        Err(Failure::Rejected(Reject::InvalidState))
    );
    set_active(true).await.unwrap();

    // Fail an output-ledger insert after the bin debits were staged.
    let posting_key = doc! {"stock": &output_id, "kind": "production-posting",
    "planId": PLAN.to_string(), "sku": &output.sku, "revision": &output.revision};
    ledger.insert_one(doc! {"_id": &posting_key}).await.unwrap();
    assert_eq!(
        store.post_production_proof(delivery()).await,
        Err(Failure::Unavailable)
    );
    ledger.delete_one(doc! {"_id": &posting_key}).await.unwrap();
    for (id, before) in [
        (&bin_a_id, before_a),
        (&bin_b_id, before_b),
        (&pool_id, before_pool),
        (&output_id, before_output),
    ] {
        assert_eq!(balance(id).await.unwrap(), before);
    }
    let postings = db.collection::<Document>(POSTINGS);
    assert_eq!(postings.count_documents(doc! {}).await.unwrap(), 0);
    assert_eq!(
        store
            .allocation(last.sales, PLAN, PURCHASE)
            .await
            .unwrap()
            .unwrap()
            .held,
        20
    );

    let count_id = Uuid::new_v4();
    let (status, _, _) = call(Method::POST, &counts, json!({
        "count_id": count_id, "location_id": BIN_B, "sku": stock.item.sku, "revision": null, "unit": "EA",
        "snapshot": {"warehouse_revision": 1, "stock_revision": 1},
        "observed_physical": "7", "reason": "Count discrepancy before production"
    })).await;
    assert_eq!(status, StatusCode::CREATED);
    let (first_result, second_result) = tokio::join!(
        store.post_production_proof(delivery()),
        store.post_production_proof(delivery())
    );
    let committed = match (first_result.unwrap(), second_result.unwrap()) {
        (ResultOfPosting::Created(original), ResultOfPosting::Replay(replay))
        | (ResultOfPosting::Replay(replay), ResultOfPosting::Created(original)) => {
            assert_eq!(original, replay);
            original
        }
        other => panic!("expected one located posting and one replay: {other:?}"),
    };
    let client = Client::with_uri_str(&uri).await.unwrap();
    let restarted = Store::open(&test_database(&client, db.name()))
        .await
        .unwrap();
    assert_eq!(
        restarted.post_production_proof(delivery()).await,
        Ok(ResultOfPosting::Replay(committed.clone()))
    );
    assert_eq!(post(last).await, Ok(Post::Replay(last_saved)));
    assert_eq!(
        store.allocation(last.sales, PLAN, PURCHASE).await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
    assert_eq!(
        store
            .receipt_checkpoint(last.selection(), &issued)
            .await
            .unwrap()
            .accepted,
        12
    );
    assert_eq!(postings.count_documents(doc! {}).await.unwrap(), 1);
    assert_eq!(
        ready().await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
    let (status, _, body) = call(
        Method::PUT,
        &format!("{counts}/{count_id}/reconciliation"),
        json!({"movement_id": Uuid::new_v4(), "reason": "Old count"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "stale_snapshot");

    for (id, physical, available, revision) in [
        (&bin_a_id, 3, 2, Some(2)),
        (&bin_b_id, 0, 0, Some(2)),
        (&pool_id, 0, 0, None),
        (&output_id, 10, 0, None),
    ] {
        let row = balance(id).await.unwrap().unwrap();
        assert_eq!(row.get_i32("onHand"), Ok(physical));
        assert_eq!(row.get_i32("available"), Ok(available));
        assert_eq!(row.get_i32("stockRevision").ok(), revision);
    }
    for (receipt, location, quantity) in
        [(first.receipt_id, BIN_A, -4), (last.receipt_id, BIN_B, -6)]
    {
        assert_eq!(ledger.count_documents(doc! {
            "_id.stock": &pool_id, "_id.kind": "production-posting", "_id.receiptId": receipt.to_string(),
            "sourceLocationId": location.to_string(), "postingId": committed.get_str("postingId").unwrap(),
            "planId": PLAN.to_string(), "quantity": quantity,
        }).await.unwrap(), 1);
    }
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "production-posting"})
            .await
            .unwrap(),
        4
    );
    let reservation_after = db
        .collection::<Document>("reservations")
        .find_one(doc! {"_id": &reservation})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            reservation_after.get_i32("reserved"),
            reservation_after.get_i32("outstanding")
        ),
        (Ok(10), Ok(0))
    );
    if drop_database {
        db.drop().await.unwrap();
    }
}
