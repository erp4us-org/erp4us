use super::*;
use crate::{
    material_plan::{self, READ, exact::saved, handoff},
    netting::GrossPlan,
    preview::Warehouse,
    receipt::{fixture_auth, fixture_headers},
};
use axum::{
    body::Bytes,
    extract::{Path, State},
};
use mongodb::Client;
use serde_json::{Value, json};

const PERMISSIONS: &[&str] = &[
    CREATE,
    READ,
    "manufacturing.plan.read",
    "inventory.material-plan.send",
];

fn quantity(value: &str, unit: &str) -> Value {
    json!({"value": value, "unit": unit})
}

fn evidence(warehouse: Uuid, event: Uuid, kg: Uuid, ea: Uuid) -> Evidence {
    serde_json::from_value(json!({
        "sourceEventId": event,
        "basis": {"kind": "material", "warehouseId": warehouse, "pieces": 10,
                  "bom": {"sku": "ROOT", "revision": "A"}},
        "leaves": [
            {"sku": "COUNT", "revision": null, "articleId": Uuid::new_v4(),
             "unitRolesRevision": 3, "demandId": ea, "stockIncrement": quantity("1", "EA"),
             "grossStock": quantity("100", "EA"), "coveredStock": quantity("10", "EA"),
             "netShortageStock": quantity("90", "EA")},
            {"sku": "WEIGHT", "revision": "B", "articleId": Uuid::new_v4(),
             "unitRolesRevision": 2, "demandId": kg, "stockIncrement": quantity("0.001", "KG"),
             "grossStock": quantity("0.25", "KG"), "coveredStock": quantity("0.05", "KG"),
             "netShortageStock": quantity("0.2", "KG")},
        ],
    }))
    .unwrap()
}

fn intent(demand: Uuid, quantity: Value, sourcing: Value) -> Intent {
    serde_json::from_value(
        json!({"demandId": demand, "allocatedStock": quantity, "sourcing": sourcing}),
    )
    .unwrap()
}

fn make(demand: Uuid, value: &str, unit: &str) -> Intent {
    intent(demand, quantity(value, unit), json!({"kind": "make"}))
}

fn buy(demand: Uuid, supplier: Uuid, value: &str, unit: &str, increment: &str) -> Intent {
    intent(
        demand,
        quantity(value, unit),
        json!({"kind": "buy", "supplierId": supplier, "purchase": quantity(value, unit),
               "purchaseIncrement": quantity(increment, unit)}),
    )
}

fn line() -> Line {
    Line {
        order: Uuid::new_v4(),
        line: Uuid::new_v4(),
    }
}

async fn seed_reservation(
    db: &Database,
    scope: Scope,
    line: Line,
    warehouse: &Warehouse,
    event: Uuid,
) {
    preview::reservations(db)
        .insert_one(doc! {
            "_id": key(scope, line.order, line.line).unwrap(),
            "stock": warehouse.stock_key("ROOT", Some("A")),
            "sourceEventId": event.to_string(), "requested": 10, "reserved": 0, "outstanding": 10,
        })
        .await
        .unwrap();
}

async fn legacy(state: &Inventory, scope: Scope, line: Line) -> Result<Uuid, StatusCode> {
    let id = key(scope, line.order, line.line)?;
    let row = preview::reservations(&state.db)
        .find_one(doc! {"_id": &id})
        .await
        .unwrap()
        .unwrap();
    let demand = Demand::read(scope, line.order, line.line, &row).unwrap();
    let gross: GrossPlan = serde_json::from_value(json!({
        "sku": "ROOT", "revision": "A", "pieces": "10", "tree":
        [{"sku": "COUNT", "revision": null, "pieces": "100", "children": []}]
    }))
    .unwrap();
    let tree = gross.checked(&demand.root, demand.pieces).unwrap();
    material_plan::persist(&state.db, scope, id, &demand, &tree)
        .await
        .map(|(plan, _)| plan.id)
        .map_err(planning_status)
}

async fn reopen(state: &Inventory, headers: &HeaderMap, line: Line) -> Result<View, StatusCode> {
    match material_plan::read(state, headers, line.order, line.line, PlanPath::Exact).await? {
        material_plan::PlanView::ExactSaved(view) => Ok(view),
        _ => Err(UNAVAILABLE),
    }
}

#[test]
fn rejects_missing_quantities_duplicate_demands_and_corrupt_allocations() {
    let target = line();
    let kg = Uuid::new_v4();
    let ea = Uuid::new_v4();
    let evidence = evidence(Uuid::new_v4(), Uuid::new_v4(), kg, ea);
    let mut invalid = evidence.clone();
    invalid.leaves[0].demand_id = Some(kg);
    assert!(invalid.checked().is_none());
    invalid.leaves[0].demand_id = Some(ea);
    invalid.leaves.swap(0, 1);
    assert!(invalid.checked().is_none());

    let mut view = View {
        plan_id: Uuid::new_v4(),
        order_id: target.order,
        line_id: target.line,
        evidence,
        allocations: vec![Allocation {
            allocation_id: Uuid::new_v4(),
            command_id: Uuid::new_v4(),
            actor_id: Uuid::new_v4(),
            intent: make(ea, "30", "EA"),
        }],
    };
    let record = |view: &View| doc! {"exactSavedPlan": bson::to_document(view).unwrap()};
    assert_eq!(
        saved::read(&record(&view), target.order, target.line).unwrap(),
        view
    );
    let mut incomplete = serde_json::to_value(&view).unwrap();
    incomplete["evidence"]["leaves"][0]
        .as_object_mut()
        .unwrap()
        .remove("coveredStock");
    assert_eq!(
        saved::read(
            &doc! {"exactSavedPlan": bson::to_document(&incomplete).unwrap()},
            target.order,
            target.line,
        ),
        Err(UNAVAILABLE)
    );
    let mut duplicate = view.allocations[0].clone();
    duplicate.command_id = Uuid::new_v4();
    view.allocations.push(duplicate);
    assert_eq!(
        saved::read(&record(&view), target.order, target.line),
        Err(UNAVAILABLE)
    );
}

#[tokio::test]
#[ignore = "requires a disposable MongoDB replica set"]
async fn mongo_admits_exact_plans_and_replays_allocations() {
    let uri = std::env::var("INVENTORY_RECEIPT_TEST_MONGO_URI").unwrap();
    let connect = || async {
        Client::with_uri_str(&uri)
            .await
            .unwrap()
            .default_database()
            .unwrap()
    };
    let db = connect().await;
    initialize(&db).await.unwrap();
    let scope = Scope {
        tenant: Uuid::new_v4(),
        organization: Uuid::new_v4(),
        actor: Uuid::new_v4(),
    };
    let state = |db, scope, permissions| Inventory {
        db,
        auth: fixture_auth(scope, None, permissions),
        stock_warehouse: None,
    };
    let mut owner = state(db.clone(), scope, PERMISSIONS);
    let headers = fixture_headers(scope);
    let warehouse = Warehouse {
        tenant: scope.tenant,
        organization: scope.organization,
        id: Uuid::new_v4(),
    };
    let stock = warehouse.stock_key("COUNT", None);
    let balances = db.collection::<Document>("balances");
    balances
        .insert_one(doc! {"_id": &stock, "available": 0})
        .await
        .unwrap();

    let exact = line();
    let historical = line();
    let competing = line();
    let event = Uuid::new_v4();
    for selection in [exact, historical, competing] {
        seed_reservation(&db, scope, selection, &warehouse, event).await;
    }
    let kg = Uuid::new_v4();
    let ea = Uuid::new_v4();
    let input = evidence(warehouse.id, event, kg, ea);
    let mut changed = input.clone();
    changed.source_event_id = Uuid::new_v4();
    assert_eq!(
        admit(&owner, &headers, exact, changed.clone()).await,
        Err(CONFLICT)
    );
    let (plan_id, created) = admit(&owner, &headers, exact, input.clone()).await.unwrap();
    assert!(created);
    assert_eq!(legacy(&owner, scope, exact).await, Err(CONFLICT));
    assert_eq!(admit(&owner, &headers, exact, changed).await, Err(CONFLICT));
    assert_eq!(
        material_plan::create(
            State(owner.clone()),
            headers.clone(),
            Path((exact.order, exact.line)),
            Bytes::new()
        )
        .await
        .err(),
        Some(CONFLICT)
    );
    legacy(&owner, scope, historical).await.unwrap();
    assert_eq!(
        admit(&owner, &headers, historical, input.clone()).await,
        Err(CONFLICT)
    );
    let (legacy_race, exact_race) = tokio::join!(
        legacy(&owner, scope, competing),
        admit(&owner, &headers, competing, input.clone()),
    );
    let winner = match (legacy_race, exact_race) {
        (Ok(id), Err(CONFLICT)) | (Err(CONFLICT), Ok((id, true))) => id,
        result => panic!("expected one admission: {result:?}"),
    };
    let guarded = preview::reservations(&db)
        .find_one(doc! {"_id": key(scope, competing.order, competing.line).unwrap()})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        guarded.get_str("materialPlanId"),
        Ok(winner.to_string().as_str())
    );
    assert_eq!(
        plans(&db)
            .count_documents(doc! {
                "_id.tenantId": scope.tenant.to_string(), "_id.organizationId": scope.organization.to_string(),
            })
            .await
            .unwrap(),
        3
    );

    let covered = line();
    seed_reservation(&db, scope, covered, &warehouse, event).await;
    let mut zero = input.clone();
    for leaf in &mut zero.leaves {
        leaf.covered_stock = leaf.gross_stock.clone();
        leaf.net_shortage_stock.value = "0".into();
        leaf.demand_id = None;
    }
    let (covered_id, _) = admit(&owner, &headers, covered, zero.clone())
        .await
        .unwrap();
    let service = line();
    let no_materials = Evidence {
        source_event_id: Uuid::new_v4(),
        basis: Basis::ServiceOnly,
        leaves: vec![],
    };
    let (service_id, _) = admit(&owner, &headers, service, no_materials.clone())
        .await
        .unwrap();
    assert_eq!(
        reopen(&owner, &headers, covered).await.unwrap().evidence,
        zero
    );
    assert_eq!(
        reopen(&owner, &headers, service).await.unwrap().evidence,
        no_materials
    );
    for (target, id) in [(covered, covered_id), (service, service_id)] {
        assert_eq!(
            allocate(
                &owner,
                &headers,
                target,
                id,
                Uuid::new_v4(),
                make(ea, "1", "EA")
            )
            .await,
            Err(StatusCode::NOT_FOUND)
        );
    }

    let supplier_a = Uuid::new_v4();
    let supplier_b = Uuid::new_v4();
    let packed = intent(
        ea,
        quantity("24", "EA"),
        json!({"kind": "buy", "supplierId": supplier_a, "purchase": quantity("2", "CASE"),
               "purchaseIncrement": quantity("1", "CASE"),
               "pack": {"ruleId": Uuid::new_v4(), "ruleRevision": 7, "stockPerPack": quantity("12", "EA")}}),
    );
    let command = Uuid::new_v4();
    let lost = allocate(&owner, &headers, exact, plan_id, command, packed.clone())
        .await
        .unwrap();
    // Drop the application owner and reopen through a new client after losing the reply.
    drop(owner);
    owner = state(connect().await, scope, PERMISSIONS);
    assert_eq!(
        admit(&owner, &headers, exact, input.clone()).await,
        Ok((plan_id, false))
    );
    assert_eq!(
        allocate(&owner, &headers, exact, plan_id, command, packed.clone()).await,
        Ok(lost.clone())
    );
    assert_eq!(
        allocation_evidence(&owner, &headers, exact, plan_id, lost.allocation_id).await,
        Ok((lost.clone(), input.leaves[0].clone()))
    );
    let mut changed_pack = packed.clone();
    let saved::Sourcing::Buy {
        pack: Some(pack), ..
    } = &mut changed_pack.sourcing
    else {
        panic!("expected a frozen pack")
    };
    pack.rule_revision += 1;
    assert_eq!(
        allocate(&owner, &headers, exact, plan_id, command, changed_pack).await,
        Err(CONFLICT)
    );
    let second_exact = line();
    seed_reservation(&db, scope, second_exact, &warehouse, event).await;
    let (second_id, _) = admit(&owner, &headers, second_exact, input.clone())
        .await
        .unwrap();
    assert_eq!(
        allocate(
            &owner,
            &headers,
            second_exact,
            second_id,
            command,
            packed.clone()
        )
        .await,
        Err(CONFLICT)
    );
    assert!(
        reopen(&owner, &headers, second_exact)
            .await
            .unwrap()
            .allocations
            .is_empty()
    );

    for invalid in [
        make(ea, "0.5", "EA"),
        make(kg, "0.1251", "KG"),
        make(kg, "1", "EA"),
    ] {
        assert_eq!(
            allocate(&owner, &headers, exact, plan_id, Uuid::new_v4(), invalid).await,
            Err(StatusCode::UNPROCESSABLE_ENTITY)
        );
    }
    let made = allocate(
        &owner,
        &headers,
        exact,
        plan_id,
        Uuid::new_v4(),
        make(ea, "30", "EA"),
    )
    .await
    .unwrap();
    let other = allocate(
        &owner,
        &headers,
        exact,
        plan_id,
        Uuid::new_v4(),
        buy(ea, supplier_b, "36", "EA", "1"),
    )
    .await
    .unwrap();
    let fractional = buy(kg, supplier_b, "0.125", "KG", "0.001");
    let kg_buy = allocate(&owner, &headers, exact, plan_id, Uuid::new_v4(), fractional)
        .await
        .unwrap();
    let attempt = || {
        allocate(
            &owner,
            &headers,
            exact,
            plan_id,
            Uuid::new_v4(),
            make(kg, "0.075", "KG"),
        )
    };
    let (first, second) = tokio::join!(attempt(), attempt());
    let final_kg = match (first, second) {
        (Ok(allocation), Err(CONFLICT)) | (Err(CONFLICT), Ok(allocation)) => allocation,
        result => panic!("expected one remaining-budget claim: {result:?}"),
    };
    let saved = reopen(&owner, &headers, exact).await.unwrap();
    assert_eq!(saved.evidence, input);
    assert_eq!(saved.allocations, [lost, made, other, kg_buy, final_kg]);
    assert!(
        saved
            .remaining()
            .unwrap()
            .values()
            .all(|(_, remaining)| *remaining == 0)
    );
    assert_eq!(
        allocate(&owner, &headers, exact, plan_id, command, packed.clone()).await,
        Ok(saved.allocations[0].clone())
    );

    for foreign in [
        Scope {
            tenant: Uuid::new_v4(),
            ..scope
        },
        Scope {
            organization: Uuid::new_v4(),
            ..scope
        },
    ] {
        let subject = state(db.clone(), foreign, PERMISSIONS);
        let foreign_headers = fixture_headers(foreign);
        assert_eq!(
            reopen(&subject, &foreign_headers, exact).await,
            Err(StatusCode::NOT_FOUND)
        );
        assert_eq!(
            allocate(
                &subject,
                &foreign_headers,
                exact,
                plan_id,
                command,
                packed.clone()
            )
            .await,
            Err(StatusCode::NOT_FOUND)
        );
        assert_eq!(
            allocation_evidence(
                &subject,
                &foreign_headers,
                exact,
                plan_id,
                saved.allocations[0].allocation_id
            )
            .await,
            Err(StatusCode::NOT_FOUND)
        );
        assert_eq!(
            admit(&subject, &foreign_headers, exact, input.clone()).await,
            Err(StatusCode::NOT_FOUND)
        );
    }
    let denied = state(db.clone(), scope, &[]);
    assert_eq!(
        reopen(&denied, &headers, exact).await,
        Err(StatusCode::FORBIDDEN)
    );
    assert_eq!(
        admit(&denied, &headers, exact, input.clone()).await,
        Err(StatusCode::FORBIDDEN)
    );
    assert_eq!(
        allocate(&denied, &headers, exact, plan_id, command, packed.clone()).await,
        Err(StatusCode::FORBIDDEN)
    );
    let actor = Scope {
        actor: Uuid::new_v4(),
        ..scope
    };
    assert_eq!(
        allocate(
            &state(db.clone(), actor, PERMISSIONS),
            &fixture_headers(actor),
            exact,
            plan_id,
            command,
            packed
        )
        .await,
        Err(CONFLICT)
    );
    assert_eq!(
        material_plan::get(
            State(owner.clone()),
            headers.clone(),
            Path((exact.order, exact.line))
        )
        .await
        .err(),
        Some(StatusCode::NOT_FOUND)
    );
    assert_eq!(
        handoff::send(
            State(owner.clone()),
            headers.clone(),
            Path((exact.order, exact.line)),
            Bytes::new()
        )
        .await
        .err(),
        Some(StatusCode::NOT_FOUND)
    );
    assert_eq!(
        plans(&db)
            .count_documents(doc! {"handoff": {"$exists": true}})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        balances.find_one(doc! {"_id": &stock}).await.unwrap(),
        Some(doc! {"_id": stock, "available": 0})
    );
    assert_eq!(
        db.collection::<Document>("stock_movements")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}
