use super::*;
use crate::{netting::Item, preview::Warehouse};
use erp4us_messaging::{Contract, Delivery, Envelope, stream};
use mongodb::{Client, bson, bson::Bson, options::DatabaseOptions};
use serde_json::{Value, json};

mod checkpoint;
mod novamotion;
#[path = "../../../../../tests/integration/receipt_transport.rs"]
mod transport;

const SCOPE: erp4us_identity::Scope = erp4us_identity::Scope {
    tenant: Uuid::from_u128(1),
    organization: Uuid::from_u128(2),
    actor: Uuid::from_u128(3),
};
const ORDER: Uuid = Uuid::from_u128(4);
const LINE: Uuid = Uuid::from_u128(5);
const PLAN: Uuid = Uuid::from_u128(6);
const WAREHOUSE: Uuid = Uuid::from_u128(7);
const SOURCE_EVENT: Uuid = Uuid::from_u128(8);
const PURCHASE: PurchaseLine = PurchaseLine {
    order: Uuid::from_u128(9),
    line: Uuid::from_u128(10),
};

fn command(scope: erp4us_identity::Scope, id: u128, pieces: &str) -> Command {
    Command::new(scope, ORDER, LINE, PURCHASE, Uuid::from_u128(id), pieces).unwrap()
}

fn preparation(command: Command, acknowledged: Option<Uuid>) -> Preparation {
    Preparation::new(
        command.selection(),
        acknowledged,
        &command.pieces.to_string(),
    )
    .unwrap()
}

async fn prepare_new(
    store: &Store,
    command: Command,
    acknowledged: Option<Uuid>,
    destination: &StockKey,
) -> Command {
    let Prepare::Created(intent) = store
        .prepare(
            preparation(command, acknowledged),
            &source(command, &destination.item),
            destination,
        )
        .await
        .unwrap()
    else {
        panic!("expected a new prepared lot");
    };
    intent.command
}

fn stock(command: Command, sku: &str) -> StockKey {
    StockKey {
        scope: command.sales.scope,
        warehouse: WAREHOUSE,
        item: Item {
            sku: sku.to_owned(),
            revision: None,
        },
    }
}

fn source(command: Command, item: &Item) -> IssuedLine<'_> {
    IssuedLine {
        scope: command.sales.scope,
        actor: command.actor,
        plan: PLAN,
        purchase: command.purchase,
        item,
        unit: "EA",
        ordered: 12,
    }
}

fn plan_record(command: Command) -> Document {
    doc! {
        "_id": sales_key(command.sales), "schemaVersion": SCHEMA,
        "plan": {
            "id": PLAN.to_string(), "order_id": ORDER.to_string(), "line_id": LINE.to_string(),
            "warehouse_id": WAREHOUSE.to_string(), "source_event_id": SOURCE_EVENT.to_string(),
            "unit": "EA", "sku": "NM-1000", "product_revision": "A", "pieces": "10",
            "materials": [
                {"sku": "NM-ENDPLATE", "revision": Bson::Null, "requested": "20", "reserved": "8", "uncovered": "12"},
                {"sku": "NM-SCREW", "revision": Bson::Null, "requested": "12", "reserved": "0", "uncovered": "12"},
            ],
        },
        "handoff": {"pending": false, "envelope": "original handoff stays unchanged"},
    }
}

fn test_database(client: &Client, name: &str) -> Database {
    client.database_with_options(
        name,
        DatabaseOptions::builder()
            .write_concern(majority_write())
            .build(),
    )
}

const RECEIPT_TEST_DB_PREFIX: &str = "inventory_receipt_test_";

fn is_receipt_fixture_database(name: &str) -> bool {
    name.strip_prefix(RECEIPT_TEST_DB_PREFIX)
        .and_then(|suffix| Uuid::try_parse(suffix).ok().map(|id| (suffix, id)))
        .is_some_and(|(suffix, id)| id.get_version_num() == 4 && id.simple().to_string() == suffix)
}

async fn receipt_fixture() -> (String, Database, bool) {
    let uri = std::env::var("INVENTORY_RECEIPT_TEST_MONGO_URI").expect("dedicated test Mongo URI");
    let client = Client::with_uri_str(&uri)
        .await
        .expect("valid test Mongo settings");
    // The managed container provides a database-scoped readWrite user. It
    // removes the container itself, so no database-drop grant is needed.
    let managed = client.default_database();
    let name = match &managed {
        Some(db) if is_receipt_fixture_database(db.name()) => db.name().to_owned(),
        Some(_) => panic!("managed Mongo fixture requires a generated receipt test database"),
        None => format!("{RECEIPT_TEST_DB_PREFIX}{}", Uuid::new_v4().simple()),
    };
    (uri, test_database(&client, &name), managed.is_none())
}

#[test]
fn accepts_only_generated_names_for_a_managed_receipt_database() {
    assert!(is_receipt_fixture_database(&format!(
        "{RECEIPT_TEST_DB_PREFIX}{}",
        Uuid::new_v4().simple()
    )));
    for name in [
        "inventory",
        "admin",
        "inventory_receipt_test_",
        "inventory_receipt_test_00000000000000000000000000000000",
        "inventory_receipt_test_dcd810bb-f4f6-4613-81c2-9b92c57d2ec4",
    ] {
        assert!(!is_receipt_fixture_database(name));
    }
}

async fn seed_waiting_plan(db: &Database, command: Command) {
    db.collection::<Document>("material_plans")
        .insert_one(plan_record(command))
        .write_concern(majority_write())
        .await
        .unwrap();
    db.collection::<Document>("reservations")
        .insert_one(doc! {
            "_id": sales_key(command.sales), "schemaVersion": SCHEMA, "materialPlanId": PLAN.to_string(),
            "sourceEventId": SOURCE_EVENT.to_string(), "reserved": 0, "outstanding": 10,
            "stock": Warehouse { tenant: SCOPE.tenant, organization: SCOPE.organization, id: WAREHOUSE }
                .stock_key("NM-1000", Some("A")),
        })
        .write_concern(majority_write())
        .await
        .unwrap();
}

async fn seed_waiting_endplates(db: &Database, command: Command, component: &Document) {
    seed_waiting_plan(db, command).await;
    db.collection::<Document>("balances")
        .insert_one(doc! {"_id": component, "schemaVersion": SCHEMA, "available": 0, "expected": 0})
        .write_concern(majority_write())
        .await
        .unwrap();
    db.collection::<Document>(LEDGER)
        .insert_one(doc! {
            "_id": {"stock": component, "kind": "preview-opening"},
            "schemaVersion": SCHEMA, "quantity": 8,
        })
        .write_concern(majority_write())
        .await
        .unwrap();
}

async fn seed_tracked_endplates(db: &Database, command: Command, component: &Document) {
    crate::preview::seed_balance(db, component.clone(), 8, true)
        .await
        .unwrap();
    // This test fixture supplies the plan/reservation that netting would pin.
    // Its original eight pieces are held, not added to physical twice.
    seed_waiting_plan(db, command).await;
    let updated = db
        .collection::<Document>("balances")
        .update_one(
            doc! {"_id": component, "available": 8, "onHand": 8},
            doc! {"$set": {"available": 0}},
        )
        .await
        .unwrap();
    assert_eq!(updated.modified_count, 1);
}

#[test]
fn physical_update_preserves_legacy_absence_and_rejects_bad_evidence() {
    let mut filter = doc! {};
    assert_eq!(
        physical_after_receipt(&doc! {}, 0, 8, 6, &mut filter),
        Ok(None)
    );
    assert_eq!(filter, doc! {"onHand": {"$exists": false}});
    assert_eq!(
        physical_after_receipt(&doc! {"onHand": 8}, 0, 8, 6, &mut filter),
        Ok(Some(14))
    );
    assert_eq!(filter, doc! {"onHand": 8});
    for balance in [
        doc! {"onHand": 7},
        doc! {"onHand": Bson::Null},
        doc! {"onHand": i32::MAX},
    ] {
        assert_eq!(
            physical_after_receipt(&balance, 0, 8, 6, &mut doc! {}),
            Err(Reject::InvalidState)
        );
    }
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_observes_committed_held_inputs_for_the_frozen_run() {
    use crate::{
        material_plan::shortages,
        query::Inventory,
        receipt::source::{fixture_auth, fixture_headers},
    };
    use axum::{
        extract::{Path, State},
        http::StatusCode,
    };

    let (_, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    let command = command(SCOPE, 11, "6");
    let frame = Item {
        sku: "NM-1100".into(),
        revision: Some("A".into()),
    };
    let destination = stock(command, "NM-ENDPLATE");
    let plate_key = stock_key(&destination);
    seed_tracked_endplates(&db, command, &plate_key).await;
    let plans = db.collection::<Document>("material_plans");
    let filter = doc! {"_id": sales_key(command.sales)};
    // Keep the frame branch of the frozen structure in this isolated fixture.
    // The separate browser/contract fixtures cover the full NovaMotion BOM.
    plans
        .update_one(
            filter.clone(),
            doc! {"$set": {
                "plan.created_at": "2026-11-28T08:00:00Z",
                "plan.production": [
                    {"sku": "NM-1000", "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"},
                    {"sku": "NM-1100", "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"},
                ],
                "plan.materials": [
                    {"sku": "NM-ENDPLATE", "revision": Bson::Null, "requested": "20", "reserved": "8", "uncovered": "12"},
                ],
                "structure": [{
                    "item": {"sku": "NM-1100", "revision": "A"}, "per_parent": 1,
                    "children": [{"item": {"sku": "NM-ENDPLATE", "revision": Bson::Null}, "per_parent": 2, "children": []}],
                }],
            }},
        )
        .await
        .unwrap();
    db.collection::<Document>("balances")
        .update_one(doc! {"_id": &plate_key}, doc! {"$set": {"expected": 200}})
        .await
        .unwrap();
    let original = plans.find_one(filter.clone()).await.unwrap().unwrap();
    let route = async |scope, grants: &[&str], plan: Uuid, line: Uuid| {
        shortages::get(
            State(Inventory {
                db: db.clone(),
                auth: fixture_auth(SCOPE, None, grants),
                stock_warehouse: None,
            }),
            fixture_headers(scope),
            Ok(Path((
                ORDER.to_string(),
                line.to_string(),
                plan.to_string(),
            ))),
        )
        .await
        .map(|body| serde_json::to_value(body.0).unwrap())
    };
    let both = ["inventory.material-plan.read", "manufacturing.plan.read"];
    let frozen = async || route(SCOPE, &both, PLAN, LINE).await.unwrap();
    let explanation = frozen().await;
    assert_eq!(explanation["basis"], "frozen_net_plan");
    assert_eq!(explanation["current_allocation"], "not_evaluated");
    assert_eq!(
        explanation["expected_open_purchase_supply"],
        "not_evaluated"
    );
    assert_eq!(explanation["unit"], "EA");
    assert_eq!(
        explanation["shortages"],
        json!([{
            "sku": "NM-ENDPLATE", "requested": "20", "reserved": "8", "uncovered": "12",
            "parent_paths": [[{"sku": "NM-1000", "revision": "A"}, {"sku": "NM-1100", "revision": "A"}]],
        }])
    );
    for grant in both {
        assert_eq!(
            route(SCOPE, &[grant], PLAN, LINE).await,
            Err(StatusCode::FORBIDDEN)
        );
    }
    assert_eq!(
        route(SCOPE, &both, WAREHOUSE, LINE).await,
        Err(StatusCode::CONFLICT)
    );
    assert_eq!(
        route(SCOPE, &both, PLAN, WAREHOUSE).await,
        Err(StatusCode::NOT_FOUND)
    );
    let physical = async || {
        let balance = store
            .majority_read("balances")
            .find_one(doc! {"_id": &plate_key})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(balance.get_i32("available"), Ok(0));
        assert_eq!(balance.get_i32("expected"), Ok(200));
        balance.get_i32("onHand").unwrap()
    };
    let plates = async || {
        let observation = store
            .observe_before_production(SCOPE, ORDER, LINE, &frame)
            .await
            .unwrap();
        assert_eq!(observation.plan, PLAN);
        assert_eq!(observation.output_pieces, 10);
        let row = &observation.inputs[&destination.item];
        assert_eq!(row.required, 20);
        (row.held, row.missing)
    };
    let live = async || {
        store
            .observe_leaf_allocation(SCOPE, ORDER, LINE, PLAN)
            .await
            .unwrap()
    };
    let leaf = async || {
        let snapshot = live().await;
        assert_eq!(snapshot.sku, "NM-1000");
        assert_eq!(snapshot.product_revision, "A");
        assert!(snapshot.observed_at.unix_timestamp() > 0);
        let LeafAllocation::Observed(leaves) = snapshot.allocation else {
            panic!("expected an observation for a waiting, tracked plan");
        };
        assert_eq!(leaves.len(), 1);
        let (sku, row) = &leaves[0];
        assert_eq!(sku, "NM-ENDPLATE");
        assert_eq!(row.required, 20);
        (row.held, row.missing)
    };
    assert_eq!(leaf().await, (8, 12));
    for (line, plan, reason) in [
        (LINE, WAREHOUSE, Reject::PlanIneligible),
        (WAREHOUSE, PLAN, Reject::NotFound),
    ] {
        assert_eq!(
            store
                .observe_leaf_allocation(SCOPE, ORDER, line, plan)
                .await
                .unwrap_err(),
            Failure::Rejected(reason)
        );
    }
    assert_eq!(plates().await, (8, 12));
    assert_eq!(physical().await, 8);
    for denied in [
        erp4us_identity::Scope {
            organization: WAREHOUSE,
            ..SCOPE
        },
        erp4us_identity::Scope {
            tenant: WAREHOUSE,
            ..SCOPE
        },
    ] {
        assert_eq!(
            route(denied, &both, PLAN, LINE).await,
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            shortages::read(&db, denied, ORDER, LINE, PLAN)
                .await
                .unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            store
                .observe_before_production(denied, ORDER, LINE, &frame)
                .await,
            Err(Failure::Rejected(Reject::NotFound))
        );
        assert_eq!(
            store
                .observe_leaf_allocation(denied, ORDER, LINE, PLAN)
                .await
                .unwrap_err(),
            Failure::Rejected(Reject::NotFound)
        );
    }
    let issued = source(command, &destination.item);
    let first = prepare_new(&store, command, None, &destination).await;
    assert_eq!(plates().await, (8, 12)); // Preparation and expected stock do not count.
    assert_eq!(leaf().await, (8, 12));
    assert_eq!(frozen().await, explanation);
    assert_eq!(physical().await, 8);
    let Post::Created(first_result) = store
        .post(first.into(), &issued, &destination, ActorKind::User)
        .await
        .unwrap()
    else {
        panic!("the first distinct lot must post");
    };
    assert_eq!(plates().await, (14, 6));
    assert_eq!(leaf().await, (14, 6));
    assert_eq!(frozen().await, explanation);
    assert_eq!(physical().await, 14);
    assert_eq!(
        store
            .post(first.into(), &issued, &destination, ActorKind::User)
            .await,
        Ok(Post::Replay(first_result))
    );
    assert_eq!(plates().await, (14, 6));
    assert_eq!(leaf().await, (14, 6));
    assert_eq!(physical().await, 14);
    let second = prepare_new(&store, command, Some(first.receipt_id), &destination).await;
    assert_ne!(first.receipt_id, second.receipt_id);
    assert!(matches!(
        store
            .post(second.into(), &issued, &destination, ActorKind::User)
            .await
            .unwrap(),
        Post::Created(_)
    ));
    assert_eq!(plates().await, (20, 0));
    assert_eq!(leaf().await, (20, 0));
    assert_eq!(frozen().await, explanation);
    assert_eq!(physical().await, 20);
    assert_eq!(
        plans.find_one(filter.clone()).await.unwrap(),
        Some(original.clone())
    );
    let ledger = store.majority_read(LEDGER);
    assert_eq!(ledger.count_documents(doc! {}).await.unwrap(), 3);
    let mut opening = doc! {"stock": &plate_key, "kind": "preview-opening"};
    let mut recorded = ledger
        .find_one(doc! {"_id": &opening})
        .await
        .unwrap()
        .unwrap()
        .get_i32("quantity")
        .unwrap();
    assert_eq!(recorded, 8);
    opening.insert("kind", "purchase-receipt");
    for lot in [first, second] {
        opening.insert("receiptId", lot.receipt_id.to_string());
        let pieces = ledger
            .find_one(doc! {"_id": &opening})
            .await
            .unwrap()
            .unwrap()
            .get_i32("quantity")
            .unwrap();
        assert_eq!(pieces, 6);
        recorded += pieces;
    }
    assert_eq!(recorded, physical().await);

    let balances = db.collection::<Document>("balances");
    for change in [
        doc! {"$unset": {"onHand": ""}},
        doc! {"$set": {"onHand": 19}},
    ] {
        balances
            .update_one(doc! {"_id": &plate_key}, change)
            .await
            .unwrap();
        assert_eq!(
            store
                .observe_before_production(SCOPE, ORDER, LINE, &frame)
                .await,
            Err(Failure::Rejected(Reject::InvalidState))
        );
        assert_eq!(
            store
                .observe_leaf_allocation(SCOPE, ORDER, LINE, PLAN)
                .await
                .unwrap_err(),
            Failure::Rejected(Reject::InvalidState)
        );
    }
    balances
        .update_one(doc! {"_id": &plate_key}, doc! {"$set": {"onHand": 20}})
        .await
        .unwrap();
    assert_eq!(plates().await, (20, 0));

    // Simulate an owner state with the plan no longer attached to the waiting
    // reservation. Even sufficient physical stock and an intact receipt
    // projection cannot prove a still-eligible hold after release.
    let reservations = db.collection::<Document>("reservations");
    let reservation = doc! {"_id": sales_key(command.sales)};
    reservations
        .update_one(reservation.clone(), doc! {"$unset": {"materialPlanId": ""}})
        .await
        .unwrap();
    assert!(matches!(
        live().await.allocation,
        LeafAllocation::Unavailable(Unresolved::NotWaiting)
    ));
    reservations
        .update_one(
            reservation,
            doc! {"$set": {"materialPlanId": PLAN.to_string()}},
        )
        .await
        .unwrap();

    plans
        .update_one(filter.clone(), doc! {"$unset": {"structure": ""}})
        .await
        .unwrap();
    assert!(matches!(
        live().await.allocation,
        LeafAllocation::Unavailable(Unresolved::MissingStructure)
    ));
    // Two distinct make branches with ten plates each still have one net row
    // and one receipt allocation. Use the same physical fixture to verify it.
    let branches = ["NM-1100", "NM-1200"];
    let structure = branches.map(|sku| doc! {
        "item": {"sku": sku, "revision": "A"}, "per_parent": 1,
        "children": [{"item": {"sku": "NM-ENDPLATE", "revision": Bson::Null}, "per_parent": 1, "children": []}],
    });
    let production = ["NM-1000", branches[0], branches[1]].map(|sku| {
        doc! {
            "sku": sku, "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10",
        }
    });
    plans
        .update_one(
            filter.clone(),
            doc! {"$set": {
                "structure": Vec::from(structure),
                "plan.production": Vec::from(production),
            }},
        )
        .await
        .unwrap();
    assert_eq!(leaf().await, (20, 0));
    plans.replace_one(filter, original).await.unwrap();

    db.collection::<Document>(LINES)
        .update_one(
            doc! {"_id": records::row_key(&PlanRowKey {
                sales: command.sales, plan: PLAN, stock: destination.clone(),
            })},
            doc! {"$set": {"stockKey.warehouseId": ORDER.to_string()}},
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .observe_before_production(SCOPE, ORDER, LINE, &frame)
            .await,
        Err(Failure::Rejected(Reject::InvalidState))
    );
    assert_eq!(
        store
            .observe_leaf_allocation(SCOPE, ORDER, LINE, PLAN)
            .await
            .unwrap_err(),
        Failure::Rejected(Reject::InvalidState)
    );
    if drop_database {
        db.drop().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_posts_leaf_production_once_and_recovers_the_original_result() {
    use super::production::{POSTINGS, ResultOfPosting};
    use crate::production_wire::posting::tests::fixture;

    let (uri, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    store.initialize_production_proof().await.unwrap();

    let command = command(SCOPE, 11, "6");
    let plates = stock(command, "NM-ENDPLATE");
    let plate_key = stock_key(&plates);
    seed_tracked_endplates(&db, command, &plate_key).await;
    let (mut event, mut plan) = fixture();
    event.tenant_id = Some(SCOPE.tenant);
    event.organization_id = Some(SCOPE.organization);
    event.message_type = format!(
        "v1.business.{}.manufacturing.event.production-run.completion-recorded.v1",
        SCOPE.tenant
    );
    event.payload.plan_id = PLAN;
    event.payload.order_id = ORDER;
    event.payload.line_id = LINE;
    let intent = serde_json::to_vec(&event).unwrap();
    let delivery = || serde_json::from_slice(&intent).unwrap();
    let sales = sales_key(command.sales);
    plan.insert("_id", sales.clone());
    plan.get_document_mut("plan").unwrap().extend(doc! {
        "id": PLAN.to_string(), "order_id": ORDER.to_string(), "line_id": LINE.to_string(),
        "warehouse_id": WAREHOUSE.to_string(), "source_event_id": SOURCE_EVENT.to_string(),
    });
    let plans = db.collection::<Document>("material_plans");
    plans
        .replace_one(doc! {"_id": &sales}, plan.clone())
        .await
        .unwrap();

    let warehouse = Warehouse {
        tenant: SCOPE.tenant,
        organization: SCOPE.organization,
        id: WAREHOUSE,
    };
    let frames = warehouse.stock_key("NM-1100", Some("A"));
    let profiles = warehouse.stock_key("NM-PROFILE", None);
    let screws = warehouse.stock_key("NM-SCREW", None);
    let balances = store.majority_read("balances");
    // Same exact item, but held under a separate bin commitment. Neither
    // the two receipts nor the production event (including replay) may
    // fulfill demand from this bin or change its quantities.
    let located_plates = doc! {
        "_id": crate::stock_identity::CatalogStock {
            tenant: SCOPE.tenant,
            organization: SCOPE.organization,
            warehouse: WAREHOUSE,
            sku: &plates.item.sku,
            revision: plates.item.revision.as_deref(),
        }.located_balance_id(Uuid::new_v4()),
        "schemaVersion": SCHEMA, "onHand": 5, "available": 0,
    };
    balances.insert_one(&located_plates).await.unwrap();
    for (key, opening) in [(&frames, 0), (&profiles, 20), (&screws, 120)] {
        crate::preview::seed_balance(&db, key.clone(), opening, true)
            .await
            .unwrap();
        if opening > 0 {
            assert_eq!(
                balances
                    .update_one(
                        doc! {"_id": key, "available": opening},
                        doc! {"$set": {"available": 0}}
                    )
                    .await
                    .unwrap()
                    .modified_count,
                1
            );
        }
    }
    let on_hand = async |key: &Document| {
        let row = balances.find_one(doc! {"_id": key}).await.unwrap().unwrap();
        assert_eq!(row.get_i32("available"), Ok(0));
        row.get_i32("onHand").unwrap()
    };
    let issued = source(command, &plates.item);
    let first = prepare_new(&store, command, None, &plates).await;
    assert!(matches!(
        store
            .post(first.into(), &issued, &plates, ActorKind::User)
            .await,
        Ok(Post::Created(_))
    ));
    assert_eq!(on_hand(&plate_key).await, 14);
    assert_eq!(
        store.post_production_proof(delivery()).await,
        Err(Failure::Rejected(Reject::PlanIneligible)),
    );
    let second = prepare_new(&store, command, Some(first.receipt_id), &plates).await;
    assert!(matches!(
        store
            .post(second.into(), &issued, &plates, ActorKind::User)
            .await,
        Ok(Post::Created(_))
    ));
    assert_eq!(on_hand(&plate_key).await, 20);
    let wrong_warehouse = Store::for_execution(&db, Uuid::new_v4());
    assert_eq!(
        wrong_warehouse.post_production_proof(delivery()).await,
        Err(Failure::Rejected(Reject::UnverifiedDestination))
    );
    assert_eq!(on_hand(&plate_key).await, 20);
    assert_eq!(on_hand(&frames).await, 0);

    // Last ledger insert fails, after earlier physical changes have been staged.
    let ledger = store.majority_read(LEDGER);
    let conflict = doc! {"stock": &screws, "kind": "production-posting", "planId": PLAN.to_string(),
    "sku": "NM-1100", "revision": "A"};
    ledger
        .insert_one(doc! {"_id": &conflict, "testConflict": true})
        .await
        .unwrap();
    assert_eq!(
        store.post_production_proof(delivery()).await,
        Err(Failure::Unavailable)
    );
    assert_eq!(on_hand(&plate_key).await, 20);
    assert_eq!(on_hand(&profiles).await, 20);
    assert_eq!(on_hand(&screws).await, 120);
    assert_eq!(on_hand(&frames).await, 0);
    let postings = store.majority_read(POSTINGS);
    assert_eq!(postings.count_documents(doc! {}).await.unwrap(), 0);
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "production-posting"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        ledger
            .delete_one(doc! {"_id": &conflict, "testConflict": true})
            .await
            .unwrap()
            .deleted_count,
        1
    );

    let (a, b) = tokio::join!(
        store.post_production_proof(delivery()),
        store.post_production_proof(delivery())
    );
    let saved = match (a.unwrap(), b.unwrap()) {
        (ResultOfPosting::Created(first), ResultOfPosting::Replay(second))
        | (ResultOfPosting::Replay(second), ResultOfPosting::Created(first)) => {
            assert_eq!(first, second);
            first
        }
        other => panic!("expected one commit and exact replay: {other:?}"),
    };
    assert_eq!(on_hand(&plate_key).await, 0);
    assert_eq!(on_hand(&profiles).await, 0);
    assert_eq!(on_hand(&screws).await, 0);
    assert_eq!(on_hand(&frames).await, 10);
    assert_eq!(
        saved.get_document("parentHold").unwrap(),
        &doc! {"sku": "NM-1000", "revision": "A", "pieces": 10}
    );
    let result: serde_json::Value = serde_json::from_str(
        saved
            .get_document("outbox")
            .unwrap()
            .get_str("envelope")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(result["causationId"], event.message_id.to_string());
    assert_eq!(result["payload"]["allocation"]["sku"], "NM-1000");
    for (key, quantity) in [
        (&frames, 10),
        (&plate_key, -20),
        (&profiles, -20),
        (&screws, -120),
    ] {
        let movement = ledger
            .find_one(doc! {"_id.stock": key, "_id.kind": "production-posting",
            "postingId": saved.get_str("postingId").unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(movement.get_i32("quantity"), Ok(quantity));
    }

    let replacement = Client::with_uri_str(uri).await.unwrap();
    let recovered = Store::open(&test_database(&replacement, db.name()))
        .await
        .unwrap();
    assert_eq!(
        recovered.post_production_proof(delivery()).await,
        Ok(ResultOfPosting::Replay(saved))
    );
    let mut changed = delivery();
    changed.payload.run_id = Uuid::new_v4();
    assert_eq!(
        recovered.post_production_proof(changed).await,
        Err(Failure::Rejected(Reject::IntentChanged))
    );
    let mut renamed = delivery();
    renamed.message_id = Uuid::new_v4();
    renamed.correlation_id = renamed.message_id;
    assert_eq!(
        recovered.post_production_proof(renamed).await,
        Err(Failure::Rejected(Reject::IntentChanged))
    );
    let mut foreign = delivery();
    foreign.organization_id = Some(Uuid::new_v4());
    assert_eq!(
        recovered.post_production_proof(foreign).await,
        Err(Failure::Rejected(Reject::NotFound))
    );
    assert_eq!(
        postings
            .count_documents(doc! {"outbox.pending": true})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "production-posting"})
            .await
            .unwrap(),
        4
    );
    assert_eq!(
        plans.find_one(doc! {"_id": &sales}).await.unwrap(),
        Some(plan)
    );
    assert_eq!(
        balances
            .find_one(doc! {"_id": located_plates.get_document("_id").unwrap()})
            .await
            .unwrap(),
        Some(located_plates)
    );
    if drop_database {
        db.drop().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_consumes_exact_child_holds_and_reserves_final_output_for_sales() {
    use super::production::{CONSUMPTIONS, POSTINGS, ResultOfPosting};
    use crate::production_wire::posting::tests::fixture;
    use serde_json::{Value, json};

    let (uri, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    store.initialize_production_proof().await.unwrap();
    let (frame, mut plan) = fixture();
    let scope = erp4us_identity::Scope {
        tenant: frame.tenant_id.unwrap(),
        organization: frame.organization_id.unwrap(),
        actor: SCOPE.actor,
    };
    let (order, line) = (frame.payload.order_id, frame.payload.line_id);
    let root_item = Item {
        sku: "NM-1000".into(),
        revision: Some("A".into()),
    };
    let readiness = async || {
        store
            .observe_before_production(scope, order, line, &root_item)
            .await
    };
    let child_holds = async || {
        readiness()
            .await
            .unwrap()
            .inputs
            .into_values()
            .map(|input| input.held)
            .collect::<Vec<_>>()
    };
    let saved_line = plan.get_document("_id").unwrap().clone();
    let basis = plan.get_document_mut("plan").unwrap();
    let warehouse = Warehouse {
        tenant: frame.tenant_id.unwrap(),
        organization: frame.organization_id.unwrap(),
        id: records::id(basis, "warehouse_id").unwrap(),
    };
    // Reduced nested fixture: keep the full frame recipe, a single drive
    // input, and a two-child root. Earlier tests cover actual lot receipt.
    // This test starts with the leaf inputs entirely reserved by netting.
    for material in basis.get_array_mut("materials").unwrap() {
        let row = material.as_document_mut().unwrap();
        let requested = row.get_str("requested").unwrap().to_owned();
        row.insert("reserved", requested);
        row.insert("uncovered", "0");
    }
    let source = basis.get_str("source_event_id").unwrap().to_owned();
    let plans = db.collection::<Document>("material_plans");
    plans.insert_one(plan.clone()).await.unwrap();
    let root_key = warehouse.stock_key("NM-1000", Some("A"));
    let reservation = store.majority_read("reservations");
    reservation.insert_one(doc! {
        "_id": &saved_line, "schemaVersion": SCHEMA, "materialPlanId": frame.payload.plan_id.to_string(),
        "sourceEventId": source, "reserved": 0, "outstanding": 10, "stock": &root_key,
    }).await.unwrap();
    let balance = store.majority_read("balances");
    for (sku, revision, opening) in [
        ("NM-1000", Some("A"), 0),
        ("NM-1100", Some("A"), 0),
        ("NM-1200", Some("A"), 0),
        ("NM-ENDPLATE", None, 20),
        ("NM-PROFILE", None, 20),
        ("NM-SCREW", None, 120),
        ("NM-MOTOR", None, 10),
    ] {
        let key = warehouse.stock_key(sku, revision);
        crate::preview::seed_balance(&db, key.clone(), opening, true)
            .await
            .unwrap();
        if opening > 0 {
            balance
                .update_one(doc! {"_id": key}, doc! {"$set": {"available": 0}})
                .await
                .unwrap();
        }
    }

    let frame_body = serde_json::to_value(frame).unwrap();
    let completion = |sku: &str, inputs: Value| {
        let mut body = frame_body.clone();
        let message = Uuid::new_v4();
        body["messageId"] = json!(message);
        body["correlationId"] = json!(message);
        body["payload"]["completionId"] = json!(Uuid::new_v4());
        body["payload"]["runId"] = json!(Uuid::new_v4());
        body["payload"]["sku"] = json!(sku);
        body["payload"]["inputs"] = inputs;
        body
    };
    let drive = completion(
        "NM-1200",
        json!([{"sku": "NM-MOTOR", "revision": null, "pieces": "10"}]),
    );
    let root = completion(
        "NM-1000",
        json!([
            {"sku": "NM-1100", "revision": "A", "pieces": "10"},
            {"sku": "NM-1200", "revision": "A", "pieces": "10"}
        ]),
    );
    let frame = || serde_json::from_value(frame_body.clone()).unwrap();
    let drive_run = || serde_json::from_value(drive.clone()).unwrap();
    let final_run = || serde_json::from_value(root.clone()).unwrap();
    assert_eq!(child_holds().await, [0, 0]);
    let ResultOfPosting::Created(frame_result) =
        store.post_production_proof(frame()).await.unwrap()
    else {
        panic!("first frame posting")
    };
    assert_eq!(child_holds().await, [10, 0]);
    assert_eq!(
        store.post_production_proof(final_run()).await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
    let ResultOfPosting::Created(drive_result) =
        store.post_production_proof(drive_run()).await.unwrap()
    else {
        panic!("first drive posting")
    };
    assert_eq!(child_holds().await, [10, 10]);

    let postings = store.majority_read(POSTINGS);
    let drive_id = drive_result.get_document("_id").unwrap();
    postings
        .update_one(
            doc! {"_id": drive_id},
            doc! {"$set": {"parentHold.sku": "NM-2000"}},
        )
        .await
        .unwrap();
    assert_eq!(
        store.post_production_proof(final_run()).await,
        Err(Failure::Rejected(Reject::InvalidState))
    );
    assert_eq!(
        readiness().await,
        Err(Failure::Rejected(Reject::InvalidState))
    );
    postings
        .replace_one(doc! {"_id": drive_id}, drive_result)
        .await
        .unwrap();

    let claims = store.majority_read(CONSUMPTIONS);
    let ledger = store.majority_read(LEDGER);
    let assert_stock = async |expected: [i32; 3]| {
        for (sku, quantity) in ["NM-1000", "NM-1100", "NM-1200"].into_iter().zip(expected) {
            let row = balance
                .find_one(doc! {"_id": warehouse.stock_key(sku, Some("A"))})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (row.get_i32("onHand"), row.get_i32("available")),
                (Ok(quantity), Ok(0))
            );
        }
    };
    let conflict = doc! {
        "stock": warehouse.stock_key("NM-1200", Some("A")), "kind": "production-posting",
        "planId": root["payload"]["planId"].as_str().unwrap(), "sku": "NM-1000", "revision": "A",
    };
    ledger
        .insert_one(doc! {"_id": &conflict, "testConflict": true})
        .await
        .unwrap();
    assert_eq!(
        store.post_production_proof(final_run()).await,
        Err(Failure::Unavailable)
    );
    assert_eq!(claims.count_documents(doc! {}).await.unwrap(), 0);
    assert_stock([0, 10, 10]).await;
    let waiting = reservation
        .find_one(doc! {"_id": &saved_line})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (waiting.get_i32("reserved"), waiting.get_i32("outstanding")),
        (Ok(0), Ok(10))
    );
    assert_eq!(
        postings
            .count_documents(doc! {"outbox.pending": true})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        ledger
            .delete_one(doc! {"_id": &conflict, "testConflict": true})
            .await
            .unwrap()
            .deleted_count,
        1
    );

    let (first, second) = tokio::join!(
        store.post_production_proof(final_run()),
        store.post_production_proof(final_run())
    );
    let root_result = match (first.unwrap(), second.unwrap()) {
        (ResultOfPosting::Created(first), ResultOfPosting::Replay(second))
        | (ResultOfPosting::Replay(second), ResultOfPosting::Created(first)) => {
            assert_eq!(first, second);
            first
        }
        outcomes => panic!("one final posting and its replay: {outcomes:?}"),
    };
    assert_stock([10, 0, 0]).await;
    assert_eq!(
        readiness().await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
    let fulfilled = reservation
        .find_one(doc! {"_id": &saved_line})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            fulfilled.get_i32("reserved"),
            fulfilled.get_i32("outstanding")
        ),
        (Ok(10), Ok(0))
    );
    assert_eq!(
        claims
            .count_documents(doc! {
                "consumerKey": root_result.get_document("_id").unwrap(), "pieces": 10
            })
            .await
            .unwrap(),
        2
    );
    let outbox = root_result.get_document("outbox").unwrap();
    let fact: Value = serde_json::from_str(outbox.get_str("envelope").unwrap()).unwrap();
    assert_eq!(fact["payload"]["allocation"], json!({"kind": "sales-line"}));
    assert_eq!(fact["payload"]["outputPieces"], "10");
    assert_eq!(
        plans.find_one(doc! {"_id": &saved_line}).await.unwrap(),
        Some(plan)
    );

    let replacement = Client::with_uri_str(uri).await.unwrap();
    let recovered = Store::open(&test_database(&replacement, db.name()))
        .await
        .unwrap();
    assert_eq!(
        recovered.post_production_proof(final_run()).await,
        Ok(ResultOfPosting::Replay(root_result))
    );
    assert_eq!(
        recovered.post_production_proof(frame()).await,
        Ok(ResultOfPosting::Replay(frame_result))
    );
    assert_eq!(
        postings
            .count_documents(doc! {"outbox.pending": true})
            .await
            .unwrap(),
        3
    );
    assert_eq!(claims.count_documents(doc! {}).await.unwrap(), 2);
    if drop_database {
        db.drop().await.unwrap();
    }
}

fn saved_fixture() -> Saved {
    let command = command(SCOPE, 11, "6");
    let stock = stock(command, "NM-ENDPLATE");
    let issued = source(command, &stock.item);
    let (plan, _) =
        records::original(&plan_record(command), command.sales, PLAN, &stock.item).unwrap();
    Saved {
        effect: post_new(
            command,
            &plan,
            &CurrentRow {
                key: plan.key.clone(),
                eligibility: Eligibility::Waiting,
                purchase: None,
                held: 8,
            },
            &issued,
            None,
            Some(&stock),
        )
        .unwrap(),
        posted_at: DateTime::from_millis(1_796_000_000_001),
        effective_accepted_at: None,
        message_id: Uuid::from_u128(20),
    }
}

#[test]
fn receipt_outbox_refuses_mismatched_body_and_scope_before_publication() {
    let saved = saved_fixture();
    let command = saved.effect.command;
    let scope = command.sales.scope;
    let mut row = records::receipt_record(
        &saved,
        &records::line_record(&saved.effect).unwrap(),
        fact::encode(&saved, ActorKind::User).unwrap(),
    );
    records::mark_confirmed(
        &Intent {
            command,
            acknowledged: None,
            plan: PLAN,
            destination: saved.effect.line.binding.row.key.stock.clone(),
            confirmed: None,
        },
        &mut row,
    );
    let event = outbox::decode(scope, command.receipt_id, &row).unwrap();
    assert_eq!(event.message_id, saved.message_id);
    assert_eq!(event.payload, fact::Posted::from_receipt(&saved));
    let foreign = Organization {
        organization: Uuid::from_u128(41),
        ..scope
    };
    assert_eq!(
        outbox::decode(foreign, command.receipt_id, &row).unwrap_err(),
        outbox::Failure::InvalidFact,
    );
    let box_record = row.get_document_mut("outbox").unwrap();
    let body = box_record.get_str("envelope").unwrap();
    let mut tampered: Value = serde_json::from_str(body).unwrap();
    tampered["payload"]["pieces"] = json!("7");
    let changed: Envelope<fact::Posted> = serde_json::from_value(tampered).unwrap();
    box_record.insert("envelope", serde_json::to_string(&changed).unwrap());
    assert_eq!(
        outbox::decode(scope, command.receipt_id, &row).unwrap_err(),
        outbox::Failure::InvalidFact,
    );
}

#[test]
fn bsons_round_trip_original_intent_time_and_scoped_binding() {
    let saved = saved_fixture();
    let command = saved.effect.command;
    let line = records::line_record(&saved.effect).unwrap();
    let encoded = records::receipt_record(
        &saved,
        &line,
        fact::encode(&saved, ActorKind::User).unwrap(),
    );
    let doc: Document = bson::from_slice(&bson::to_vec(&encoded).unwrap()).unwrap();
    assert_eq!(records::read_saved(command, &doc).unwrap(), saved);
    assert_eq!(
        doc.get_document("_id").unwrap(),
        &doc! {"tenantId": SCOPE.tenant.to_string(), "organizationId": SCOPE.organization.to_string(),
        "receiptId": command.receipt_id.to_string()}
    );
    let (state, allocation) = records::read_line(&line).unwrap();
    assert_eq!(state, saved.effect.line);
    assert_eq!(
        (
            allocation.allocated,
            allocation.open,
            allocation.held,
            allocation.shortage
        ),
        (6, 6, 14, 6)
    );
    assert_eq!(state.binding.row.original.held, 8);
    assert_eq!(state.binding.row.original.buy, 12);
    let key = line.get_document("_id").unwrap();
    assert_eq!(key.get("revision"), Some(&Bson::Null));
    assert_eq!(key.get_str("planId"), Ok(PLAN.to_string().as_str()));
    assert_eq!(purchase_index().options.unwrap().unique, Some(true));

    let movement = records::movement(&saved);
    let movement_key = movement.get_document("_id").unwrap();
    assert_eq!(movement_key.get_str("kind"), Ok("purchase-receipt"));
    assert_eq!(
        movement_key.get_document("stock").unwrap(),
        line.get_document("stockKey").unwrap()
    );
    assert_eq!(movement.get_i32("quantity"), Ok(6));
    assert_eq!(doc.get_i32("heldPieces"), Ok(6));
    assert_eq!(
        doc.get_datetime("postedAt"),
        movement.get_datetime("createdAt")
    );

    let mut different_actor = command;
    different_actor.actor = Uuid::from_u128(50);
    let mut changed_intent = command;
    changed_intent.sales.line = Uuid::from_u128(51);
    assert_eq!(
        records::read_saved(different_actor, &doc),
        Err(Reject::ActorMismatch)
    );
    assert_eq!(
        records::read_saved(changed_intent, &doc),
        Err(Reject::IntentChanged)
    );
    for foreign in [
        erp4us_identity::Scope {
            tenant: Uuid::from_u128(52),
            ..SCOPE
        },
        erp4us_identity::Scope {
            organization: Uuid::from_u128(53),
            ..SCOPE
        },
    ] {
        let other = Command::new(foreign, ORDER, LINE, PURCHASE, command.receipt_id, "6").unwrap();
        assert_ne!(receipt_key(other), receipt_key(command));
        assert_eq!(records::read_saved(other, &doc), Err(Reject::InvalidState));
    }
}

#[test]
fn bson_intent_round_trips_without_fabricating_a_receipt_or_replay_result() {
    let saved = saved_fixture();
    let command = saved.effect.command;
    let destination = saved.effect.line.binding.row.key.stock.clone();
    let intent = Intent {
        command,
        plan: PLAN,
        destination,
        acknowledged: None,
        confirmed: None,
    };
    let slot = records::head(command.selection(), command.receipt_id);
    assert_eq!(
        records::read_head(command.selection(), &slot),
        Ok(command.receipt_id)
    );
    let selected = slot.get_document("_id").unwrap();
    assert_eq!(
        selected,
        &doc! {
            "tenantId": SCOPE.tenant.to_string(), "organizationId": SCOPE.organization.to_string(),
            "orderId": ORDER.to_string(), "lineId": LINE.to_string(), "actorId": SCOPE.actor.to_string(),
            "purchaseOrderId": PURCHASE.order.to_string(), "purchaseLineId": PURCHASE.line.to_string(),
        }
    );
    let read = |record: &Document| {
        let round_trip = bson::from_slice(&bson::to_vec(record).unwrap()).unwrap();
        records::read_intent(
            command.sales.scope,
            command.actor,
            command.receipt_id,
            &round_trip,
        )
    };
    let prepared = records::prepared(&intent);
    assert!(!prepared.contains_key("outbox"));
    assert!(!prepared.contains_key("lineAtPosting"));
    assert_eq!(read(&prepared), Ok(intent));

    let mut confirmed = records::receipt_record(
        &saved,
        &records::line_record(&saved.effect).unwrap(),
        fact::encode(&saved, ActorKind::User).unwrap(),
    );
    // The later lot records its predecessor, even if the quantity is the same.
    let intent = Intent {
        acknowledged: Some(Uuid::from_u128(99)),
        ..read(&prepared).unwrap()
    };
    records::mark_confirmed(&intent, &mut confirmed);
    assert_eq!(
        read(&confirmed),
        Ok(Intent {
            confirmed: Some(Box::new(saved)),
            ..intent
        })
    );
    for (field, value) in [
        ("schemaVersion", Bson::Int32(0)),
        ("pieces", Bson::Int32(0)),
        ("pieces", Bson::String("6".into())),
        ("state", Bson::String("closed".into())),
        (
            "acknowledgedReceiptId",
            Bson::String(command.receipt_id.to_string()),
        ),
        ("planId", Bson::String(Uuid::nil().to_string())),
        ("outbox", Bson::Document(doc! {})),
    ] {
        let mut corrupt = prepared.clone();
        corrupt.insert(field, value);
        assert_eq!(read(&corrupt), Err(Reject::InvalidState));
    }
    let mut corrupt = confirmed;
    corrupt.insert("planId", Uuid::from_u128(99).to_string());
    assert_eq!(read(&corrupt), Err(Reject::InvalidState));
    let mut corrupt = prepared;
    corrupt
        .get_document_mut("selectionKey")
        .unwrap()
        .insert("actorId", Uuid::from_u128(99).to_string());
    assert_eq!(read(&corrupt), Err(Reject::InvalidState));
}

#[test]
fn source_row_lookup_requires_immutable_sales_pin_explicit_revision_and_ea() {
    let command = command(SCOPE, 11, "6");
    let item = stock(command, "NM-ENDPLATE").item;
    let plan = plan_record(command);
    let (_, waiting) = records::original(&plan, command.sales, PLAN, &item).unwrap();
    assert_eq!(waiting.get_document("_id"), Ok(&sales_key(command.sales)));
    assert_eq!(
        waiting.get_str("materialPlanId"),
        Ok(PLAN.to_string().as_str())
    );
    assert_eq!(waiting.get_i32("outstanding"), Ok(10));
    assert_eq!(
        waiting.get_str("sourceEventId"),
        Ok(SOURCE_EVENT.to_string().as_str())
    );
    let mut reservation = waiting;
    reservation.remove("cancellation");
    let (_, guard) = records::original(&plan, command.sales, PLAN, &item).unwrap();
    assert!(records::is_waiting(&reservation, &guard));
    reservation.insert("outstanding", vec![10]);
    assert!(!records::is_waiting(&reservation, &guard));
    reservation.insert("outstanding", 10);
    reservation.insert("cancellation", Bson::Null);
    assert!(!records::is_waiting(&reservation, &guard));
    assert_eq!(
        records::original(&plan, command.sales, Uuid::from_u128(99), &item),
        Err(Reject::InvalidSource)
    );
    assert_eq!(
        records::original(
            &plan,
            command.sales,
            PLAN,
            &Item {
                revision: Some("A".into()),
                ..item.clone()
            }
        ),
        Err(Reject::PlanIneligible)
    );
    for field in ["unit", "order_id", "line_id"] {
        let mut malformed = plan.clone();
        malformed
            .get_document_mut("plan")
            .unwrap()
            .insert(field, "wrong");
        assert_eq!(
            records::original(&malformed, command.sales, PLAN, &item),
            Err(Reject::InvalidState)
        );
    }
    let mut missing_revision = plan;
    missing_revision
        .get_document_mut("plan")
        .unwrap()
        .get_array_mut("materials")
        .unwrap()[0]
        .as_document_mut()
        .unwrap()
        .remove("revision");
    assert_eq!(
        records::original(&missing_revision, command.sales, PLAN, &item),
        Err(Reject::InvalidState)
    );
}

#[test]
fn pending_wire_fact_is_a_new_root_and_excludes_internal_fields() {
    let saved = saved_fixture();
    let example: Value = serde_json::from_str(include_str!(
        "../../../../../contracts/examples/nats/inventory-purchase-receipt-posted-v1.json"
    ))
    .unwrap();
    let reference: Envelope<fact::Posted> =
        serde_json::from_value(example["envelope"].clone()).unwrap();
    reference.validate().unwrap();

    let wire = fact::encode(&saved, ActorKind::Agent).unwrap();
    let event: Envelope<fact::Posted> = serde_json::from_str(&wire).unwrap();
    event.validate().unwrap();
    assert_eq!(event.message_id, saved.message_id);
    assert_eq!(event.correlation_id, event.message_id);
    assert_eq!(event.source_service, "erp4us.inventory");
    assert_eq!(event.tenant_id, Some(SCOPE.tenant));
    assert_eq!(event.organization_id, Some(SCOPE.organization));
    let actor = event.actor.unwrap();
    assert_eq!(actor.id, SCOPE.actor.to_string());
    assert_eq!(actor.kind, "agent");
    let wire: Value = serde_json::from_str(&wire).unwrap();
    assert!(wire.get("causationId").is_none());
    assert_eq!(
        wire["payload"],
        json!({
            "receiptId": saved.effect.command.receipt_id,
            "planId": PLAN, "purchaseOrderId": PURCHASE.order, "purchaseLineId": PURCHASE.line,
            "sku": "NM-ENDPLATE", "revision": null, "unit": "EA", "pieces": "6", "receiptSequence": 1
        })
    );
    let mut invalid = wire;
    invalid["payload"]
        .as_object_mut()
        .unwrap()
        .remove("revision");
    assert!(serde_json::from_value::<Envelope<fact::Posted>>(invalid).is_err());
}

#[tokio::test]
async fn posting_deadline_keeps_an_in_flight_task_alive_and_bounded() {
    let slots = Arc::new(Semaphore::new(1));
    let (release, work) = tokio::sync::oneshot::channel();
    let operation = async {
        work.await.map_err(|_| Failure::Unavailable)?;
        Ok::<_, Failure>(())
    };
    assert_eq!(
        bounded_post(&slots, Instant::now() + Duration::from_millis(5), operation).await,
        Err(Failure::Unavailable)
    );
    assert_eq!(slots.available_permits(), 0);
    assert_eq!(
        bounded_post(&slots, Instant::now() + Duration::from_secs(1), async {
            Ok::<_, Failure>(())
        })
        .await,
        Err(Failure::Unavailable)
    );
    release.send(()).unwrap();
    let _slot = timeout(Duration::from_secs(1), slots.acquire())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_competing_lots_and_rollback_keep_all_effects_atomic() {
    let (_, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    let plans = db.collection::<Document>("material_plans");
    let reservations = db.collection::<Document>("reservations");
    let balances = db.collection::<Document>("balances");
    let ledger = db.collection::<Document>(LEDGER);
    let receipts = db.collection::<Document>(RECEIPTS);
    let first = command(SCOPE, 11, "7");
    let competing = command(
        erp4us_identity::Scope {
            actor: Uuid::from_u128(12),
            ..SCOPE
        },
        12,
        "7",
    );
    let destination = stock(first, "NM-ENDPLATE");
    let component = stock_key(&destination);
    let screws = stock(first, "NM-SCREW");
    let issued = source(first, &destination.item);
    let historical = plan_record(first);
    let sales = sales_key(first.sales);
    seed_tracked_endplates(&db, first, &component).await;
    balances
        .insert_one(doc! {"_id": stock_key(&screws), "schemaVersion": SCHEMA, "available": 0, "expected": 0})
        .await
        .unwrap();
    assert_eq!(
        store.replay(first.into()).await,
        Err(Failure::Rejected(Reject::NotFound))
    );
    assert_eq!(
        store.allocation(first.sales, PLAN, PURCHASE).await.unwrap(),
        None
    );
    let first = prepare_new(&store, first, None, &destination).await;
    let competing = prepare_new(&store, competing, None, &destination).await;
    let other_receiver_source = source(competing, &destination.item);
    let (a, b) = tokio::join!(
        store.post(first.into(), &issued, &destination, ActorKind::User),
        store.post(
            competing.into(),
            &other_receiver_source,
            &destination,
            ActorKind::User
        ),
    );
    let original = match (a, b) {
        (Ok(Post::Created(saved)), Err(Failure::Rejected(Reject::OverReceipt)))
        | (Err(Failure::Rejected(Reject::OverReceipt)), Ok(Post::Created(saved))) => saved,
        (a, b) => panic!("expected exactly one competing lot: {a:?}, {b:?}"),
    };
    let winner = original.effect.command;
    let issued = source(winner, &destination.item);
    let final_lot = Command {
        pieces: 5,
        ..winner
    };
    let another = PurchaseLine {
        order: PURCHASE.order,
        line: Uuid::from_u128(40),
    };
    let other_line = Command {
        purchase: another,
        ..final_lot
    };
    let other_issued = source(other_line, &destination.item);
    assert_eq!(
        store
            .prepare(preparation(other_line, None), &other_issued, &destination)
            .await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
    let other_row = source(final_lot, &screws.item);
    assert_eq!(
        store
            .prepare(
                preparation(final_lot, Some(winner.receipt_id)),
                &other_row,
                &screws
            )
            .await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
    assert_eq!(
        store
            .replay(
                Command {
                    pieces: 6,
                    ..winner
                }
                .into()
            )
            .await,
        Err(Failure::Rejected(Reject::IntentChanged))
    );
    assert_eq!(
        store
            .post(winner.into(), &other_row, &screws, ActorKind::User)
            .await
            .unwrap(),
        Post::Replay(original)
    );
    let final_lot = prepare_new(&store, final_lot, Some(winner.receipt_id), &destination).await;
    let before = store
        .allocation(first.sales, PLAN, PURCHASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((before.sequence, before.allocated, before.open), (1, 7, 5));
    let before_balance = balances
        .find_one(doc! {"_id": &component})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before_balance.get_i32("onHand"), Ok(15));
    let before_reservation = reservations
        .find_one(doc! {"_id": &sales})
        .await
        .unwrap()
        .unwrap();

    // Make the final write fail after staged guards, allocation, receipt, and outbox.
    let conflict = doc! {"stock": &component, "kind": "purchase-receipt", "receiptId": final_lot.receipt_id.to_string()};
    ledger
        .insert_one(doc! {"_id": &conflict, "forcedTestConflict": true})
        .await
        .unwrap();
    assert_eq!(
        store
            .post(final_lot.into(), &issued, &destination, ActorKind::User)
            .await,
        Err(Failure::Unavailable)
    );
    assert_eq!(store.replay(final_lot.into()).await.unwrap(), None);
    assert_eq!(
        receipts
            .count_documents(doc! {"outbox.pending": true})
            .await
            .unwrap(),
        1
    );
    let pending = store.reopen(final_lot.selection()).await.unwrap().unwrap();
    assert_eq!(pending.command, final_lot);
    assert!(pending.confirmed.is_none());
    assert_eq!(
        store.allocation(first.sales, PLAN, PURCHASE).await.unwrap(),
        Some(before)
    );
    assert_eq!(
        balances.find_one(doc! {"_id": &component}).await.unwrap(),
        Some(before_balance)
    );
    assert_eq!(
        reservations.find_one(doc! {"_id": &sales}).await.unwrap(),
        Some(before_reservation)
    );
    assert_eq!(
        ledger
            .delete_one(doc! {"_id": &conflict, "forcedTestConflict": true})
            .await
            .unwrap()
            .deleted_count,
        1
    );

    // A once-verified owner/source and destination cannot override a deactivated reservation.
    reservations
        .update_one(doc! {"_id": &sales}, doc! {"$set": {"outstanding": 0}})
        .await
        .unwrap();
    assert_eq!(
        store
            .post(final_lot.into(), &issued, &destination, ActorKind::User)
            .await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
    reservations
        .update_one(doc! {"_id": &sales}, doc! {"$set": {"outstanding": 10}})
        .await
        .unwrap();
    assert!(matches!(
        store
            .post(final_lot.into(), &issued, &destination, ActorKind::User)
            .await
            .unwrap(),
        Post::Created(_)
    ));

    let allocation = store
        .allocation(first.sales, PLAN, PURCHASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            allocation.sequence,
            allocation.allocated,
            allocation.open,
            allocation.held
        ),
        (2, 12, 0, 20)
    );
    // Use the actor that owns the final lot regardless of which concurrent
    // receiver won; a different actor would hit the slot guard first.
    let closed = Command {
        actor: winner.actor,
        ..command(SCOPE, 14, "1")
    };
    reservations
        .update_one(doc! {"_id": &sales}, doc! {"$set": {"outstanding": 0}})
        .await
        .unwrap();
    assert_eq!(
        store
            .prepare(
                preparation(closed, Some(final_lot.receipt_id)),
                &issued,
                &destination,
            )
            .await,
        Err(Failure::Rejected(Reject::OverReceipt))
    );
    assert_eq!(
        store.replay(winner.into()).await,
        Err(Failure::Rejected(Reject::IntentNotCurrent))
    );
    assert_eq!(
        store
            .replay(
                Command {
                    actor: Uuid::from_u128(99),
                    ..winner
                }
                .into()
            )
            .await,
        Err(Failure::Rejected(Reject::NotFound))
    );
    assert_eq!(
        store
            .replay(
                command(
                    erp4us_identity::Scope {
                        organization: Uuid::from_u128(99),
                        ..SCOPE
                    },
                    winner.receipt_id.as_u128(),
                    "7"
                )
                .into()
            )
            .await,
        Err(Failure::Rejected(Reject::NotFound))
    );
    let final_balance = balances
        .find_one(doc! {"_id": &component})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_balance.get_i32("available"), Ok(0));
    assert_eq!(final_balance.get_i32("onHand"), Ok(20));
    assert_eq!(
        plans.find_one(doc! {"_id": &sales}).await.unwrap(),
        Some(historical)
    );
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "purchase-receipt"})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        receipts
            .count_documents(doc! {"outbox.pending": true})
            .await
            .unwrap(),
        2
    );
    if drop_database {
        db.drop().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_recovers_the_same_lot_until_deliberately_advancing_the_current_intent() {
    let (uri, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    let sample = command(SCOPE, 11, "6");
    let destination = stock(sample, "NM-ENDPLATE");
    let issued = source(sample, &destination.item);
    let component = stock_key(&destination);
    seed_waiting_endplates(&db, sample, &component).await;
    let balances = store.majority_read("balances");
    let reservations = store.majority_read("reservations");
    let receipts = store.majority_read(RECEIPTS);
    let ledger = store.majority_read(LEDGER);
    let reservation_key = doc! {"_id": sales_key(sample.sales)};
    let balance_key = doc! {"_id": &component};
    let original_balance = balances.find_one(balance_key.clone()).await.unwrap();
    crate::preview::seed_balance(&db, component.clone(), 8, true)
        .await
        .unwrap();
    assert_eq!(
        balances.find_one(balance_key.clone()).await.unwrap(),
        original_balance
    );
    let original_reservation = reservations
        .find_one(reservation_key.clone())
        .await
        .unwrap();

    let first_request = preparation(sample, None);
    assert_eq!(store.prepare_replay(first_request).await.unwrap(), None);
    let (a, b) = tokio::join!(
        store.prepare(first_request, &issued, &destination),
        store.prepare(first_request, &issued, &destination),
    );
    let first = match (a.unwrap(), b.unwrap()) {
        (Prepare::Created(original), Prepare::Replay(retry))
        | (Prepare::Replay(retry), Prepare::Created(original)) => {
            assert_eq!(original, retry);
            original.command
        }
        other => panic!("expected one durable ID and its replay: {other:?}"),
    };
    assert_eq!(receipts.count_documents(doc! {}).await.unwrap(), 1);
    assert_eq!(
        receipts
            .count_documents(doc! {"outbox": {"$exists": true}})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "purchase-receipt"})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        balances.find_one(balance_key.clone()).await.unwrap(),
        original_balance
    );
    assert_eq!(
        reservations
            .find_one(reservation_key.clone())
            .await
            .unwrap(),
        original_reservation
    );
    assert_eq!(
        store.allocation(first.sales, PLAN, PURCHASE).await.unwrap(),
        None
    );

    // Lose the browser's reply and reconstruct the store with a new client.
    let reconnected = Client::with_uri_str(&uri).await.unwrap();
    let store = Store::open(&test_database(&reconnected, db.name()))
        .await
        .unwrap();
    let pending = store.reopen(sample.selection()).await.unwrap().unwrap();
    assert_eq!(pending.command, first);
    assert!(pending.confirmed.is_none());
    assert_eq!(
        store.prepare_replay(first_request).await.unwrap(),
        Some(pending)
    );
    assert_eq!(
        store
            .prepare_replay(preparation(Command { pieces: 5, ..first }, None))
            .await,
        Err(Failure::Rejected(Reject::IntentChanged)),
    );
    let later_request = preparation(first, Some(first.receipt_id));
    assert_eq!(
        store.prepare_replay(later_request).await,
        Err(Failure::Rejected(Reject::IntentNotCurrent)),
    );
    for foreign in [
        Command {
            actor: Uuid::from_u128(91),
            ..first
        },
        command(
            erp4us_identity::Scope {
                tenant: Uuid::from_u128(92),
                ..SCOPE
            },
            first.receipt_id.as_u128(),
            "6",
        ),
        command(
            erp4us_identity::Scope {
                organization: Uuid::from_u128(93),
                ..SCOPE
            },
            first.receipt_id.as_u128(),
            "6",
        ),
    ] {
        assert_eq!(store.reopen(foreign.selection()).await.unwrap(), None);
        assert_eq!(
            store.replay(foreign.into()).await,
            Err(Failure::Rejected(Reject::NotFound))
        );
        assert_eq!(
            store
                .post(
                    foreign.into(),
                    &source(foreign, &destination.item),
                    &destination,
                    ActorKind::User
                )
                .await,
            Err(Failure::Rejected(Reject::NotFound)),
        );
    }
    let changed_line = Command {
        purchase: PurchaseLine {
            line: Uuid::from_u128(94),
            ..PURCHASE
        },
        ..first
    };
    assert_eq!(
        store.replay(changed_line.into()).await,
        Err(Failure::Rejected(Reject::IntentChanged))
    );
    let different_item = stock(first, "NM-SCREW");
    assert_eq!(
        store
            .post(
                first.into(),
                &source(first, &different_item.item),
                &different_item,
                ActorKind::User
            )
            .await,
        Err(Failure::Rejected(Reject::InvalidSource)),
    );
    assert_eq!(store.replay(first.into()).await.unwrap(), None);

    let (a, b) = tokio::join!(
        store.post(first.into(), &issued, &destination, ActorKind::User),
        store.post(first.into(), &issued, &destination, ActorKind::User),
    );
    let original = match (a.unwrap(), b.unwrap()) {
        (Post::Created(saved), Post::Replay(retry))
        | (Post::Replay(retry), Post::Created(saved)) => {
            assert_eq!(saved, retry);
            retry
        }
        other => panic!("expected one confirmation and its original replay: {other:?}"),
    };
    assert_eq!(original.effect.plan_held, 14);
    assert_eq!(original.effect.line_open, 6);
    // Reopening and exact replay are independent of the waiting state and source.
    reservations
        .update_one(reservation_key.clone(), doc! {"$set": {"outstanding": 0}})
        .await
        .unwrap();
    assert_eq!(
        store.replay(first.into()).await.unwrap().as_ref(),
        Some(&original)
    );
    assert_eq!(
        store
            .reopen(first.selection())
            .await
            .unwrap()
            .unwrap()
            .confirmed
            .as_deref(),
        Some(&original),
    );
    assert_eq!(
        store
            .prepare_replay(first_request)
            .await
            .unwrap()
            .unwrap()
            .confirmed
            .as_deref(),
        Some(&original),
    );
    assert_eq!(
        store.prepare(later_request, &issued, &destination).await,
        Err(Failure::Rejected(Reject::PlanIneligible)),
    );
    assert_eq!(
        store.replay(first.into()).await.unwrap().as_ref(),
        Some(&original)
    );
    reservations
        .update_one(reservation_key, doc! {"$set": {"outstanding": 10}})
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        store.prepare(later_request, &issued, &destination),
        store.prepare(later_request, &issued, &destination),
    );
    let second = match (a.unwrap(), b.unwrap()) {
        (Prepare::Created(original), Prepare::Replay(retry))
        | (Prepare::Replay(retry), Prepare::Created(original)) => {
            assert_eq!(original, retry);
            original.command
        }
        other => panic!("expected one distinct later lot and its replay: {other:?}"),
    };
    assert_ne!(second.receipt_id, first.receipt_id);
    assert_eq!(second.pieces, first.pieces);
    assert_eq!(
        store.prepare_replay(first_request).await,
        Err(Failure::Rejected(Reject::IntentNotCurrent))
    );
    let (late, new) = tokio::join!(
        store.post(first.into(), &issued, &destination, ActorKind::User),
        store.post(second.into(), &issued, &destination, ActorKind::User),
    );
    assert_eq!(late, Err(Failure::Rejected(Reject::IntentNotCurrent)));
    let Post::Created(final_receipt) = new.unwrap() else {
        panic!("expected the distinct lot");
    };
    assert_eq!(final_receipt.effect.line.sequence, 2);
    assert_eq!(final_receipt.effect.line_open, 0);
    assert_eq!(final_receipt.effect.plan_held, 20);
    assert!(
        !balances
            .find_one(balance_key)
            .await
            .unwrap()
            .unwrap()
            .contains_key("onHand")
    );
    let historical = receipts
        .find_one(doc! {"_id": receipt_key(first)})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(records::read_saved(first, &historical).unwrap(), original);
    assert_eq!(
        receipts
            .count_documents(doc! {"outbox.pending": true})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "purchase-receipt"})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .majority_read(SLOTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    if drop_database {
        db.drop().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires INVENTORY_RECEIPT_TEST_MONGO_URI for a dedicated disposable replica set"]
async fn mongo_application_replays_before_contacting_the_owner() {
    use crate::receipt::{
        application::{self, Line, Owner, Receiving},
        http,
        source::{fixture_auth, fixture_headers},
    };
    use axum::{
        Json, Router,
        body::Bytes,
        http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
        routing::get,
    };
    use http_body_util::{BodyExt, Full, Limited};
    use hyper_util::rt::TokioIo;
    use std::{
        net::SocketAddr,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use tokio::{net::TcpListener, task::JoinSet};

    async fn call(
        address: SocketAddr,
        method: Method,
        path: &str,
        headers: HeaderMap,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        timeout(Duration::from_secs(10), async {
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .body(Full::new(Bytes::from(body.map_or_else(Vec::new, |data| {
                    serde_json::to_vec(&data).unwrap()
                }))))
                .unwrap();
            *request.headers_mut() = headers;
            for (name, value) in [
                (header::HOST, "inventory"),
                (header::CONTENT_TYPE, "application/json"),
                (header::CONNECTION, "close"),
            ] {
                request
                    .headers_mut()
                    .insert(name, HeaderValue::from_static(value));
            }
            let (mut sender, driver) = hyper::client::conn::http1::handshake(TokioIo::new(
                tokio::net::TcpStream::connect(address).await.unwrap(),
            ))
            .await
            .unwrap();
            let mut tasks = JoinSet::new();
            tasks.spawn(driver);
            let (parts, body) = sender.send_request(request).await.unwrap().into_parts();
            let bytes = Limited::new(body, 16 * 1024)
                .collect()
                .await
                .unwrap()
                .to_bytes();
            let body = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            };
            assert_eq!(
                parts.headers.get(header::CACHE_CONTROL).unwrap(),
                "no-store",
            );
            (parts.status, parts.headers, body)
        })
        .await
        .unwrap()
    }

    const POST: &str = "inventory.purchase-receipt.post";
    const SOURCE: &str = "procurement.purchase-order.receipt-source.read";
    const FRIDAY: &str = "2026-11-27T15:00:00Z";
    const MONDAY: &str = "2026-11-30T09:00:00Z";
    let (uri, db, drop_database) = receipt_fixture().await;
    let store = Store::open(&db).await.unwrap();
    let sample = command(SCOPE, 11, "6");
    let stock = stock(sample, "NM-ENDPLATE");
    seed_waiting_endplates(&db, sample, &stock_key(&stock)).await;
    db.collection::<Document>("material_plans")
        .update_one(
            doc! {"_id": sales_key(sample.sales)},
            doc! {"$set": {
                "plan.materials.0.requested": "18", "plan.materials.0.uncovered": "10",
            }},
        )
        .await
        .unwrap();
    let friday = Some(DateTime::parse_rfc3339_str(FRIDAY).unwrap());
    let line = Line {
        order: ORDER,
        line: LINE,
        purchase: PURCHASE,
    };
    let inventory = fixture_auth(SCOPE, None, &[POST]);
    let procurement = fixture_auth(SCOPE, None, &[SOURCE]);
    let online = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        &format!("/v1/procurement/proposals/by-plan/{PLAN}/purchase-orders/receipt-source"),
        get({
            let online = online.clone();
            let calls = calls.clone();
            move |headers: HeaderMap| async move {
                calls.fetch_add(1, Ordering::Relaxed);
                let actor = crate::query::authorize(&procurement, &headers, SOURCE)?;
                if actor.actor != SCOPE.actor {
                    return Err(StatusCode::FORBIDDEN);
                }
                if !online.load(Ordering::Relaxed) {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
                Ok((
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "plan_id": PLAN,
                        "lines": [{
                            "purchase_order_id": PURCHASE.order, "purchase_line_id": PURCHASE.line,
                            "sku":"NM-ENDPLATE","revision":null,"unit":"EA","ordered_pieces":"10"
                        }]
                    })),
                ))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = Owner::Loopback(listener.local_addr().unwrap());
    let mut tasks = JoinSet::new();
    tasks.spawn(async { axum::serve(listener, app).await });

    let received = Receiving::authorize(&store, &inventory, &fixture_headers(SCOPE)).unwrap();
    let missing = Line {
        line: Uuid::new_v4(),
        ..line
    };
    assert_eq!(
        received.prepare(missing, None, "6", peer).await,
        Err(application::Failure::Storage(Failure::Rejected(
            Reject::NotFound
        )))
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let Prepare::Created(pending) = received.prepare(line, None, "6", peer).await.unwrap() else {
        panic!("expected a newly prepared intent");
    };
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        received.reopen(line).await.unwrap().as_ref(),
        Some(&pending)
    );
    assert_eq!(
        received.prepare(line, None, "6", peer).await,
        Ok(Prepare::Replay(pending))
    );
    let intent = received.reopen(line).await.unwrap().unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    online.store(false, Ordering::Relaxed);
    assert_eq!(
        received
            .confirm(line, intent.command.receipt_id, "6", friday, peer)
            .await,
        Err(application::Failure::Owner(StatusCode::SERVICE_UNAVAILABLE))
    );
    assert_eq!(received.reopen(line).await.unwrap(), Some(intent));
    assert_eq!(
        store
            .majority_read(RECEIPTS)
            .count_documents(doc! {"outbox": {"$exists": true}})
            .await
            .unwrap(),
        0,
    );
    let intent = received.reopen(line).await.unwrap().unwrap();
    online.store(true, Ordering::Relaxed);
    let Post::Created(original) = received
        .confirm(line, intent.command.receipt_id, "6", friday, peer)
        .await
        .unwrap()
    else {
        panic!("expected the original confirmed lot");
    };
    assert_eq!(original.effect.plan_held, 14);
    assert_eq!(original.effect.line_open, 4);
    assert_eq!(original.effective_accepted_at, friday);
    assert!(Some(original.posted_at) > friday);
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    // Reconstruct Inventory's client and authenticate the same actor again. The
    // original command and snapshot must survive while the owner is offline.
    online.store(false, Ordering::Relaxed);
    let reconnected = Client::with_uri_str(&uri).await.unwrap();
    let recovered = Store::open(&test_database(&reconnected, db.name()))
        .await
        .unwrap();
    let received = Receiving::authorize(&recovered, &inventory, &fixture_headers(SCOPE)).unwrap();
    let after = received.reopen(line).await.unwrap().unwrap();
    assert_eq!(after.confirmed.as_deref(), Some(&original));
    assert_eq!(
        received
            .confirm(line, intent.command.receipt_id, "6", friday, peer)
            .await,
        Ok(Post::Replay(original)),
    );
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    assert_eq!(
        recovered
            .majority_read(LEDGER)
            .count_documents(doc! {"_id.kind": "purchase-receipt"})
            .await
            .unwrap(),
        1,
    );

    let routes = http::router(
        recovered.clone(),
        fixture_auth(SCOPE, None, &[POST, "inventory.purchase-receipt.read"]),
        peer,
        None,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tasks.spawn(async { axum::serve(listener, routes).await });
    let receipt_path = format!(
        "/v1/inventory/reservations/{ORDER}/{LINE}/material-plan/purchase-orders/{}/lines/{}/receipts",
        PURCHASE.order, PURCHASE.line
    );
    let intent_path = format!("{receipt_path}/intent");
    let (status, headers, body) =
        call(address, Method::GET, &intent_path, HeaderMap::new(), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(headers.get(header::WWW_AUTHENTICATE).unwrap(), "Bearer");
    assert_eq!(body, Value::Null);
    let (status, _, body) = call(
        address,
        Method::GET,
        &intent_path,
        fixture_headers(SCOPE),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "confirmed");
    assert_eq!(
        body["receipt"]["receipt_id"],
        intent.command.receipt_id.to_string()
    );
    assert_eq!(
        body["receipt"]["allocation_after"]["plan_held_pieces"],
        "14"
    );
    let (_, _, allocation) = call(
        address,
        Method::GET,
        &receipt_path,
        fixture_headers(SCOPE),
        None,
    )
    .await;
    assert_eq!(allocation, body["receipt"]["allocation_after"]);
    let (status, _, replayed) = call(
        address,
        Method::POST,
        &receipt_path,
        fixture_headers(SCOPE),
        Some(json!({
            "receipt_id": intent.command.receipt_id, "pieces": "6",
            "effective_accepted_at": "2026-11-27T16:00:00+01:00"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replayed, body["receipt"]);
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    for changed in [
        json!({"receipt_id": intent.command.receipt_id, "pieces": "6"}),
        json!({"receipt_id": intent.command.receipt_id, "pieces": "6", "effective_accepted_at": MONDAY}),
    ] {
        let (status, _, body) = call(
            address,
            Method::POST,
            &receipt_path,
            fixture_headers(SCOPE),
            Some(changed),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "receipt_intent_changed");
    }
    let (status, _, _) = call(
        address,
        Method::POST,
        &intent_path,
        fixture_headers(SCOPE),
        Some(json!({"pieces": "6"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = call(
        address,
        Method::POST,
        &intent_path,
        fixture_headers(SCOPE),
        Some(
            json!({"pieces": "6", "acknowledged_receipt_id": intent.command.receipt_id,
                    "warehouse_id": WAREHOUSE}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    let checkpoint_path = format!("{receipt_path}/checkpoint");
    let timing_path = format!("{receipt_path}/timing");
    let get_timing = |scope| {
        call(
            address,
            Method::GET,
            &timing_path,
            fixture_headers(scope),
            None,
        )
    };
    let get_checkpoint = |scope| {
        call(
            address,
            Method::GET,
            &checkpoint_path,
            fixture_headers(scope),
            None,
        )
    };
    let (status, _, body) = get_checkpoint(SCOPE).await;
    assert_eq!(
        (status, body),
        (StatusCode::SERVICE_UNAVAILABLE, Value::Null)
    );
    let (status, _, body) = get_timing(SCOPE).await;
    assert_eq!(
        (status, body),
        (StatusCode::SERVICE_UNAVAILABLE, Value::Null)
    );
    online.store(true, Ordering::Relaxed);
    let (status, _, mut body) = get_checkpoint(SCOPE).await;
    assert_eq!(status, StatusCode::OK);
    let observed_at = body.as_object_mut().unwrap().remove("observed_at").unwrap();
    assert!(DateTime::parse_rfc3339_str(observed_at.as_str().unwrap()).is_ok());
    assert_eq!(
        body,
        json!({
            "tenant_id": SCOPE.tenant, "organization_id": SCOPE.organization,
            "order_id": ORDER, "line_id": LINE, "plan_id": PLAN,
            "purchase_order_id": PURCHASE.order, "purchase_line_id": PURCHASE.line,
            "sku": "NM-ENDPLATE", "revision": null, "unit": "EA",
            "accepted_pieces": "6", "through_receipt_sequence": 1, "completeness": "complete"
        })
    );
    for scope in [
        erp4us_identity::Scope {
            tenant: PLAN,
            ..SCOPE
        },
        erp4us_identity::Scope {
            organization: PLAN,
            ..SCOPE
        },
    ] {
        let (status, _, body) = get_checkpoint(scope).await;
        assert_eq!((status, body), (StatusCode::FORBIDDEN, Value::Null));
        let (status, _, body) = get_timing(scope).await;
        assert_eq!((status, body), (StatusCode::FORBIDDEN, Value::Null));
    }
    let foreign = checkpoint_path.replace(&PURCHASE.line.to_string(), &PLAN.to_string());
    let (status, _, body) =
        call(address, Method::GET, &foreign, fixture_headers(SCOPE), None).await;
    assert_eq!((status, body), (StatusCode::NOT_FOUND, Value::Null));
    let foreign = timing_path.replace(&PURCHASE.line.to_string(), &PLAN.to_string());
    let (status, _, body) =
        call(address, Method::GET, &foreign, fixture_headers(SCOPE), None).await;
    assert_eq!((status, body), (StatusCode::NOT_FOUND, Value::Null));
    let calls_before_second = calls.load(Ordering::Relaxed);
    let (status, _, body) = call(
        address,
        Method::GET,
        &format!("{timing_path}?as_of={FRIDAY}"),
        fixture_headers(SCOPE),
        None,
    )
    .await;
    assert_eq!((status, body), (StatusCode::BAD_REQUEST, Value::Null));
    assert!(matches!(
        application::timing(&recovered, &inventory, &fixture_headers(SCOPE), line, peer).await,
        Err(application::Failure::Owner(StatusCode::FORBIDDEN))
    ));
    assert_eq!(calls.load(Ordering::Relaxed), calls_before_second);
    let (status, _, prepared) = call(
        address,
        Method::POST,
        &intent_path,
        fixture_headers(SCOPE),
        Some(json!({"pieces": "4", "acknowledged_receipt_id": intent.command.receipt_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(prepared["state"], "prepared");
    let original_receipt_id = intent.command.receipt_id.to_string();
    assert_ne!(prepared["receipt_id"], original_receipt_id);
    let (status, _, before_post) = get_timing(SCOPE).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before_post["checkpoint"]["through_receipt_sequence"], 1);
    assert_eq!(before_post["receipts"].as_array().unwrap().len(), 1);
    let (status, _, _) = call(
        address,
        Method::POST,
        &receipt_path,
        fixture_headers(SCOPE),
        Some(json!({
            "receipt_id": prepared["receipt_id"], "pieces": prepared["pieces"],
            "effective_accepted_at": "9999-12-31T23:59:59Z",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, posted) = call(
        address,
        Method::POST,
        &receipt_path,
        fixture_headers(SCOPE),
        Some(json!({
            "receipt_id": prepared["receipt_id"], "pieces": prepared["pieces"],
            "effective_accepted_at": MONDAY,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(posted["allocation_after"]["through_receipt_sequence"], 2);
    assert_eq!(posted["allocation_after"]["plan_held_pieces"], "18");
    assert_eq!(posted["allocation_after"]["line_open_pieces"], "0");
    assert_eq!(calls.load(Ordering::Relaxed), calls_before_second + 4);

    // Neither a negative lot nor an intent with a reversal reference may rewrite the history.
    for invalid in [
        json!({"receipt_id": prepared["receipt_id"], "pieces": "-4"}),
        json!({"receipt_id": prepared["receipt_id"], "pieces": "4", "reverses_receipt_id": original_receipt_id}),
    ] {
        let (status, _, _) = call(
            address,
            Method::POST,
            &receipt_path,
            fixture_headers(SCOPE),
            Some(invalid),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, _, _) = call(
        address,
        Method::PATCH,
        &receipt_path,
        fixture_headers(SCOPE),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (status, _, timing) = get_timing(SCOPE).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(timing["record_completeness"], "complete");
    assert_eq!(timing["effective_time_completeness"], "complete");
    assert_eq!(timing["source"], "inventory_confirmed_purchase_receipts");
    assert_eq!(timing["corrections"], "unsupported");
    assert_eq!(timing["checkpoint"]["accepted_pieces"], "10");
    assert_eq!(timing["checkpoint"]["through_receipt_sequence"], 2);
    assert_eq!(
        timing["receipts"],
        json!([
            {
                "receipt_id": original_receipt_id, "sequence": 1, "pieces": "6",
                "posted_at": replayed["posted_at"], "effective_accepted_at": FRIDAY,
                "effective_time_source": "receiver_attested"
            },
            {
                "receipt_id": posted["receipt_id"], "sequence": 2, "pieces": "4",
                "posted_at": posted["posted_at"], "effective_accepted_at": MONDAY,
                "effective_time_source": "receiver_attested"
            },
        ])
    );
    assert_eq!(
        recovered
            .majority_read(LEDGER)
            .count_documents(doc! {"_id.kind": "purchase-receipt"})
            .await
            .unwrap(),
        2,
    );
    tasks.shutdown().await;
    if drop_database {
        db.drop().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires disposable loopback Mongo replica set and empty JetStream; run before Procurement transport test"]
async fn receipt_transport_publish_committed_inventory_outbox() {
    let (db, jetstream, drop_database) = transport::connect("inventory").await;
    let ops = jetstream.operations();
    assert_eq!(
        ops.query_account().await.unwrap().streams,
        0,
        "the proof must start with an empty, disposable JetStream"
    );
    let store = Store::open(&db).await.unwrap();
    let first = command(SCOPE, 11, "6");
    let destination = stock(first, "NM-ENDPLATE");
    let issued = source(first, &destination.item);
    seed_waiting_endplates(&db, first, &stock_key(&destination)).await;
    let mut committed = Vec::new();
    let mut acknowledged = None;
    for lot in [11, 12] {
        let Prepare::Created(intent) = store
            .prepare_with_candidate(
                preparation(first, acknowledged),
                Uuid::from_u128(lot),
                &issued,
                &destination,
            )
            .await
            .unwrap()
        else {
            panic!("expected a distinct prepared lot");
        };
        let command = intent.command;
        let Post::Created(saved) = store
            .post(command.into(), &issued, &destination, ActorKind::User)
            .await
            .unwrap()
        else {
            panic!("expected a new committed lot");
        };
        let row = store
            .majority_read(RECEIPTS)
            .find_one(doc! {
                "_id": receipt_key(command), "outbox.pending": true,
                "outbox.messageId": saved.message_id.to_string(),
            })
            .projection(doc! {"_id": 0, "outbox.envelope": 1})
            .await
            .unwrap()
            .unwrap();
        let body = row
            .get_document("outbox")
            .unwrap()
            .get_str("envelope")
            .unwrap();
        let event: Envelope<fact::Posted> = serde_json::from_str(body).unwrap();
        assert_eq!(event.message_id, saved.message_id);
        // JetStream::publish must send the same body, not a reconstructed fixture.
        assert_eq!(serde_json::to_string(&event).unwrap(), body);
        committed.push((command, event));
        acknowledged = Some(command.receipt_id);
    }
    let scope = first.sales.scope;
    assert_eq!(
        store
            .publish_pending_receipt(scope, committed[0].0.receipt_id, &jetstream, None)
            .await,
        Err(outbox::Failure::NotAcknowledged),
        "a failed broker acknowledgement must leave the original receipt pending",
    );
    let foreign = Organization {
        organization: Uuid::new_v4(),
        ..scope
    };
    assert_eq!(
        store
            .publish_pending_receipt(foreign, committed[0].0.receipt_id, &jetstream, None)
            .await,
        Ok(None),
    );

    let Delivery::JetStream(name) = fact::Posted::DELIVERY else {
        panic!("the owner contract requires JetStream");
    };
    ops.create_stream(stream::Config {
        name: name.into(),
        description: Some(transport::STREAM_MARKER.into()),
        subjects: vec![committed[0].1.subject().unwrap()],
        storage: stream::StorageType::Memory,
        max_messages: 3,
        max_age: Duration::from_secs(900),
        max_message_size: 8 * 1024,
        discard: stream::DiscardPolicy::New,
        ..Default::default()
    })
    .await
    .unwrap();
    // Deliver the second physical lot first. Separate test processes share only this stream.
    for (sequence, (command, _)) in (1..).zip(committed.iter().rev()) {
        let receipt = command.receipt_id;
        assert_eq!(
            store
                .publish_pending_receipt(scope, receipt, &jetstream, None)
                .await
                .unwrap(),
            Some((sequence, false)),
        );
        assert_eq!(
            store
                .publish_pending_receipt(scope, receipt, &jetstream, None)
                .await
                .unwrap(),
            None,
        );
    }
    if drop_database {
        db.drop().await.unwrap();
    }
}
