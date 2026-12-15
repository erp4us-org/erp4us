use super::*;
use crate::receipt::mongo::{
    dispatch::{DISPATCHES, outbox::Published},
    receive::{Intake, Poll, Receiver, tests::Access},
};
use std::{fs::File, io::Read};

#[tokio::test]
#[ignore = "requires both owners' disposable dispatch harness and authenticated loopback broker"]
async fn posts_joined_novamotion_dispatch() {
    let (_, db, drop_database) = receipt_fixture().await;
    assert!(!drop_database, "the shared fixture owns cleanup");
    assert!(db.list_collection_names().await.unwrap().is_empty());
    let path = std::env::var_os("ERP4US_JOINED_DISPATCH_CONFIRMATION_FILE")
        .expect("Sales fixture confirmation path");
    let mut bytes = Vec::new();
    const WIRE_LIMIT: u64 = 7 * 1024;
    File::open(path)
        .unwrap()
        .take(WIRE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!((bytes.len() as u64) <= WIRE_LIMIT);
    // Sales confirms orders with `order.confirmed.v2`.
    let sale: Envelope<crate::consumer::OrderConfirmed> = serde_json::from_slice(&bytes).unwrap();
    sale.validate().unwrap();
    assert_eq!(sale.source_service, "erp4us.sales");
    let scope = (sale.tenant_id.unwrap(), sale.organization_id.unwrap());
    assert_eq!(scope.0.to_string(), "ddcae139-c1e8-47d2-8b48-349cb6f30ce5");
    assert_eq!(scope.1.to_string(), "3e793fb5-75a7-45f6-8f66-45a58fcec674");
    let fact = crate::consumer::SalesEvent::Confirmed(sale).fact().unwrap();
    let access = Access::from_environment();
    run_scenario(&db, scope, fact, Finish::Joined(&access)).await;
}

pub(super) async fn dispatch(scenario: &Scenario<'_>, access: &Access) {
    let store = scenario.store;
    store.initialize_dispatch_proof().await.unwrap();
    let postings = store.majority_read(DISPATCHES);
    let line = doc! {"_id": sales_key(scenario.sales)};
    assert!(postings.find_one(line.clone()).await.unwrap().is_none());

    let scope = scenario.sales.scope;
    let worker = access.connect("inventory_dispatch").await;
    let mut receiver = Receiver::open(store, scope, Intake::Dispatch, &worker)
        .await
        .unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Posted));
    let recorded = postings.find_one(line.clone()).await.unwrap().unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Replayed));
    assert_eq!(
        postings.find_one(line.clone()).await.unwrap().as_ref(),
        Some(&recorded)
    );
    let reservation = store
        .majority_read("reservations")
        .find_one(line.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reservation.get_i32("reserved"), Ok(0));
    assert_eq!(reservation.get_i32("outstanding"), Ok(0));
    let stock = scenario.warehouse.stock_key(MODULE, Some("A"));
    let balance = store
        .majority_read("balances")
        .find_one(doc! {"_id": &stock})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(balance.get_i32("onHand"), Ok(0));
    assert_eq!(balance.get_i32("available"), Ok(0));
    let ledger = store.majority_read(LEDGER);
    assert_eq!(
        ledger
            .count_documents(
                doc! {"_id.stock": &stock, "_id.kind": "dispatch-posting", "quantity": -10}
            )
            .await
            .unwrap(),
        1
    );
    let outbox = recorded.get_document("outbox").unwrap();
    assert_eq!(outbox.get_bool("pending"), Ok(true));
    assert_eq!(
        recorded.get_str("postingId"),
        reservation.get_str("dispatchPostingId")
    );

    let publisher = access.connect("inventory_dispatch_relay").await;
    let Some(Published {
        duplicate: false,
        marked: true,
        ..
    }) = store
        .publish_dispatch_result(scope, &publisher)
        .await
        .unwrap()
    else {
        panic!("expected the first committed dispatch result to publish");
    };
    let acknowledged = postings.find_one(line).await.unwrap().unwrap();
    let acknowledged = acknowledged.get_document("outbox").unwrap();
    assert_eq!(acknowledged.get_str("envelope"), outbox.get_str("envelope"));
    assert_eq!(acknowledged.get_bool("pending"), Ok(false));
    assert_eq!(
        store.publish_dispatch_result(scope, &publisher).await,
        Ok(None)
    );
}
