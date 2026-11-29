use super::*;
use crate::{
    material_plan::persist_test_plan,
    query::Inventory,
    receipt::{
        application::Owner,
        http::{self, ALLOCATION_PERMISSION},
        source::{fixture_auth, fixture_headers},
    },
};
use erp4us_identity::Scope;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const POST: &str = "inventory.purchase-receipt.post";

async fn serve(
    store: &Store,
    scope: Scope,
    permissions: &[&str],
    epoch: Option<Uuid>,
    tasks: &mut JoinSet<std::io::Result<()>>,
) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = http::router(
        store.clone(),
        fixture_auth(scope, None, permissions),
        Owner::Loopback(address), // This read must not need or call the Procurement peer.
        epoch,
    );
    tasks.spawn(async { axum::serve(listener, router).await });
    address
}

async fn get(address: SocketAddr, path: &str, scope: Scope) -> (StatusCode, Value) {
    let (status, _, body) = call(address, Method::GET, path, fixture_headers(scope), None).await;
    (status, body)
}

fn materials(held: &str, missing: &str) -> Value {
    json!([
        {"sku": "NM-ENDPLATE", "required": "20", "held": held, "missing": missing},
        {"sku": "NM-SCREW", "required": "10", "held": "0", "missing": "10"},
    ])
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn current_allocation_reads_real_holds_and_fails_closed_on_gaps() {
    let (uri, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    let epoch = Uuid::new_v4();
    let mut tasks = JoinSet::new();
    let address = serve(
        &store,
        SCOPE,
        &[ALLOCATION_PERMISSION],
        Some(epoch),
        &mut tasks,
    )
    .await;
    let path = format!("/v1/inventory/reservations/{ORDER}/{LINE}/material-allocation");
    let without_epoch = serve(&store, SCOPE, &[ALLOCATION_PERMISSION], None, &mut tasks).await;
    assert_eq!(
        call_raw(
            without_epoch,
            Method::GET,
            &path,
            fixture_headers(SCOPE),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let (status, headers, body) = call(address, Method::GET, &path, HeaderMap::new(), None).await;
    assert_eq!((status, body), (StatusCode::UNAUTHORIZED, Value::Null));
    assert_eq!(headers.get(header::WWW_AUTHENTICATE).unwrap(), "Bearer");

    let sample = command(SCOPE, 11, "6");
    let warehouse = Warehouse {
        tenant: SCOPE.tenant,
        organization: SCOPE.organization,
        id: WAREHOUSE,
    };
    let selector = doc! {"_id": sales_key(sample.sales)};
    let reservations = db.collection::<Document>("reservations");
    for (sku, revision, available) in [
        ("NM-ENDPLATE", None, 8),
        ("NM-SCREW", None, 0),
        ("NM-1100", Some("A"), 0),
        ("NM-COVERED", Some("A"), 10),
        ("NM-NOT-NEEDED", None, 0),
    ] {
        db.collection::<Document>("balances")
            .insert_one(doc! {"_id": warehouse.stock_key(sku, revision),
            "schemaVersion": SCHEMA, "available": available, "expected": 0})
            .await
            .unwrap();
    }
    reservations
        .insert_one(doc! {
            "_id": sales_key(sample.sales), "schemaVersion": SCHEMA,
            "sourceEventId": SOURCE_EVENT.to_string(), "reserved": 0, "outstanding": 10,
            "stock": warehouse.stock_key("NM-1000", Some("A")),
        })
        .await
        .unwrap();
    let unestablished = (
        StatusCode::CONFLICT,
        json!({"code": "material_allocation_not_established"}),
    );
    assert_eq!(get(address, &path, SCOPE).await, unestablished);
    let pinned = serde_json::from_value(json!({
        "sku": "NM-1000", "revision": "A", "pieces": "10", "tree": [
            {"sku": "NM-ENDPLATE", "revision": null, "pieces": "10", "children": []},
            {"sku": "NM-1100", "revision": "A", "pieces": "10", "children": [
                {"sku": "NM-ENDPLATE", "revision": null, "pieces": "10", "children": []}
            ]},
            {"sku": "NM-COVERED", "revision": "A", "pieces": "10", "children": [
                {"sku": "NM-NOT-NEEDED", "revision": null, "pieces": "10", "children": []}
            ]},
            {"sku": "NM-SCREW", "revision": null, "pieces": "10", "children": []}
        ]
    }))
    .unwrap();
    let state = Inventory {
        db: db.clone(),
        auth: fixture_auth(SCOPE, None, &[ALLOCATION_PERMISSION]),
        allocation_epoch: Some(epoch),
    };
    let plan_id = persist_test_plan(&state, SCOPE, ORDER, LINE, pinned).await;
    let plans = db.collection::<Document>("material_plans");
    let historical = plans.find_one(selector.clone()).await.unwrap().unwrap();
    assert_eq!(
        historical.get_document("leafShortagePathsV1"),
        Ok(&doc! {
            "NM-ENDPLATE": [{"positions": [1], "initial_missing": 2},
                           {"positions": [2, 1], "initial_missing": 10}],
            "NM-SCREW": [{"positions": [4], "initial_missing": 10}],
        }),
    );
    let (status, before) = get(address, &path, SCOPE).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    let as_of = before["snapshot_at"].as_str().unwrap();
    let before_time = OffsetDateTime::parse(as_of, &Rfc3339).unwrap();
    assert!(as_of.ends_with('Z'));
    assert_eq!(
        before,
        json!({
            "order_id": ORDER, "line_id": LINE, "plan_id": plan_id, "warehouse_id": WAREHOUSE,
            "product_sku": "NM-1000", "product_revision": "A", "allocation_revision": plan_id,
            "snapshot_at": as_of, "unit": "EA", "materials": materials("8", "12")
        })
    );

    let receiver_only = serve(
        &store,
        SCOPE,
        &[POST, "inventory.purchase-receipt.read"],
        Some(epoch),
        &mut tasks,
    )
    .await;
    let denial = (StatusCode::FORBIDDEN, Value::Null);
    assert_eq!(get(receiver_only, &path, SCOPE).await, denial);
    for foreign in [
        Scope {
            tenant: Uuid::new_v4(),
            ..SCOPE
        },
        Scope {
            organization: Uuid::new_v4(),
            ..SCOPE
        },
    ] {
        assert_eq!(get(address, &path, foreign).await, denial);
        let foreign_reader = serve(
            &store,
            foreign,
            &[ALLOCATION_PERMISSION],
            Some(epoch),
            &mut tasks,
        )
        .await;
        assert_eq!(
            get(foreign_reader, &path, foreign).await,
            (StatusCode::NOT_FOUND, Value::Null)
        );
    }
    for (path, body) in [
        (format!("{path}?limit=1"), None),
        (path.clone(), Some(json!({}))),
    ] {
        assert_eq!(
            call(address, Method::GET, &path, fixture_headers(SCOPE), body)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }

    let destination = stock(sample, "NM-ENDPLATE");
    let balances = db.collection::<Document>("balances");
    let balance = doc! {"_id": stock_key(&destination)};
    balances
        .update_one(balance.clone(), doc! {"$set": {"expected": 12}})
        .await
        .unwrap();
    let issued = IssuedLine {
        plan: plan_id,
        ..source(sample, &destination.item)
    };
    let Prepare::Created(intent) = store
        .prepare(preparation(sample, None), &issued, &destination)
        .await
        .unwrap()
    else {
        panic!("expected prepared receipt")
    };
    let (status, expected_only) = get(address, &path, SCOPE).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(expected_only["materials"], before["materials"]);
    assert_eq!(
        expected_only["allocation_revision"],
        before["allocation_revision"]
    );

    let (posted, during) = tokio::join!(
        store.post(intent.command, &issued, &destination, ActorKind::User),
        get(address, &path, SCOPE),
    );
    let Post::Created(posted) = posted.unwrap() else {
        panic!("expected committed lot")
    };
    assert_eq!(posted.effect.plan_held, 14);
    let (status, after) = get(address, &path, SCOPE).await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["materials"], materials("14", "6"));
    assert_ne!(after["allocation_revision"], before["allocation_revision"]);
    assert!(
        OffsetDateTime::parse(after["snapshot_at"].as_str().unwrap(), &Rfc3339).unwrap()
            >= before_time
    );
    assert_eq!(during.0, StatusCode::OK);
    assert!(
        [&before, &after]
            .into_iter()
            .any(|snapshot| during.1["materials"] == snapshot["materials"]
                && during.1["allocation_revision"] == snapshot["allocation_revision"])
    );
    assert_eq!(
        store
            .post(intent.command, &issued, &destination, ActorKind::User)
            .await,
        Ok(Post::Replay(posted))
    );
    assert_eq!(
        plans.find_one(selector.clone()).await.unwrap(),
        Some(historical)
    );
    let ledger = store.majority_read(LEDGER);
    // The ledger uses a compound receipt key; this dedicated DB contains only this fixture.
    let booked = doc! {"_id.kind": "purchase-receipt"};
    assert_eq!(ledger.count_documents(booked.clone()).await.unwrap(), 1);
    let actual = ledger.find_one(booked).await.unwrap().unwrap();
    assert_eq!(actual.get_i32("quantity"), Ok(6));
    assert_eq!(
        actual.get_document("_id").unwrap().get("stock"),
        balance.get("_id")
    );
    assert_eq!(
        balances
            .find_one(balance)
            .await
            .unwrap()
            .unwrap()
            .get_i32("available"),
        Ok(0)
    );

    let reconnected = Client::with_uri_str(&uri).await.unwrap();
    let reopened = Store::open(&test_database(&reconnected, db.name()))
        .await
        .unwrap();
    let after_reopen = serve(
        &reopened,
        SCOPE,
        &[ALLOCATION_PERMISSION],
        Some(epoch),
        &mut tasks,
    )
    .await;
    let (status, read_again) = get(after_reopen, &path, SCOPE).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        read_again["allocation_revision"],
        after["allocation_revision"]
    );
    assert_eq!(read_again["materials"], after["materials"]);
    let rotated = serve(
        &reopened,
        SCOPE,
        &[ALLOCATION_PERMISSION],
        Some(Uuid::new_v4()),
        &mut tasks,
    )
    .await;
    assert_eq!(get(rotated, &path, SCOPE).await, unestablished);

    let Prepare::Created(next) = reopened
        .prepare(
            preparation(sample, Some(intent.command.receipt_id)),
            &issued,
            &destination,
        )
        .await
        .unwrap()
    else {
        panic!("expected second prepared lot")
    };
    assert!(matches!(
        reopened
            .post(next.command, &issued, &destination, ActorKind::User)
            .await
            .unwrap(),
        Post::Created(_)
    ));
    let (status, complete) = get(after_reopen, &path, SCOPE).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(complete["materials"], materials("20", "0"));
    assert_ne!(
        complete["allocation_revision"],
        after["allocation_revision"]
    );

    assert!(
        crate::cancellation::cancel(&db, sales_key(sample.sales))
            .await
            .is_err()
    );
    let lines = db.collection::<Document>(LINES);
    let receipt_row = doc! {"_id": row_key(&PlanRowKey {
        sales: sample.sales, plan: plan_id, stock: destination,
    })};
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, Value::Null);
    let record = lines
        .find_one_and_delete(receipt_row)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(get(after_reopen, &path, SCOPE).await, unavailable);
    lines.insert_one(record).await.unwrap();
    reservations
        .update_one(
            selector,
            doc! {"$set": {RECEIPT_GUARD: Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    assert_eq!(get(after_reopen, &path, SCOPE).await, unavailable);
    tasks.shutdown().await;
    if drop_database {
        db.drop().await.unwrap();
    }
}
