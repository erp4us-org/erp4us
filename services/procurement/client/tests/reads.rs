use erp4us_procurement::{
    Client, Delivery, DirectoryBrowse, DirectoryOptions, Error, IssuedState, OwnerError,
    PURCHASE_READ_MAX_BYTES, PurchaseLineKey, PurchaseReceiptSource, RECEIPT_SOURCE_MAX_BYTES,
    ReadError, ReceiptEvidence, Request, Response, Scope, Unit,
};
use serde_json::{Value, json};
use uuid::Uuid;

const SCOPE: Scope = Scope {
    tenant_id: Uuid::from_u128(0x10000000_0000_4000_8000_000000000001),
    organization_id: Uuid::from_u128(0x10000000_0000_4000_8000_000000000002),
};
const PLAN: Uuid = Uuid::from_u128(0x10000000_0000_4000_8000_000000000010);
const SECOND_PLAN: Uuid = Uuid::from_u128(0x10000000_0000_4000_8000_000000000020);
const PAIR: PurchaseLineKey = PurchaseLineKey {
    purchase_order_id: Uuid::from_u128(0x10000000_0000_4000_8000_000000000022),
    purchase_line_id: Uuid::from_u128(0x10000000_0000_4000_8000_000000000023),
};
const SKU: &str = "FIXTURE-BRACKET";

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/procurement-purchase-reads-v1.json")).unwrap()
}

fn response(body: &Value) -> Response {
    Response {
        status: 200,
        location: None,
        body: serde_json::to_vec(body).unwrap(),
    }
}

fn exchange(case: &str) -> Client<impl FnMut(Scope, Request) -> Result<Response, ()>> {
    let current = fixture()["exchanges"][case].clone();
    Client::new(SCOPE, move |scope, request| {
        assert_eq!(scope, SCOPE);
        assert_eq!(serde_json::to_value(request).unwrap(), current["request"]);
        Ok(response(&current["response"]))
    })
}

fn browse() -> DirectoryBrowse {
    DirectoryBrowse::new(DirectoryOptions {
        sku: Some(SKU.into()),
        supplier_code: Some("FIXTURE-SUPPLY".into()),
        state: Some(IssuedState::Issued),
        limit: Some(1),
        ..DirectoryOptions::default()
    })
    .unwrap()
}

#[test]
fn directory_retains_frozen_lines_null_number_and_opaque_scoped_cursor() {
    let first = exchange("directory").directory(&browse()).unwrap();
    let old = &first.items[0];
    assert!(old.purchase_order_number.is_none());
    assert_eq!(old.order.lines.len(), 2);
    assert_eq!(old.order.lines[0].revision, None);
    assert_eq!(old.order.lines[1].sku, "FIXTURE-SCREW");
    assert_eq!(old.order.total.as_str(), "14.75");
    assert!(matches!(
        old.receipt_evidence[0].evidence,
        ReceiptEvidence::Unknown
    ));

    let next = first.next.unwrap();
    for foreign in [
        Scope {
            tenant_id: Uuid::from_u128(3),
            ..SCOPE
        },
        Scope {
            organization_id: Uuid::from_u128(4),
            ..SCOPE
        },
    ] {
        let mut wrong = Client::new(foreign, |_, _| -> Result<Response, ()> {
            panic!("must not send a cursor across scopes")
        });
        assert!(matches!(
            wrong.directory(&next),
            Err(Error::Read(ReadError::ScopeMismatch))
        ));
    }

    let last = exchange("directory_next").directory(&next).unwrap();
    assert!(last.next.is_none());
    let order = &last.items[0];
    assert_eq!(
        order.purchase_order_number.as_ref().unwrap().as_str(),
        "PO-00000042"
    );
    let ReceiptEvidence::Observed(progress) = &order.receipt_evidence[0].evidence else {
        panic!("expected observed receipt progress");
    };
    assert_eq!(progress.received_pieces.get(), 1);
    assert_eq!(progress.through_receipt_sequence.get(), 1);
}

#[test]
fn purchase_reads_preserve_exact_keys_and_distinct_receipt_evidence() {
    let batch = exchange("batch").issued_batch(SECOND_PLAN).unwrap();
    assert_eq!(batch.plan_id, SECOND_PLAN);
    assert_eq!(
        batch.purchase_orders[0].purchase_order_id,
        PAIR.purchase_order_id
    );
    assert_eq!(batch.total.as_str(), "4.25");

    let source = exchange("receipt_source").receipt_source(PLAN).unwrap();
    let line = &source.lines()[0];
    assert_eq!(line.unit, Unit::Each);
    assert_eq!(line.ordered_pieces.get(), 3);
    assert!(source.line(line.key()).is_some());
    assert!(
        source
            .line(PurchaseLineKey {
                purchase_order_id: PAIR.purchase_order_id,
                ..line.key()
            })
            .is_none()
    );
    let status = exchange("receipt_status")
        .receipt_status(SECOND_PLAN, PAIR)
        .unwrap();
    assert_eq!(status.open_pieces, Some(0));
    let supply = exchange("expected_supply")
        .expected_supply(PLAN, SKU)
        .unwrap();
    assert!(matches!(supply.lines[0].delivery, Delivery::Unknown));
    assert_eq!(supply.lines[0].ordered_pieces.get(), 3);
}

#[test]
fn rejects_malformed_commercial_responses_and_distinguishes_owner_failures() {
    let cases = fixture();
    let valid = &cases["exchanges"]["directory"]["response"];
    for (pointer, replacement) in [
        ("/items/0/order/lines/0/unit", json!("KG")),
        ("/items/0/order/lines/0/pieces", json!(3)),
        ("/items/0/order/lines/0/pieces", json!("03")),
        ("/items/0/order/lines/0/unit_price", json!("10000000.00")),
        ("/items/0/order/lines/0/line_total", json!("12.750")),
        ("/items/0/issued_at", json!("yesterday")),
        ("/items/0/order/supplier/code", json!("OTHER-SUPPLY")),
        ("/items/0/receipt_evidence/0/received_pieces", json!("1")),
        ("/items/0/receipt_evidence", json!([])),
        ("/next_cursor", json!("short")),
    ] {
        let mut body = valid.clone();
        *body.pointer_mut(pointer).unwrap() = replacement;
        assert!(
            matches!(
                Client::new(SCOPE, |_, _| Ok::<_, ()>(response(&body))).directory(&browse()),
                Err(Error::Read(ReadError::InvalidResponse))
            ),
            "{pointer}"
        );
    }

    let first = exchange("directory").directory(&browse()).unwrap();
    assert!(matches!(
        Client::new(SCOPE, |_, _| Ok::<_, ()>(response(valid))).directory(&first.next.unwrap()),
        Err(Error::Read(ReadError::InvalidResponse))
    ));
    for (status, error) in [
        (401, OwnerError::Unauthorized),
        (403, OwnerError::Forbidden),
        (404, OwnerError::NotFound),
        (503, OwnerError::Unavailable),
        (302, OwnerError::UnexpectedStatus(302)),
    ] {
        let mut client = Client::new(SCOPE, |_, _| {
            Ok::<_, ()>(Response {
                status,
                body: b"ignored".to_vec(),
                location: None,
            })
        });
        assert!(
            matches!(client.directory(&browse()), Err(Error::Read(ReadError::Owner(owner))) if owner == error)
        );
    }
    let mut client = Client::new(SCOPE, |_, _| {
        Ok::<_, ()>(Response {
            status: 200,
            body: vec![b' '; PURCHASE_READ_MAX_BYTES + 1],
            location: None,
        })
    });
    assert!(matches!(
        client.directory(&browse()),
        Err(Error::Read(ReadError::ResponseTooLarge))
    ));
}

#[test]
fn rejects_inconsistent_or_extra_receipt_source_and_status_facts() {
    let fixture = fixture();
    let source = &fixture["exchanges"]["receipt_source"]["response"];
    assert_eq!(
        PurchaseReceiptSource::decode(SECOND_PLAN, &response(source)).unwrap_err(),
        ReadError::InvalidResponse
    );

    let mut invalid = source.clone();
    invalid["lines"][0]["supplier"] = json!("commercial data");
    assert!(PurchaseReceiptSource::decode(PLAN, &response(&invalid)).is_err());
    let mut invalid = source.clone();
    invalid["lines"][0]
        .as_object_mut()
        .unwrap()
        .remove("revision");
    assert!(PurchaseReceiptSource::decode(PLAN, &response(&invalid)).is_err());
    let mut invalid = source.clone();
    invalid["lines"][1] = invalid["lines"][0].clone();
    assert!(PurchaseReceiptSource::decode(PLAN, &response(&invalid)).is_err());
    let mut oversized = response(source);
    oversized.body.resize(RECEIPT_SOURCE_MAX_BYTES + 1, b' ');
    assert_eq!(
        PurchaseReceiptSource::decode(PLAN, &oversized).unwrap_err(),
        ReadError::ResponseTooLarge
    );

    let mut status = fixture["exchanges"]["receipt_status"]["response"].clone();
    status["open_pieces"] = json!("1");
    let mut client = Client::new(SCOPE, |_, _| Ok::<_, ()>(response(&status)));
    assert!(matches!(
        client.receipt_status(SECOND_PLAN, PAIR),
        Err(Error::Read(ReadError::InvalidResponse))
    ));
}
