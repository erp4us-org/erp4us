use super::*;
use crate::{
    delivery::OrderConfirmed,
    store::{
        Store,
        dispatch::{
            LineKey,
            persistence::{
                scope,
                tests::joined::{BrokerAccess, ORGANIZATION, TENANT, confirmation_path, database},
            },
        },
    },
};
use std::{fs::File, io::Read};

#[tokio::test]
#[ignore = "requires the joined Sales dispatch and its real Inventory posting on the stock broker"]
async fn records_inventory_posting_from_the_scoped_durable() {
    let access = BrokerAccess::load(&["sales_dispatch"]);
    let mut body = Vec::new();
    const WIRE_LIMIT: u64 = 7 * 1024;
    File::open(confirmation_path())
        .expect("saved Sales confirmation artifact")
        .take(WIRE_LIMIT + 1)
        .read_to_end(&mut body)
        .expect("read saved Sales confirmation");
    assert!(body.len() as u64 <= WIRE_LIMIT);
    access.assert_token_free(&body);
    // Sales confirms orders with `order.confirmed.v2`.
    let confirmation: Envelope<OrderConfirmed> = serde_json::from_slice(&body).unwrap();
    confirmation.validate().unwrap();
    assert_eq!(confirmation.tenant_id, Some(TENANT));
    assert_eq!(confirmation.organization_id, Some(ORGANIZATION));
    let line = LineKey {
        tenant_id: TENANT,
        organization_id: ORGANIZATION,
        order_id: confirmation.payload.0.order_id,
        line_id: confirmation.payload.0.lines[0].line_id,
    };

    let orders = Store::open(database().await).await.unwrap();
    let store = DispatchStore::open(&orders).await.unwrap();
    let pending = store.by_line(line).await.unwrap().unwrap();
    let persisted = orders
        .get(scope(pending.dispatch.intent.request), line.order_id)
        .await
        .unwrap()
        .unwrap()
        .confirmation
        .unwrap();
    access.assert_token_free(persisted.envelope_json.as_bytes());
    assert_eq!(persisted.envelope_json.as_bytes(), body);
    assert_eq!(
        pending.dispatch.intent.confirmation_event_id,
        persisted.message_id
    );
    assert!(!pending.command_pending);
    assert!(pending.posting().is_none());
    access.assert_token_free(&pending.command_body);

    let broker = access.connect("sales_dispatch").await;
    let allowed = PostingScope {
        tenant: TENANT,
        organization: ORGANIZATION,
    };
    let mut receiver = Receiver::open(&store, allowed, &broker).await.unwrap();
    assert_eq!(receiver.poll().await, Ok(Poll::Shipped));
    let shipped = store.by_line(line).await.unwrap().unwrap();
    access.assert_token_free(&shipped.command_body);
    assert_eq!(shipped.dispatch, pending.dispatch);
    assert_eq!(shipped.command_body, pending.command_body);
    assert_eq!(shipped.command_pending, pending.command_pending);
    let shipment = shipped
        .shipped
        .expect("committed Inventory posting in Sales");
    access.assert_token_free(&shipment.body);
}
