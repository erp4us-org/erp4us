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
        lines: vec![ReceivedQuantity {
            line_id,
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
    let ship = shipment::Command {
        scope,
        order_id: order.order_id,
        shipment_id: Uuid::new_v4(),
        actor_name: None,
        serial_numbered: Default::default(),
        lines: vec![shipment::ShippedQuantity {
            line_id: line.line_id,
            quantity: 1,
            serial_numbers: vec![],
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
    let balance = db
        .collection::<Document>("balances")
        .find_one(doc! {"_id": wh.stock_key(&line.sku, None)})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(balance.get_i32("onHand"), Ok(2));
    assert_eq!(balance.get_i32("available"), Ok(1));
}
