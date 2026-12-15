use erp4us_owner_http::{MetadataError, ResponseMetadata, ResponseWithMetadata};
use erp4us_procurement::{
    AsyncClient, AsyncScopedTransport, CONFIRMATION_MAX_REPLY_BYTES, ConfirmationCommand,
    ConfirmationOutcome, ConfirmationResolution, DeliveryDate, Error, FieldStatus, MailSource,
    Method, OwnerError, PurchaseLineKey, ReadError, Request, Response, Scope,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    future::{Future, Ready, ready},
    pin::pin,
    task::{Context, Poll, Waker},
};
use uuid::Uuid;

const SCOPE: Scope = Scope {
    tenant_id: Uuid::from_u128(1),
    organization_id: Uuid::from_u128(2),
};
const PLAN: Uuid = Uuid::from_u128(3);
const LINE: PurchaseLineKey = PurchaseLineKey {
    purchase_order_id: Uuid::from_u128(4),
    purchase_line_id: Uuid::from_u128(5),
};
const SUPPLIER: Uuid = Uuid::from_u128(6);

fn resolve<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("fixture exchange must be ready"),
    }
}

fn paste() -> String {
    format!(
        "Supplier: FIXTURE\r\nPurchase order: {}\r\nLine: {}\r\nQuantity: 2 EA\r\nDelivery date: 2028-02-29",
        LINE.purchase_order_id, LINE.purchase_line_id,
    )
}

fn command() -> ConfirmationCommand {
    ConfirmationCommand {
        command_id: Uuid::from_u128(7),
        expected_revision: 0,
        supplier_id: SUPPLIER,
        supplier_code: "FIXTURE".into(),
        confirmed_pieces: "2".parse().unwrap(),
        confirmed_delivery_date: "2028-02-29".parse().unwrap(),
        source_excerpt: paste(),
        mail_source: Some(MailSource {
            document_id: Uuid::from_u128(8),
            version: 1_u64.try_into().unwrap(),
            sha256: "a".repeat(64),
            mime_part: 2_u32.try_into().unwrap(),
        }),
    }
}

fn preview() -> Value {
    let field =
        |value, line| json!({"status": "extracted", "value": value, "source_lines": [line]});
    json!({
        "review": {
            "plan_id": PLAN,
            "extracted": {
                "supplier_code": field(json!("FIXTURE"), 1),
                "purchase_order_id": field(json!(LINE.purchase_order_id), 2),
                "purchase_line_id": field(json!(LINE.purchase_line_id), 3),
                "proposed_pieces": field(json!("2"), 4),
                "proposed_delivery_date": field(json!("2028-02-29"), 5),
                "unrecognized_lines": [],
            },
            "resolution": {
                "status": "matched", "quantity_differs": false,
                "line": {
                    "purchase_order_id": LINE.purchase_order_id, "purchase_line_id": LINE.purchase_line_id,
                    "supplier": {"id": SUPPLIER, "code": "FIXTURE", "name": "Fixture Supplier"},
                    "sku": "PART", "revision": null, "unit": "EA", "ordered_pieces": "2",
                },
            },
        },
        "current_confirmation": {
            "revision": 0, "confirmed_delivery_date": null,
            "requested_delivery": {"date": "2028-02-25", "actor_id": SUPPLIER, "terms_revision": 1},
        },
    })
}

fn receipt(command: &ConfirmationCommand) -> Value {
    let mut receipt = json!({
        "command_id": command.command_id, "revision": 1,
        "previous_confirmed_delivery_date": null, "confirmed_delivery_date": command.confirmed_delivery_date,
        "recorded_at": "2027-01-02T03:04:05Z",
    });
    if let Some(source) = &command.mail_source {
        receipt["mail_source"] = json!(source);
    }
    receipt
}

fn reply(status: u16, body: &Value) -> ResponseWithMetadata {
    ResponseWithMetadata {
        response: Response {
            status,
            location: None,
            body: serde_json::to_vec(body).unwrap(),
        },
        metadata: ResponseMetadata {
            content_type: vec![b"application/json".to_vec()],
            cache_control: vec![b"no-store".to_vec()],
        },
    }
}

fn client(
    exchange: impl Fn(Request) -> ResponseWithMetadata,
) -> AsyncClient<impl Fn(Scope, Request, usize) -> Ready<Result<ResponseWithMetadata, ()>>> {
    AsyncClient::with_transport(AsyncScopedTransport::new(
        SCOPE,
        move |scope, request, cap| {
            assert_eq!(scope, SCOPE);
            assert_eq!(cap, CONFIRMATION_MAX_REPLY_BYTES);
            ready(Ok(exchange(request)))
        },
    ))
}

#[test]
fn preview_is_a_bounded_read_for_the_selected_order() {
    let text = paste();
    let order = LINE.purchase_order_id;
    let client = client(|request| {
        assert_eq!(request.method, Method::Post);
        assert_eq!(
            request.path,
            format!(
                "/v2/procurement/proposals/by-plan/{PLAN}/purchase-orders/confirmation-preview"
            )
        );
        assert!(request.query.is_none());
        assert_eq!(request.body, Some(json!({"text": text})));
        reply(200, &preview())
    });
    let preview = resolve(client.preview_supplier_confirmation(PLAN, order, &text)).unwrap();
    assert!(matches!(
        preview.review.resolution,
        ConfirmationResolution::Matched { .. }
    ));
    assert_eq!(
        preview.review.extracted.proposed_delivery_date.status,
        FieldStatus::Extracted
    );
    let state = preview.current_confirmation.unwrap();
    assert_eq!(
        state.requested_delivery.unwrap().date.to_string(),
        "2028-02-25"
    );
    assert_eq!(state.confirmed_delivery_date, None);
    assert!(matches!(
        resolve(client.preview_supplier_confirmation(PLAN, Uuid::from_u128(9), &text)),
        Err(Error::Read(ReadError::TargetMismatch)),
    ));
}

#[test]
fn preview_rejects_mismatched_response_evidence() {
    for (pointer, value) in [
        ("/review/plan_id", json!(SUPPLIER)),
        ("/review/resolution/line/purchase_line_id", json!(SUPPLIER)),
        ("/review/resolution/quantity_differs", json!(true)),
        (
            "/review/extracted/purchase_order_id/value",
            json!(LINE.purchase_order_id.simple().to_string()),
        ),
        (
            "/review/extracted/proposed_delivery_date/value",
            json!("2027-02-29"),
        ),
        (
            "/review/extracted/proposed_delivery_date/status",
            json!("ambiguous"),
        ),
        (
            "/review/extracted/proposed_delivery_date/source_lines",
            json!([6]),
        ),
        ("/review/extracted/unrecognized_lines", json!([5])),
        ("/current_confirmation", Value::Null),
        ("/current_confirmation/revision", json!(1)),
        (
            "/current_confirmation/requested_delivery/terms_revision",
            json!(0),
        ),
    ] {
        let mut body = preview();
        *body.pointer_mut(pointer).unwrap() = value;
        assert!(
            matches!(
                resolve(client(|_| reply(200, &body)).preview_supplier_confirmation(
                    PLAN,
                    LINE.purchase_order_id,
                    &paste()
                )),
                Err(Error::Read(ReadError::InvalidResponse)),
            ),
            "{pointer}"
        );
    }
}

#[test]
fn unmatched_preview_has_no_line_or_current_state() {
    let order = LINE.purchase_order_id;
    let text = paste();
    let mut unmatched = preview();
    unmatched["current_confirmation"] = Value::Null;
    unmatched["review"]["resolution"] = json!({"status": "no_match"});
    let result = resolve(
        client(|_| reply(200, &unmatched)).preview_supplier_confirmation(PLAN, order, &text),
    )
    .unwrap();
    assert!(matches!(
        result.review.resolution,
        ConfirmationResolution::NoMatch {}
    ));
    assert_eq!(result.current_confirmation, None);

    unmatched["review"]["resolution"]["line"] = preview()["review"]["resolution"]["line"].clone();
    assert!(matches!(
        resolve(
            client(|_| reply(200, &unmatched)).preview_supplier_confirmation(PLAN, order, &text)
        ),
        Err(Error::Read(ReadError::InvalidResponse)),
    ));

    unmatched["review"]["resolution"] = json!({"status": "incomplete_references"});
    unmatched["review"]["extracted"]["purchase_line_id"] =
        json!({"status": "invalid", "value": null, "source_lines": [3]});
    let text = text.replace(&LINE.purchase_line_id.to_string(), "unknown");
    let result = resolve(
        client(|_| reply(200, &unmatched)).preview_supplier_confirmation(PLAN, order, &text),
    )
    .unwrap();
    assert!(matches!(
        result.review.resolution,
        ConfirmationResolution::IncompleteReferences {}
    ));
    assert_eq!(
        result.review.extracted.purchase_line_id.status,
        FieldStatus::Invalid
    );
}

#[test]
fn command_is_one_explicit_exchange_and_replay_preserves_provenance() {
    let mut command = command();
    for has_source in [true, false] {
        if !has_source {
            command.mail_source = None;
        }
        let calls = Cell::new(0);
        let client = client(|request| {
            assert_eq!(request.method, Method::Post);
            assert_eq!(
                request.path,
                format!(
                    "/v1/procurement/proposals/by-plan/{PLAN}/purchase-orders/{}/lines/{}/supplier-confirmation",
                    LINE.purchase_order_id, LINE.purchase_line_id
                )
            );
            let body = request.body.unwrap();
            assert_eq!(body["source_excerpt"], paste());
            assert_eq!(body["confirmed_pieces"], "2");
            assert_eq!(body["confirmed_delivery_date"], "2028-02-29");
            assert_eq!(
                body.get("mail_source").cloned(),
                command.mail_source.as_ref().map(|source| json!(source))
            );
            let status = if calls.get() == 0 { 201 } else { 200 };
            calls.set(calls.get() + 1);
            reply(status, &receipt(&command))
        });
        let ConfirmationOutcome::Created(applied) =
            resolve(client.apply_supplier_confirmation(PLAN, LINE, &command)).unwrap()
        else {
            panic!("expected fresh receipt");
        };
        assert_eq!(calls.get(), 1);
        assert_eq!(applied.mail_source, command.mail_source);
        assert_eq!(
            resolve(client.apply_supplier_confirmation(PLAN, LINE, &command)).unwrap(),
            ConfirmationOutcome::Replayed(applied)
        );
        assert_eq!(calls.get(), 2);
    }
}

#[test]
fn confirmation_distinguishes_owner_rejections_and_invalid_success() {
    let command = command();
    for (status, error) in [
        (400, OwnerError::MalformedRequest),
        (401, OwnerError::Unauthorized),
        (403, OwnerError::Forbidden),
        (404, OwnerError::NotFound),
        (409, OwnerError::Conflict),
        (503, OwnerError::Unavailable),
    ] {
        let client = client(|_| reply(status, &Value::Null));
        assert!(matches!(
            resolve(client.apply_supplier_confirmation(PLAN, LINE, &command)),
            Err(Error::Read(ReadError::Owner(actual))) if actual == error,
        ));
    }
    let missing_metadata = client(|_| {
        let mut result = reply(201, &receipt(&command));
        result.metadata.cache_control.clear();
        result
    });
    assert!(matches!(
        resolve(missing_metadata.apply_supplier_confirmation(PLAN, LINE, &command)),
        Err(Error::Read(ReadError::ResponseMetadata(
            MetadataError::MissingCacheControl
        )))
    ));
    for (pointer, value) in [
        ("/command_id", json!(SUPPLIER)),
        ("/revision", json!(2)),
        ("/confirmed_delivery_date", json!("2028-03-01")),
        ("/previous_confirmed_delivery_date", json!("2028-02-28")),
        ("/recorded_at", json!("yesterday")),
        ("/mail_source", Value::Null),
        ("/mail_source/mime_part", json!(3)),
    ] {
        let mut body = receipt(&command);
        *body.pointer_mut(pointer).unwrap() = value;
        assert!(
            matches!(
                resolve(
                    client(|_| reply(201, &body)).apply_supplier_confirmation(PLAN, LINE, &command)
                ),
                Err(Error::Read(ReadError::InvalidResponse)),
            ),
            "{pointer}"
        );
    }
}

#[test]
fn local_bounds_reject_before_transport() {
    let client = client(|_| panic!("invalid input must not reach transport"));
    for invalid in [
        "\t ".into(),
        "x\r".into(),
        "x\n".repeat(33),
        "ä".repeat(2049),
        "\"".repeat(4096),
    ] {
        assert!(matches!(
            resolve(client.preview_supplier_confirmation(PLAN, LINE.purchase_order_id, &invalid)),
            Err(Error::Read(ReadError::InvalidInput))
        ));
    }
    let mut command = command();
    command.mail_source.as_mut().unwrap().version = u64::MAX.try_into().unwrap();
    assert!(matches!(
        resolve(client.apply_supplier_confirmation(PLAN, LINE, &command)),
        Err(Error::Read(ReadError::InvalidInput))
    ));
    assert!(matches!(
        resolve(client.preview_supplier_confirmation(PLAN, Uuid::nil(), &paste())),
        Err(Error::Read(ReadError::InvalidInput))
    ));
    for invalid in ["0000-01-01", "2027-02-29", "2028-2-29", "2028-02-29Z"] {
        assert!(invalid.parse::<DeliveryDate>().is_err(), "{invalid}");
    }
    for valid in ["0001-01-01", "2028-02-29", "9999-12-31"] {
        assert_eq!(valid.parse::<DeliveryDate>().unwrap().to_string(), valid);
    }
}
