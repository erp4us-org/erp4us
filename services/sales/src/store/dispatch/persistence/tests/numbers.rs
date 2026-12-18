use super::{fixture, fixture_options, scope};
use crate::store::{
    Confirm, ConfirmOrder, Insert, SavedOrder, Store,
    directory::{Entry, Filter},
    scoped,
};
use erp4us_identity::Scope;
use mongodb::{Client, bson::doc};
use uuid::Uuid;

async fn draft(orders: &Store, scope: Scope) -> Uuid {
    let (mut order, _, _) = fixture();
    let id = Uuid::new_v4();
    order.draft.id = id;
    order.input.as_mut().unwrap().id = id;
    let order = SavedOrder::new(scope, order.input.unwrap(), order.draft);
    assert!(matches!(
        orders.insert(&order).await.unwrap(),
        Insert::Created
    ));
    id
}

fn command(command_id: Uuid) -> ConfirmOrder {
    ConfirmOrder {
        command_id,
        expected_revision: 1,
        letterhead_revision: Some(4),
    }
}

async fn confirm(orders: &Store, scope: Scope, id: Uuid, key: Uuid) -> Box<Entry> {
    let Confirm::Saved(entry) = orders.confirm(scope, id, command(key), None).await.unwrap() else {
        panic!("expected successful confirmation or exact replay");
    };
    entry
}

async fn lookup(orders: &Store, scope: Scope, number: &str) -> Vec<Uuid> {
    orders
        .directory(scope, Some(Filter::Number(number.into())), None, 25)
        .await
        .unwrap()
        .0
        .into_iter()
        .map(|entry| entry.order.id())
        .collect()
}

#[tokio::test]
#[ignore = "requires SALES_DISPATCH_TEST_MONGO_URI for a fresh database on a dedicated loopback replica set"]
async fn concurrent_invoice_commands_bill_a_delivery_once() {
    use crate::{
        domain::{
            invoice::{Issue, Rate},
            shipment_fixture,
        },
        store::invoice::ResultOfIssue,
    };
    let uri = std::env::var("SALES_DISPATCH_TEST_MONGO_URI").unwrap();
    let db = Client::with_options(fixture_options(&uri).await.unwrap())
        .unwrap()
        .default_database()
        .unwrap();
    assert!(db.list_collection_names().await.unwrap().is_empty());
    let orders = Store::open(db.clone()).await.unwrap();
    let caller = scope(fixture().1);
    let id = draft(&orders, caller).await;
    confirm(&orders, caller, id, Uuid::new_v4()).await;
    let order = orders.get(caller, id).await.unwrap().unwrap().current();
    let line_id = order.offer().lines()[0].id;
    let note = shipment_fixture(100, "DN-00000001", &[(line_id, "10", "10")]);
    orders.record_shipment(caller, id, &note).await.unwrap();
    let first = Issue {
        command_id: Uuid::new_v4(),
        expected_revision: order.revision(),
        shipment_ids: vec![note.shipment_id],
        payment_days: None,
        vat_rates: vec![Rate {
            line_id,
            percent: "19".parse().unwrap(),
        }],
    };
    let other = Issue {
        command_id: Uuid::new_v4(),
        ..first.clone()
    };
    let rates = Default::default();
    let (a, b) = tokio::join!(
        orders.issue((caller, None), id, &first, None, &rates),
        orders.issue((caller, None), id, &other, None, &rates)
    );
    let winner = match (a.unwrap(), b.unwrap()) {
        (ResultOfIssue::Created(_), ResultOfIssue::Conflict) => first,
        (ResultOfIssue::Conflict, ResultOfIssue::Created(_)) => other,
        _ => panic!("expected exactly one invoice"),
    };
    let ResultOfIssue::Replay(saved) = orders
        .issue((caller, None), id, &winner, Some(3), &Default::default())
        .await
        .unwrap()
    else {
        panic!("same command must return its original snapshot");
    };
    assert_eq!(saved.invoice_number, "INV-00000001");
    assert_eq!(saved.letterhead_revision, None);
    assert!(saved.final_invoice);
    assert!(
        orders
            .invoice(
                Scope {
                    organization: Uuid::new_v4(),
                    ..caller
                },
                winner.command_id
            )
            .await
            .unwrap()
            .is_none()
    );
    use crate::{domain::payment::RecordPayment, store::invoice::PaymentResult};
    let today = time::OffsetDateTime::now_utc().date();
    assert_eq!(orders.outstanding(caller, today, false).await.unwrap().1, 1);
    assert_eq!(orders.outstanding(caller, today, true).await.unwrap().1, 0);
    assert_eq!(
        orders.monthly_revenue(caller, today).await.unwrap(),
        saved.net
    );
    let pay = RecordPayment {
        command_id: Uuid::new_v4(),
        amount: saved.total,
        payment_date: today.to_string(),
        reference: "Synthetic receipt".into(),
    };
    let again = RecordPayment {
        command_id: Uuid::new_v4(),
        ..pay.clone()
    };
    let (a, b) = tokio::join!(
        orders.record_payment((caller, None), saved.id, pay),
        orders.record_payment((caller, None), saved.id, again)
    );
    let receipt = match (a.unwrap(), b.unwrap()) {
        (PaymentResult::Saved(p), PaymentResult::Conflict)
        | (PaymentResult::Conflict, PaymentResult::Saved(p)) => p,
        _ => panic!("a second payment cannot exceed the balance"),
    };
    assert!(matches!(
        orders
            .record_payment((caller, None), saved.id, receipt.payment)
            .await
            .unwrap(),
        PaymentResult::Saved(_)
    ));
    assert!(
        orders
            .items(
                caller,
                None,
                10,
                today,
                crate::store::invoice::Balances {
                    unpaid: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .0
            .is_empty()
    );
    assert_eq!(
        orders
            .invoice(caller, saved.id)
            .await
            .unwrap()
            .unwrap()
            .payments
            .len(),
        1
    );
    use crate::delivery::BillingEvent;
    assert_eq!(
        orders.monthly_revenue(caller, today).await.unwrap(),
        saved.net
    );
    assert_eq!(
        orders
            .monthly_revenue(caller, today + time::Duration::days(40))
            .await
            .unwrap()
            .minor_units(),
        0
    );
    let issue = orders.pending_billing().await.unwrap().unwrap();
    let BillingEvent::Issued(event) = &issue.event else {
        panic!("expected issuance before payment")
    };
    assert_eq!(event.payload.invoice_id, saved.id);
    let retry = orders.pending_billing().await.unwrap().unwrap();
    assert!(
        matches!(retry.event, BillingEvent::Issued(ref e) if e.message_id == event.message_id && e.timestamp == event.timestamp)
    );
    orders.mark_billing_sent(&issue).await.unwrap();
    let payment = orders.pending_billing().await.unwrap().unwrap();
    assert!(
        matches!(payment.event, BillingEvent::Recorded(ref e) if e.payload.invoice_id == saved.id)
    );
    orders.mark_billing_sent(&payment).await.unwrap();
    assert!(orders.pending_billing().await.unwrap().is_none());
    db.drop().await.unwrap();
}

#[tokio::test]
#[ignore = "requires SALES_DISPATCH_TEST_MONGO_URI for a fresh database on a dedicated loopback replica set"]
async fn mongo_allocates_scoped_order_numbers_atomically() {
    let uri = std::env::var("SALES_DISPATCH_TEST_MONGO_URI").expect("dedicated test Mongo URI");
    let db = Client::with_options(
        fixture_options(&uri)
            .await
            .expect("isolated fixture settings"),
    )
    .unwrap()
    .default_database()
    .unwrap();
    assert!(db.list_collection_names().await.unwrap().is_empty());

    // Load the historical storage shape before building the new indexes.
    let (legacy, request, _) = fixture();
    let legacy_scope = Scope {
        actor: legacy.created_by.parse().unwrap(),
        ..scope(request)
    };
    let legacy_id = legacy.draft.id;
    let legacy_key = legacy.confirmation.as_ref().unwrap().command_id;
    db.collection("orders").insert_one(legacy).await.unwrap();
    let orders = Store::open(db.clone()).await.unwrap();
    let legacy_result = confirm(&orders, legacy_scope, legacy_id, legacy_key).await;
    assert_eq!(legacy_result.order_number, None);
    let (legacy_page, _) = orders
        .directory(legacy_scope, Some(Filter::OrderId(legacy_id)), None, 25)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(legacy_page).unwrap(),
        serde_json::json!([legacy_result])
    );
    assert!(
        db.list_collection_names()
            .await
            .unwrap()
            .iter()
            .all(|name| name != "order_sequences")
    );

    let first = draft(&orders, legacy_scope).await;
    let second = draft(&orders, legacy_scope).await;
    let first_key = Uuid::new_v4();
    let (one, replay, two) = tokio::join!(
        confirm(&orders, legacy_scope, first, first_key),
        confirm(&orders, legacy_scope, first, first_key),
        confirm(&orders, legacy_scope, second, Uuid::new_v4()),
    );
    let first_number = one.order_number.as_deref().unwrap();
    let second_number = two.order_number.as_deref().unwrap();
    assert_eq!(one.order_number, replay.order_number);
    assert_eq!(
        serde_json::to_value(&one).unwrap(),
        serde_json::to_value(&replay).unwrap(),
    );
    let mut numbers = [first_number, second_number];
    numbers.sort_unstable();
    assert_eq!(numbers, ["SO-00000001", "SO-00000002"]);

    // The confirmation records the letterhead revision; the first kept copy of it wins.
    let saved = orders.get(legacy_scope, first).await.unwrap().unwrap();
    assert_eq!(saved.letterhead_revision(), Some(4));
    let mut letterhead = crate::domain::letterhead_fixture();
    letterhead.revision = 4;
    orders
        .keep_letterhead(legacy_scope, letterhead.clone())
        .await
        .unwrap();
    let mut renamed = letterhead.clone();
    renamed.legal_name = "Renamed GmbH".into();
    orders.keep_letterhead(legacy_scope, renamed).await.unwrap();
    let printed = orders
        .printed_letterhead(legacy_scope, Some(4))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(printed.legal_name, letterhead.legal_name);
    assert_eq!(printed.logo, letterhead.logo);
    assert!(orders.has_letterhead(legacy_scope, 4).await.unwrap());
    assert!(
        orders
            .printed_letterhead(legacy_scope, Some(5))
            .await
            .is_err()
    );
    assert!(
        orders
            .printed_letterhead(legacy_scope, None)
            .await
            .unwrap()
            .is_none()
    );

    // The same number can exist in two organizations and in two tenants.
    for foreign in [
        Scope {
            organization: Uuid::new_v4(),
            ..legacy_scope
        },
        Scope {
            tenant: Uuid::new_v4(),
            ..legacy_scope
        },
    ] {
        assert!(lookup(&orders, foreign, "SO-00000001").await.is_empty());
        let id = draft(&orders, foreign).await;
        let entry = confirm(&orders, foreign, id, Uuid::new_v4()).await;
        assert_eq!(entry.order_number.as_deref(), Some("SO-00000001"));
        assert_eq!(lookup(&orders, foreign, "SO-00000001").await, [id]);
        assert!(lookup(&orders, foreign, "SO-00000002").await.is_empty());
    }

    // Inject an inconsistent counter in this disposable database. The unique
    // index must reject the collision and abort the counter and outbox writes.
    let collision = draft(&orders, legacy_scope).await;
    let collision_key = Uuid::new_v4();
    let counter = doc! { "_id": scoped(legacy_scope) };
    orders
        .sequences
        .update_one(counter.clone(), doc! {"$set": {"last": 0_i64}})
        .await
        .unwrap();
    let Err(error) = orders
        .confirm(legacy_scope, collision, command(collision_key), None)
        .await
    else {
        panic!("duplicate order number must abort the confirmation");
    };
    assert!(
        matches!(&*error.kind, mongodb::error::ErrorKind::Command(error) if error.code == 11000)
    );
    assert!(
        orders
            .get(legacy_scope, collision)
            .await
            .unwrap()
            .unwrap()
            .confirmation
            .is_none()
    );
    assert_eq!(
        orders
            .sequences
            .find_one(counter.clone())
            .await
            .unwrap()
            .unwrap()
            .last,
        0
    );
    orders
        .sequences
        .update_one(counter, doc! {"$set": {"last": 2_i64}})
        .await
        .unwrap();

    let reopened = Store::open(db).await.unwrap();
    assert_eq!(lookup(&reopened, legacy_scope, first_number).await, [first]);
    let replay = confirm(&reopened, legacy_scope, first, first_key).await;
    assert_eq!(replay.order_number, one.order_number);
    let next = confirm(&reopened, legacy_scope, collision, collision_key).await;
    assert_eq!(next.order_number.as_deref(), Some("SO-00000003"));
}
