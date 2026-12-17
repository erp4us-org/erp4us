use super::*;
use crate::{consumer::SalesEvent, shipment};

fn release(article: u128, id: u128, label: &str) -> ArticleVersion {
    ArticleVersion {
        article_id: Uuid::from_u128(article),
        version_id: Uuid::from_u128(id),
        label: label.into(),
    }
}

#[test]
fn substitution_is_directed_and_never_crosses_articles_or_majors() {
    let offered = release(1, 2, "v1.2");
    let fits = |stock| ArticleVersion::satisfies(Some(&stock), Some(&offered));
    assert!(fits(offered.clone()));
    assert!(fits(release(1, 3, "v1.10")));
    assert!(!fits(release(1, 3, "v1.1")));
    assert!(!fits(release(1, 3, "v2.0")));
    assert!(!fits(release(4, 3, "v1.3")));
    assert!(!fits(release(1, 3, "v1.2")));
    assert!(!ArticleVersion::satisfies(None, Some(&offered)));
}

#[tokio::test]
#[ignore = "requires a disposable MongoDB replica set"]
async fn ship_the_received_release_against_an_older_offer() {
    let db =
        mongodb::Client::with_uri_str(std::env::var("INVENTORY_RECEIPT_TEST_MONGO_URI").unwrap())
            .await
            .unwrap()
            .default_database()
            .unwrap();
    let wh = preview::Warehouse {
        tenant: Uuid::new_v4(),
        organization: Uuid::new_v4(),
        id: Uuid::new_v4(),
    };
    let scope = erp4us_identity::Scope {
        tenant: wh.tenant,
        organization: wh.organization,
        actor: Uuid::new_v4(),
    };
    let event = SalesEvent::Confirmed(
        serde_json::from_str(include_str!(
            "../../../../contracts/examples/nats/sales-order-confirmed-v2.1.json"
        ))
        .unwrap(),
    );
    let order = event.fact().unwrap();
    let line = &order.lines[0];
    let offered = line.article_version.as_ref().unwrap();
    let delivered = release(offered.article_id.as_u128(), 10, "v1.3");
    let mut other = order.clone();
    other.message_id = Uuid::new_v4();
    other.order_id = Uuid::new_v4();
    other.delivery_date = Some("2027-01-01".into());
    other.lines[0].article_version = Some(release(offered.article_id.as_u128(), 11, "v2.0"));
    sales_order::apply(&db, wh, &other).await.unwrap();
    sales_order::apply(&db, wh, &order).await.unwrap();
    let purchase_order_id = Uuid::new_v4();
    let line_id = Uuid::new_v4();
    let purchase = PurchaseFact::Issued {
        amended: false,
        purchase_order_id,
        revision: 2,
        number: "PO-00000001".into(),
        expected_date: "2027-01-01".into(),
        sales_order_id: None,
        lines: vec![OrderedLine {
            line_id,
            sku: line.sku.clone(),
            product_revision: None,
            article_version: Some(delivered.clone()),
            ordered: 3,
        }],
    };
    apply(&db, wh, Uuid::new_v4(), &purchase).await.unwrap();
    let receipt = Command {
        scope,
        purchase_order_id,
        receipt_id: Uuid::new_v4(),
        actor_name: None,
        verified: Default::default(),
        lines: vec![ReceivedQuantity {
            line_id,
            version_id: None,
            quantity: 3,
        }],
    };
    let (received, created) = receive(&db, &receipt).await.unwrap();
    assert!(created);
    let received = serde_json::to_value(received).unwrap();
    assert_eq!(received["allocations"].as_array().unwrap().len(), 1);
    assert_eq!(
        received["allocations"][0]["sales_order_id"],
        order.order_id.to_string()
    );
    shipment::indexes(&db).await.unwrap();
    let ship = shipment::Command {
        scope,
        order_id: order.order_id,
        shipment_id: Uuid::new_v4(),
        actor_name: None,
        serial_numbered: [line.sku.clone()].into(),
        lines: vec![shipment::ShippedQuantity {
            line_id: line.line_id,
            quantity: 1,
            serial_numbers: vec!["SN-1".into()],
            version_ids: vec![],
            components: vec![],
        }],
    };
    let (view, created) = shipment::ship(&db, &ship).await.unwrap();
    assert!(created);
    let (replay, created) = shipment::ship(&db, &ship).await.unwrap();
    assert!(!created);
    assert_eq!(replay, view);
    let view = serde_json::to_value(view).unwrap();
    let pick = &view["lines"][0]["versions"][0];
    assert_eq!(
        pick["article_version"]["version_id"],
        delivered.version_id.to_string()
    );
    assert_eq!(pick["quantity"]["value"], "1");
    use shipment::instances::{search, spec};
    let tool = spec();
    let delivered_to = |scope| search(&db, scope, &tool, serde_json::Map::new());
    let records = delivered_to(scope).await.unwrap();
    assert_eq!(records.total, 1);
    assert_eq!(
        records.rows[0]["version_id"],
        delivered.version_id.to_string()
    );
    assert_eq!(records.rows[0]["shipped_at"], view["shipped_at"]);
    assert_eq!(
        records.rows[0]["customer_id"],
        order.customer_id.unwrap().to_string()
    );
    let foreign = erp4us_identity::Scope {
        organization: Uuid::new_v4(),
        ..scope
    };
    assert_eq!(delivered_to(foreign).await.unwrap().total, 0);
    let balance = db
        .collection::<Document>("balances")
        .find_one(doc! {"_id": wh.stock_key(&line.sku, None)})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(balance.get_i32("onHand"), Ok(2));
    assert_eq!(balance.get_i32("available"), Ok(1));

    // Older stock arrives after the newer minor. A later order takes the older
    // release first, and cancellation gives both releases to the next order.
    let mut second = receipt;
    second.purchase_order_id = Uuid::new_v4();
    second.receipt_id = Uuid::new_v4();
    second.lines[0].quantity = 1;
    let mut purchase = purchase;
    if let PurchaseFact::Issued {
        purchase_order_id,
        lines,
        ..
    } = &mut purchase
    {
        *purchase_order_id = second.purchase_order_id;
        lines[0].ordered = 1;
    }
    apply(&db, wh, Uuid::new_v4(), &purchase).await.unwrap();
    second.lines[0].version_id = Some(offered.version_id);
    assert!(receive(&db, &second).await.is_err());
    second.verified.insert(offered.version_id, offered.clone());
    let (a, b) = tokio::try_join!(receive(&db, &second), receive(&db, &second)).unwrap();
    assert_ne!(a.1, b.1);
    assert_eq!(a.0, b.0);
    second.verified.clear();
    assert!(!receive(&db, &second).await.unwrap().1);
    second.lines[0].version_id = None;
    assert!(receive(&db, &second).await.is_err());
    let next = || {
        let mut next = order.clone();
        next.order_id = Uuid::new_v4();
        next.message_id = Uuid::new_v4();
        next
    };
    let mut cancelled = next();
    let waiting = next();
    sales_order::apply(&db, wh, &cancelled).await.unwrap();
    sales_order::apply(&db, wh, &waiting).await.unwrap();
    cancelled.intent = crate::consumer::Intent::Cancelled;
    cancelled.message_id = Uuid::new_v4();
    cancelled.revision += 1;
    sales_order::apply(&db, wh, &cancelled).await.unwrap();
    use crate::stock_correction::{self as count, Rejected as CountError};
    for id in [None, Some(Uuid::new_v4())] {
        let err = count::preview(&db, wh, &line.sku, None, id, 0)
            .await
            .unwrap_err();
        assert_eq!(
            err.get_custom::<CountError>(),
            Some(&CountError::VersionRequired)
        );
    }
    let mut correction = count::Command {
        actor: scope.actor,
        warehouse: wh,
        correction_id: Uuid::new_v4(),
        request: count::Request {
            sku: line.sku.clone(),
            product_revision: None,
            version_id: Some(offered.version_id),
            counted: 0,
            expected: Some(1),
            reason: "Missing piece".into(),
        },
    };
    let (booked, created) = count::correct(&db, &correction).await.unwrap();
    assert!(created);
    assert_eq!(booked.outcome.changes[0].sales_order_id, waiting.order_id);
    assert_eq!(booked.outcome.changes[0].quantity, -1);
    assert!(!count::correct(&db, &correction).await.unwrap().1);
    let (preview, _) = count::preview(&db, wh, &line.sku, None, Some(delivered.version_id), 2)
        .await
        .unwrap();
    assert_eq!(preview.difference(), 0);
    correction.correction_id = Uuid::new_v4();
    correction.request.expected = Some(0);
    correction.request.counted = 1;
    correction.request.reason = "Piece found".into();
    let (booked, _) = count::correct(&db, &correction).await.unwrap();
    assert_eq!(booked.outcome.changes[0].quantity, 1);
    let mut ship = ship;
    ship.order_id = waiting.order_id;
    ship.shipment_id = Uuid::new_v4();
    ship.lines[0].quantity = 2;
    ship.lines[0].serial_numbers = vec!["SN-2".into(), "SN-3".into()];
    assert!(shipment::ship(&db, &ship).await.is_err());
    ship.lines[0].version_ids = vec![delivered.version_id.to_string(); 2];
    assert!(shipment::ship(&db, &ship).await.is_err());
    ship.lines[0].version_ids[1] = offered.version_id.to_string();
    ship.lines[0].serial_numbers[1] = "SN-1".into();
    assert!(shipment::ship(&db, &ship).await.is_err());
    assert_eq!(delivered_to(scope).await.unwrap(), records);
    ship.lines[0].serial_numbers[1] = "SN-3".into();
    let view = serde_json::to_value(shipment::ship(&db, &ship).await.unwrap().0).unwrap();
    ship.lines[0].version_ids.reverse();
    assert!(shipment::ship(&db, &ship).await.is_err());
    for (serial, version) in [("SN-2", &delivered), ("SN-3", offered)] {
        let args = tool
            .arguments(
                &serde_json::json!({"serial_number":serial, "customer_id":order.customer_id}),
            )
            .unwrap();
        let table = search(&db, scope, &tool, args).await.unwrap();
        assert_eq!(table.total, 1);
        assert_eq!(table.rows[0]["version_id"], version.version_id.to_string());
    }
    let picks = view["lines"][0]["versions"].as_array().unwrap();
    assert_eq!(picks.len(), 2);
    assert_eq!(picks[0]["article_version"]["label"], "v1.2");
    assert_eq!(picks[1]["article_version"]["label"], "v1.3");
    assert!(picks.iter().all(|pick| pick["quantity"]["value"] == "1"));
    let row = db
        .collection::<Document>("balances")
        .find_one(doc! {"_id": wh.stock_key(&line.sku, None)})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stock::Pool::read(&row).unwrap().totals(), (Some(1), 0));
}
