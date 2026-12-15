//! Quantitative Inventory owner proof using the published synthetic receipts
//! and the same opening stock and BOM as the browser scenario.

use super::*;
use crate::receipt::mongo::receive::PostingAccess::{NewOrReplay, ReplayOnly};
use crate::{
    consumer::{ConfirmedOrder, OrderFact, line_fact},
    material_plan::plan_for_execution_fixture,
    preview,
    production_wire::CompletionRecorded,
};
use erp4us_messaging::HeaderMap;
use std::collections::BTreeMap;

const FRAME: &str = "NM-1100";
const DRIVE: &str = "NM-1200";
const MODULE: &str = "NM-1000";
const PIECES: i32 = 10;

mod joined;

fn gross_tree(seed: &Value, sku: &str, revision: &str, pieces: i32) -> Vec<Value> {
    let recipe = seed["recipes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sku"] == sku && row["revision"] == revision)
        .unwrap();
    recipe["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| {
            let sku = part["sku"].as_str().unwrap();
            let total = pieces * i32::try_from(part["pieces"].as_i64().unwrap()).unwrap();
            let children = part["revision"]
                .as_str()
                .map_or_else(Vec::new, |revision| gross_tree(seed, sku, revision, total));
            json!({"sku": sku, "name": sku, "revision": part["revision"], "pieces": total.to_string(), "children": children})
        })
        .collect()
}

fn completion(mut body: Value, sales: SalesLine, plan: Uuid, sku: &str, tree: &[Value]) -> Vec<u8> {
    let id = Uuid::new_v4();
    body["messageId"] = json!(id);
    body["correlationId"] = json!(id);
    body["payload"]["orderId"] = json!(sales.order);
    body["payload"]["lineId"] = json!(sales.line);
    body["payload"]["planId"] = json!(plan);
    body["payload"]["runId"] = json!(Uuid::new_v4());
    body["payload"]["completionId"] = json!(Uuid::new_v4());
    body["payload"]["sku"] = json!(sku);
    let mut inputs: Vec<_> = tree.iter().collect();
    inputs.sort_by_key(|part| part["sku"].as_str().unwrap());
    body["payload"]["inputs"] = json!(
        inputs
            .iter()
            .map(|part| json!({
                "sku": part["sku"], "revision": part["revision"], "pieces": part["pieces"],
            }))
            .collect::<Vec<_>>()
    );
    serde_json::to_vec(&body).unwrap()
}

struct Scenario<'a> {
    store: &'a Store,
    sales: SalesLine,
    plan: Uuid,
    warehouse: Warehouse,
}

impl Scenario<'_> {
    async fn receive(&self, sku: &str, ordered: i32, lots: &[i32]) {
        let purchase = PurchaseLine {
            order: PURCHASE.order,
            line: Uuid::new_v4(),
        };
        let destination = StockKey {
            scope: self.sales.scope,
            warehouse: self.warehouse.id,
            item: Item {
                sku: sku.into(),
                revision: None,
            },
        };
        let issued = IssuedLine {
            scope: self.sales.scope,
            actor: SCOPE.actor,
            plan: self.plan,
            purchase,
            item: &destination.item,
            unit: "EA",
            ordered,
        };
        let mut previous = None;
        for (number, &pieces) in lots.iter().enumerate() {
            let selection = Selection::new(
                erp4us_identity::Scope {
                    tenant: self.sales.scope.tenant,
                    organization: self.sales.scope.organization,
                    actor: SCOPE.actor,
                },
                self.sales.order,
                self.sales.line,
                purchase,
            )
            .unwrap();
            let request = Preparation::new(selection, previous, &pieces.to_string()).unwrap();
            let Prepare::Created(intent) = self
                .store
                .prepare(request, &issued, &destination)
                .await
                .unwrap()
            else {
                panic!("new receipt for {sku}");
            };
            let command = intent.command;
            let Post::Created(saved) = self
                .store
                .post(command.into(), &issued, &destination, ActorKind::User)
                .await
                .unwrap()
            else {
                panic!("commit receipt for {sku}");
            };
            assert_eq!(
                saved.effect.line_open,
                ordered - lots[..=number].iter().sum::<i32>()
            );
            assert_eq!(
                self.store
                    .post(command.into(), &issued, &destination, ActorKind::User)
                    .await,
                Ok(Post::Replay(saved))
            );
            previous = Some(command.receipt_id);
        }
    }

    async fn missing(&self, sku: &str) -> BTreeMap<String, i32> {
        let read = self
            .store
            .observe_before_production(
                erp4us_identity::Scope {
                    tenant: self.sales.scope.tenant,
                    organization: self.sales.scope.organization,
                    actor: SCOPE.actor,
                },
                self.sales.order,
                self.sales.line,
                &Item {
                    sku: sku.into(),
                    revision: Some("A".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(read.plan, self.plan);
        assert_eq!(read.output_pieces, PIECES);
        read.inputs
            .into_iter()
            .filter(|(_, evidence)| evidence.missing > 0)
            .map(|(item, evidence)| (item.sku, evidence.missing))
            .collect()
    }
}

#[tokio::test]
#[ignore = "requires a dedicated disposable replica set and loopback JetStream"]
async fn mongo_reconciles_all_novamotion_materials_and_final_holds() {
    let (uri, db, drop_database) = receipt_fixture().await;
    let sale: Envelope<ConfirmedOrder> = serde_json::from_str(include_str!(
        "../../../../../../contracts/examples/nats/sales-order-confirmed-v1.json"
    ))
    .unwrap();
    sale.validate().unwrap();
    assert_eq!(sale.source_service, "erp4us.sales");
    let fact = line_fact(&sale).unwrap();
    let scope = (sale.tenant_id.unwrap(), sale.organization_id.unwrap());
    run_scenario(&db, scope, fact, Finish::Standalone { uri: &uri }).await;
    if drop_database {
        db.drop().await.unwrap();
    }
}

enum Finish<'a> {
    Standalone { uri: &'a str },
    Joined(&'a crate::receipt::mongo::receive::tests::Access),
}

/// Runs the scenario from the Sales confirmation of one `MODULE` line in `(tenant, organization)`.
async fn run_scenario(db: &Database, scope: (Uuid, Uuid), sale: OrderFact, finish: Finish<'_>) {
    use crate::receipt::mongo::production::{CONSUMPTIONS, POSTINGS, ResultOfPosting};

    let store = Store::open(db).await.unwrap();
    store.initialize_production_proof().await.unwrap();
    let seed: Value = serde_json::from_str(include_str!(
        "../../../../../manufacturing/src/novamotion.json"
    ))
    .unwrap();
    let [line] = sale.lines.as_slice() else {
        panic!("one confirmed line");
    };
    assert_eq!(line.requested, PIECES);
    assert_eq!(line.sku, MODULE);
    assert_eq!(line.product_revision.as_deref(), Some("A"));
    let warehouse = Warehouse {
        tenant: scope.0,
        organization: scope.1,
        id: WAREHOUSE,
    };
    let sales = SalesLine {
        scope: Organization {
            tenant: warehouse.tenant,
            organization: warehouse.organization,
        },
        order: sale.order_id,
        line: line.line_id,
    };
    preview::seed_warehouse(db, warehouse, true).await.unwrap();
    crate::sales_order::apply(db, warehouse, &sale)
        .await
        .unwrap();
    let root = gross_tree(&seed, MODULE, "A", PIECES);
    let gross = serde_json::from_value(json!({
        "sku": MODULE, "revision": "A", "pieces": PIECES.to_string(), "tree": &root, "materials": [],
    }))
    .unwrap();
    let scope = erp4us_identity::Scope {
        tenant: warehouse.tenant,
        organization: warehouse.organization,
        actor: SCOPE.actor,
    };
    let plan = plan_for_execution_fixture(db, scope, sales.order, sales.line, gross).await;
    let scenario = Scenario {
        store: &store,
        sales,
        plan,
        warehouse,
    };
    let plans = store.majority_read("material_plans");
    let line_key = sales_key(sales);
    let original = plans
        .find_one(doc! {"_id": &line_key})
        .await
        .unwrap()
        .unwrap();
    let snapshot: Value = serde_json::from_str(include_str!(
        "../../../../../../contracts/examples/nats/inventory-material-plan-netted-v1.json"
    ))
    .unwrap();
    let published_shortages: BTreeMap<_, _> = snapshot["payload"]["buyRows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["sku"].as_str().unwrap(),
                row["pieces"].as_str().unwrap(),
            )
        })
        .collect();
    let shortages: BTreeMap<_, _> = original
        .get_document("plan")
        .unwrap()
        .get_array("materials")
        .unwrap()
        .iter()
        .map(|row| row.as_document().unwrap())
        .filter(|row| row.get_str("uncovered") != Ok("0"))
        .map(|row| {
            (
                row.get_str("sku").unwrap(),
                row.get_str("uncovered").unwrap(),
            )
        })
        .collect();
    assert_eq!(shortages, published_shortages);
    let explanation = async || {
        let read = crate::material_plan::shortages::read(db, scope, sales.order, sales.line, plan)
            .await
            .unwrap();
        serde_json::to_value(read).unwrap()
    };
    let frozen = explanation().await;
    assert_eq!(
        frozen["shortages"][0],
        json!({
            "sku": "NM-ENDPLATE", "requested": "20", "reserved": "8", "uncovered": "12",
            "parent_paths": [[{"sku": "NM-1000", "revision": "A"}, {"sku": "NM-1100", "revision": "A"}]],
        })
    );
    let live = async || {
        store
            .observe_leaf_allocation(scope, sales.order, sales.line, plan)
            .await
            .unwrap()
            .allocation
    };
    let LeafAllocation::Observed(leaves) = live().await else {
        panic!("expected all tracked leaf materials while the plan is waiting");
    };
    assert_eq!(leaves.len(), 10);
    assert!(leaves.windows(2).all(|pair| pair[0].0 < pair[1].0));
    let (_, plates) = leaves.iter().find(|(sku, _)| sku == "NM-ENDPLATE").unwrap();
    assert_eq!((plates.required, plates.held, plates.missing), (20, 8, 12));
    assert!(
        leaves
            .iter()
            .any(|(sku, row)| sku == "NM-SCREW" && row.held == 120 && row.missing == 0)
    );

    let wire: Value = serde_json::from_str(include_str!(
        "../../../../../../contracts/examples/nats/manufacturing-production-run-completion-recorded-v1.json"
    )).unwrap();
    let template = &wire["envelope"];
    let frame = completion(
        template.clone(),
        sales,
        plan,
        FRAME,
        &gross_tree(&seed, FRAME, "A", PIECES),
    );
    let drive = completion(
        template.clone(),
        sales,
        plan,
        DRIVE,
        &gross_tree(&seed, DRIVE, "A", PIECES),
    );
    let module = completion(template.clone(), sales, plan, MODULE, &root);
    let deliver =
        |body: &[u8]| serde_json::from_slice::<Envelope<CompletionRecorded>>(body).unwrap();
    // Keep the second plate delivery available on the same purchase line.
    // Confirm drive supply first to prove that a different branch can post
    // even while the frame has no complete hold.
    scenario.receive("NM-MOTOR", 6, &[6]).await;
    scenario.receive("NM-SPINDLE", 10, &[10]).await;
    assert!(scenario.missing(DRIVE).await.is_empty());
    assert_eq!(
        scenario.missing(FRAME).await,
        BTreeMap::from([("NM-ENDPLATE".into(), 12)])
    );
    assert!(matches!(
        store.post_production_proof(deliver(&drive)).await,
        Ok(ResultOfPosting::Created(_))
    ));
    assert!(matches!(
        live().await,
        LeafAllocation::Unavailable(Unresolved::ExecutionStarted)
    ));
    assert_eq!(
        store.post_production_proof(deliver(&frame)).await,
        Err(Failure::Rejected(Reject::PlanIneligible))
    );
    scenario.receive("NM-ENDPLATE", 12, &[6, 6]).await;
    assert!(scenario.missing(FRAME).await.is_empty());
    assert!(matches!(
        store.post_production_proof(deliver(&frame)).await,
        Ok(ResultOfPosting::Created(_))
    ));
    assert_eq!(
        scenario.missing(MODULE).await,
        BTreeMap::from([("NM-RAIL".into(), 8), ("NM-SENSOR".into(), 10)])
    );
    scenario.receive("NM-RAIL", 8, &[3, 5]).await;
    scenario.receive("NM-SENSOR", 10, &[10]).await;
    assert!(scenario.missing(MODULE).await.is_empty());
    let jetstream = match finish {
        Finish::Standalone { uri } => Some(
            prove_final_delivery(
                &store,
                uri,
                db.name(),
                sales.scope,
                &wire["headers"],
                &module,
            )
            .await,
        ),
        Finish::Joined(_) => {
            assert!(matches!(
                store.post_production_proof(deliver(&module)).await,
                Ok(ResultOfPosting::Created(_))
            ));
            None
        }
    };
    assert!(matches!(
        live().await,
        LeafAllocation::Unavailable(Unresolved::ExecutionStarted)
    ));

    let balances = store.majority_read("balances");
    let ledger = store.majority_read(LEDGER);
    let scenario_stock = crate::netting::items(
        &crate::netting::checked(
            serde_json::from_value(json!({
                "sku": MODULE, "revision": "A", "pieces": PIECES.to_string(), "tree": root, "materials": [],
            }))
            .unwrap(),
            &Item {
                sku: MODULE.into(),
                revision: Some("A".into()),
            },
            PIECES,
        )
        .unwrap(),
    );
    for item in scenario_stock.into_iter().chain([Item {
        sku: MODULE.into(),
        revision: Some("A".into()),
    }]) {
        let key = warehouse.stock_key(&item.sku, item.revision.as_deref());
        let row = balances
            .find_one(doc! {"_id": &key})
            .await
            .unwrap()
            .unwrap();
        let expected = if item.sku == MODULE { PIECES } else { 0 };
        assert_eq!(row.get_i32("available"), Ok(0), "{}", item.sku);
        assert_eq!(row.get_i32("onHand"), Ok(expected), "{}", item.sku);
        let mut movements = ledger.find(doc! {"_id.stock": &key}).await.unwrap();
        use futures_util::TryStreamExt;
        let mut sum = 0;
        while let Some(movement) = movements.try_next().await.unwrap() {
            sum += movement.get_i32("quantity").unwrap();
        }
        assert_eq!(sum, expected, "ledger for {}", item.sku);
    }
    let reservation = store
        .majority_read("reservations")
        .find_one(doc! {"_id": &line_key})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            reservation.get_i32("reserved"),
            reservation.get_i32("outstanding")
        ),
        (Ok(10), Ok(0))
    );
    assert_eq!(
        store
            .majority_read(LINES)
            .count_documents(doc! {"allocation.open": 0})
            .await
            .unwrap(),
        5
    );
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "purchase-receipt"})
            .await
            .unwrap(),
        7
    );
    assert_eq!(
        ledger
            .count_documents(doc! {"_id.kind": "production-posting"})
            .await
            .unwrap(),
        15
    );
    assert_eq!(
        store
            .majority_read(POSTINGS)
            .count_documents(doc! {"outbox.pending": true})
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        store
            .majority_read(CONSUMPTIONS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        2
    );
    match finish {
        Finish::Standalone { uri } => scenario.ship(uri, db.name(), &jetstream.unwrap()).await,
        Finish::Joined(access) => joined::dispatch(&scenario, access).await,
    }
    assert_eq!(
        plans.find_one(doc! {"_id": &line_key}).await.unwrap(),
        Some(original)
    );
    assert_eq!(explanation().await, frozen);
}

async fn prove_final_delivery(
    store: &Store,
    uri: &str,
    database: &str,
    scope: Organization,
    example_headers: &Value,
    module: &[u8],
) -> erp4us_messaging::JetStream {
    use crate::receipt::mongo::production::ResultOfPosting;

    let event: Envelope<CompletionRecorded> = serde_json::from_slice(module).unwrap();
    let subject = &event.message_type;
    let message = event.message_id.to_string();
    let mut headers = HeaderMap::new();
    for (header, value) in example_headers.as_object().unwrap() {
        headers.insert(header.as_str(), value.as_str().unwrap());
    }
    for header in ["Erp4us-Message-Id", "Erp4us-Correlation-Id", "Nats-Msg-Id"] {
        headers.insert(header, message.as_str());
    }
    let foreign = Organization {
        organization: Uuid::new_v4(),
        ..scope
    };
    assert_eq!(
        store
            .post_production_delivery(foreign, subject, &headers, module, NewOrReplay)
            .await,
        Err(Failure::Rejected(Reject::InvalidSource))
    );
    headers.insert("Erp4us-Source", "erp4us.inventory");
    assert_eq!(
        store
            .post_production_delivery(scope, subject, &headers, module, NewOrReplay)
            .await,
        Err(Failure::Rejected(Reject::InvalidSource))
    );
    headers.insert("Erp4us-Source", "erp4us.manufacturing");
    assert_eq!(
        store
            .post_production_delivery(scope, subject, &headers, module, ReplayOnly)
            .await,
        Err(Failure::Rejected(Reject::NotFound))
    );
    let client = Client::with_uri_str(uri).await.unwrap();
    let reopened = Store::open(&test_database(&client, database))
        .await
        .unwrap();
    let jetstream = super::receive::tests::post_and_replay(store, &reopened, scope, &event).await;
    headers.insert("Nats-Msg-Id", format!("replay-1-{message}"));
    assert!(matches!(
        store
            .post_production_delivery(scope, subject, &headers, module, ReplayOnly)
            .await,
        Ok(ResultOfPosting::Replay(_))
    ));
    jetstream
}

impl Scenario<'_> {
    async fn ship(&self, uri: &str, database: &str, jetstream: &erp4us_messaging::JetStream) {
        use crate::{
            dispatch::Organization as DispatchScope,
            receipt::mongo::dispatch::{DISPATCHES, Outcome},
        };

        self.store.initialize_dispatch_proof().await.unwrap();
        let scope = DispatchScope {
            tenant: self.sales.scope.tenant,
            organization: self.sales.scope.organization,
        };
        let sample: Value = serde_json::from_str(include_str!(
            "../../../../../../contracts/examples/nats/inventory-dispatch-ship-complete-v1.json"
        ))
        .unwrap();
        let subject = sample["subject"].as_str().unwrap();
        let wire = &sample["envelope"];
        let full = serde_json::to_vec(wire).unwrap();
        let mut headers = HeaderMap::new();
        for (key, value) in sample["headers"].as_object().unwrap() {
            headers.insert(key.as_str(), value.as_str().unwrap());
        }
        let reservations = self.store.majority_read("reservations");
        let balances = self.store.majority_read("balances");
        let ledger = self.store.majority_read(LEDGER);
        let line = sales_key(self.sales);
        let stock = self.warehouse.stock_key(MODULE, Some("A"));
        let assert_quantities = async |quantity| {
            let reservation = reservations
                .find_one(doc! {"_id": &line})
                .await
                .unwrap()
                .unwrap();
            let balance = balances
                .find_one(doc! {"_id": &stock})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reservation.get_i32("reserved"), Ok(quantity));
            assert_eq!(reservation.get_i32("outstanding"), Ok(0));
            assert_eq!(balance.get_i32("onHand"), Ok(quantity));
            assert_eq!(balance.get_i32("available"), Ok(0));
        };
        let mut partial = wire.clone();
        partial["payload"]["pieces"] = json!("6");
        let partial = serde_json::to_vec(&partial).unwrap();
        let mut foreign_confirmation = wire.clone();
        foreign_confirmation["payload"]["confirmationEventId"] = json!(Uuid::new_v4());
        let foreign_confirmation = serde_json::to_vec(&foreign_confirmation).unwrap();
        let wrong_organization = DispatchScope {
            organization: Uuid::new_v4(),
            ..scope
        };
        assert_eq!(
            self.store
                .post_dispatch_delivery(wrong_organization, subject, &headers, &full, NewOrReplay)
                .await,
            Err(Failure::Rejected(Reject::InvalidSource))
        );
        for denied in [&partial, &foreign_confirmation] {
            assert_eq!(
                self.store
                    .post_dispatch_delivery(scope, subject, &headers, denied, NewOrReplay)
                    .await,
                Err(Failure::Rejected(Reject::PlanIneligible))
            );
        }
        assert_eq!(
            self.store
                .post_dispatch_delivery(scope, subject, &headers, &full, ReplayOnly)
                .await,
            Err(Failure::Rejected(Reject::NotFound))
        );
        assert_quantities(10).await;
        let postings = self.store.majority_read(DISPATCHES);
        assert_eq!(postings.count_documents(doc! {}).await.unwrap(), 0);
        assert_eq!(
            ledger
                .count_documents(doc! {"_id.kind": "dispatch-posting"})
                .await
                .unwrap(),
            0
        );

        let conflict = doc! {"stock": &stock, "kind": "dispatch-posting",
        "dispatchId": wire["payload"]["dispatchId"].as_str().unwrap()};
        ledger
            .insert_one(doc! {"_id": &conflict, "testConflict": true})
            .await
            .unwrap();
        assert_eq!(
            self.store
                .post_dispatch_delivery(scope, subject, &headers, &full, NewOrReplay)
                .await,
            Err(Failure::Unavailable)
        );
        assert_quantities(10).await;
        assert_eq!(postings.count_documents(doc! {}).await.unwrap(), 0);
        assert_eq!(
            ledger
                .delete_one(doc! {"_id": conflict, "testConflict": true})
                .await
                .unwrap()
                .deleted_count,
            1
        );

        let (first, second) = tokio::join!(
            self.store
                .post_dispatch_delivery(scope, subject, &headers, &full, NewOrReplay),
            self.store
                .post_dispatch_delivery(scope, subject, &headers, &full, NewOrReplay),
        );
        let saved = match (first.unwrap(), second.unwrap()) {
            (Outcome::Posted(first), Outcome::Replay(second))
            | (Outcome::Replay(second), Outcome::Posted(first)) => {
                assert_eq!(first, second);
                first
            }
            outcomes => panic!("one physical movement and its replay: {outcomes:?}"),
        };
        assert_quantities(0).await;
        let fact: Value = serde_json::from_str(
            saved
                .get_document("outbox")
                .unwrap()
                .get_str("envelope")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(fact["causationId"], wire["messageId"]);
        assert_eq!(fact["payload"]["pieces"], "10");
        assert_eq!(fact["payload"]["dispatchId"], wire["payload"]["dispatchId"]);
        assert_eq!(
            postings
                .count_documents(doc! {"outbox.pending": true})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            ledger
                .count_documents(doc! {"_id.kind": "dispatch-posting", "quantity": -10})
                .await
                .unwrap(),
            1
        );
        headers.insert(
            "Nats-Msg-Id",
            format!("replay-1-{}", wire["messageId"].as_str().unwrap()),
        );
        let client = Client::with_uri_str(uri).await.unwrap();
        let reopened = Store::open(&test_database(&client, database))
            .await
            .unwrap();
        assert_eq!(
            reopened
                .post_dispatch_delivery(scope, subject, &headers, &full, ReplayOnly)
                .await,
            Ok(Outcome::Replay(saved.clone()))
        );
        assert_eq!(
            reopened
                .post_dispatch_delivery(scope, subject, &headers, &partial, NewOrReplay)
                .await,
            Err(Failure::Rejected(Reject::IntentChanged))
        );
        assert_quantities(0).await;
        super::receive::tests::dispatch_replay(
            &reopened,
            self.sales.scope,
            jetstream,
            &full,
            &partial,
        )
        .await;
        assert_quantities(0).await;
        self.prove_dispatch_delivery(&reopened, jetstream, &saved)
            .await;
    }

    async fn prove_dispatch_delivery(
        &self,
        reopened: &Store,
        jetstream: &erp4us_messaging::JetStream,
        saved: &Document,
    ) {
        use crate::dispatch::fact::StockPosted;
        use crate::receipt::mongo::dispatch::{
            DISPATCHES,
            outbox::{Failure, Published},
        };
        use erp4us_messaging::{Contract, Delivery};

        let allowed = self.sales.scope;
        let foreign = Organization {
            organization: Uuid::new_v4(),
            ..allowed
        };
        assert_eq!(
            self.store.publish_dispatch_result(foreign, jetstream).await,
            Ok(None)
        );
        let postings = self.store.majority_read(DISPATCHES);
        let selector = doc! {"_id": sales_key(self.sales)};
        let body = saved
            .get_document("outbox")
            .unwrap()
            .get_str("envelope")
            .unwrap();
        postings
            .update_one(selector.clone(), doc! {"$set": {"outbox.envelope": "{}"}})
            .await
            .unwrap();
        assert_eq!(
            self.store.publish_dispatch_result(allowed, jetstream).await,
            Err(Failure::InvalidPosting)
        );
        postings
            .update_one(selector.clone(), doc! {"$set": {"outbox.envelope": body}})
            .await
            .unwrap();
        let pending = self
            .store
            .next_dispatch_result(allowed)
            .await
            .unwrap()
            .unwrap();
        // Simulate the process ending after publish, before it could mark delivery.
        let first = jetstream.publish(&pending.event).await.unwrap();
        assert_eq!(
            postings.find_one(selector.clone()).await.unwrap().as_ref(),
            Some(saved)
        );
        assert_eq!(
            reopened.publish_dispatch_result(allowed, jetstream).await,
            Ok(Some(Published {
                sequence: first.sequence,
                duplicate: true,
                marked: true
            }))
        );
        let Delivery::JetStream(name) = StockPosted::DELIVERY else {
            panic!("Inventory dispatch results are durable")
        };
        let stream = jetstream.operations().get_stream(name).await.unwrap();
        let wire = stream.get_raw_message(first.sequence).await.unwrap();
        assert_eq!(wire.payload.as_ref(), body.as_bytes());
        let mut expected = saved.clone();
        let outbox = expected.get_document_mut("outbox").unwrap();
        outbox.insert("pending", false);
        let actual = postings.find_one(selector).await.unwrap().unwrap();
        outbox.insert(
            "publishedAt",
            *actual
                .get_document("outbox")
                .unwrap()
                .get_datetime("publishedAt")
                .unwrap(),
        );
        assert_eq!(actual, expected);
        assert_eq!(
            reopened.publish_dispatch_result(allowed, jetstream).await,
            Ok(None)
        );
    }
}
