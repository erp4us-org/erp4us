use erp4us_owner_http::{ResponseMetadata, ResponseWithMetadata};
use erp4us_sales::{
    AsyncClient, AsyncScopedTransport, DISPATCH_MAX_BYTES, DispatchConflict,
    DispatchRequestOutcome, DispatchState, Error, Method, RequestDispatch, Response, Scope,
    ValidationError,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    future::{Future, ready},
    task::{Context, Poll, Waker},
};
use uuid::{Uuid, uuid};

const ORDER: Uuid = uuid!("acf27f04-dfdf-445b-b38d-55514cc9c433");
const LINE: Uuid = uuid!("5b83b773-f8b2-42e0-b995-64d565c0ae2d");
const POSTING: Uuid = uuid!("710219bf-42ec-4323-8a2d-05bcb206fe79");
const OTHER: Uuid = uuid!("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
const SCOPE: Scope = Scope {
    tenant_id: uuid!("185bc77b-cc34-4fc6-aba6-737feeeb6207"),
    organization_id: uuid!("338b86d2-6687-4e42-90e7-5e00b2347003"),
};

fn example() -> Value {
    serde_json::from_str(include_str!("fixtures/novamotion-ship-complete-v1.json")).unwrap()
}

fn reply(status: u16, body: &Value) -> ResponseWithMetadata {
    ResponseWithMetadata {
        response: Response {
            status,
            location: None,
            body: serde_json::to_vec(body).unwrap(),
        },
        metadata: ResponseMetadata {
            cache_control: vec![b"no-store".to_vec()],
            content_type: vec![b"application/json".to_vec()],
        },
    }
}

// The fake adapter is immediately ready. An additional exchange is a failure.
fn complete<T>(future: impl Future<Output = T>) -> T {
    match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("test adapter must complete immediately"),
    }
}

#[test]
fn pending_intent_is_reopened_then_replayed_as_posted_without_changing_the_command() {
    let example = example();
    let command = serde_json::from_value(example["request"].clone()).unwrap();
    let exchanges = RefCell::new(
        [
            (Method::Post, 202, &example["accepted"]),
            (Method::Get, 200, &example["accepted"]),
            (Method::Post, 200, &example["accepted"]),
            (Method::Post, 200, &example["shipped"]),
            (Method::Get, 200, &example["shipped"]),
        ]
        .into_iter(),
    );
    let client = AsyncClient::with_transport(AsyncScopedTransport::new(
        SCOPE,
        |scope, request: erp4us_sales::Request, cap| {
            let (method, status, response) = exchanges.borrow_mut().next().unwrap();
            assert_eq!(scope, SCOPE);
            assert_eq!(cap, DISPATCH_MAX_BYTES);
            assert_eq!(request.method, method);
            assert_eq!(
                request.path,
                format!("/v1/sales/orders/{ORDER}/lines/{LINE}/dispatch")
            );
            assert_eq!(request.query, None);
            assert_eq!(
                request.body.as_ref(),
                (method == Method::Post).then_some(&example["request"])
            );
            ready(Ok::<_, ()>(reply(status, response)))
        },
    ));

    let DispatchRequestOutcome::Accepted(saved) =
        complete(client.request_dispatch(ORDER, LINE, &command)).unwrap()
    else {
        panic!("initial intent not accepted");
    };
    let pending = complete(client.dispatch(ORDER, LINE)).unwrap();
    assert_eq!(pending.snapshot, saved);
    assert_eq!(pending.state, DispatchState::Pending);
    assert_eq!(
        complete(client.request_dispatch(ORDER, LINE, &command)).unwrap(),
        DispatchRequestOutcome::Replayed(pending),
    );
    let DispatchRequestOutcome::Replayed(shipped) =
        complete(client.request_dispatch(ORDER, LINE, &command)).unwrap()
    else {
        panic!("expected an exact replay");
    };
    assert_eq!(shipped.snapshot, saved);
    assert_eq!(
        shipped.state,
        DispatchState::Shipped {
            posting_id: POSTING,
            posted_at: "2026-11-28T10:30:02Z".into(),
        }
    );
    assert_eq!(complete(client.dispatch(ORDER, LINE)).unwrap(), shipped);
    assert!(exchanges.borrow_mut().next().is_none());
}

#[test]
fn scope_and_owner_rejections_are_distinct_from_an_uncertain_write() {
    let command: RequestDispatch = serde_json::from_value(example()["request"].clone()).unwrap();
    let adapter = |_, _, _| ready(Ok::<_, ()>(reply(403, &json!("owner diagnostic"))));
    let client = AsyncClient::with_transport(AsyncScopedTransport::new(SCOPE, adapter));
    assert!(matches!(
        complete(client.dispatch(ORDER, LINE)),
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        complete(client.request_dispatch(ORDER, LINE, &command)),
        Err(Error::Forbidden)
    ));

    let invalid = Scope {
        tenant_id: Uuid::nil(),
        ..SCOPE
    };
    let never_send = |_, _, _| -> std::future::Ready<Result<ResponseWithMetadata, ()>> {
        panic!("invalid selectors or command must never reach the adapter");
    };
    let client = AsyncClient::with_transport(AsyncScopedTransport::new(invalid, never_send));
    assert!(matches!(
        complete(client.dispatch(ORDER, LINE)),
        Err(Error::InvalidInput(ValidationError::Scope))
    ));
    let client = AsyncClient::with_transport(AsyncScopedTransport::new(SCOPE, never_send));
    for (order, line, command_id) in [
        (Uuid::nil(), LINE, command.command_id),
        (ORDER, Uuid::nil(), command.command_id),
        (ORDER, LINE, Uuid::nil()),
    ] {
        let invalid = RequestDispatch {
            command_id,
            ..command.clone()
        };
        assert!(matches!(
            complete(client.request_dispatch(order, line, &invalid)),
            Err(Error::InvalidInput(ValidationError::Id))
        ));
    }

    let client = AsyncClient::with_transport(AsyncScopedTransport::new(SCOPE, |_, _, _| {
        ready(Ok::<_, ()>(reply(404, &Value::Null)))
    }));
    assert!(matches!(
        complete(client.dispatch(ORDER, OTHER)),
        Err(Error::NotFound)
    ));
    let client = AsyncClient::with_transport(AsyncScopedTransport::new(SCOPE, |_, _, _| {
        let mut reply = reply(404, &Value::Null);
        reply.metadata.cache_control.clear();
        ready(Ok::<_, ()>(reply))
    }));
    assert!(matches!(
        complete(client.dispatch(ORDER, OTHER)),
        Err(Error::ResponseMetadata(_))
    ));

    for (code, expected) in [
        ("order_changed", DispatchConflict::OrderChanged),
        ("dispatch_ineligible", DispatchConflict::DispatchIneligible),
        (
            "ship_complete_required",
            DispatchConflict::ShipCompleteRequired,
        ),
        ("dispatch_conflict", DispatchConflict::DispatchConflict),
    ] {
        let client = AsyncClient::with_transport(AsyncScopedTransport::new(SCOPE, |_, _, _| {
            ready(Ok::<_, ()>(reply(409, &json!({ "code": code }))))
        }));
        assert!(matches!(
            complete(client.request_dispatch(ORDER, LINE, &command)),
            Err(Error::DispatchConflict(reason)) if reason == expected
        ));
    }
}

#[test]
fn malformed_reads_never_become_dispatch_evidence() {
    let example = example();
    for (key, value) in [
        ("order_id", json!(OTHER)),
        ("line_id", json!(OTHER)),
        ("dispatch_id", json!(Uuid::nil())),
        ("dispatch_id", json!("512C1636-97DE-421D-997C-F2509A988B92")),
        ("order_revision", json!(0)),
        ("state", json!("failed")),
        ("terms", json!("partial")),
        ("sku", json!("wrong sku")),
        ("product_revision", json!("")),
        ("unit", json!("KG")),
        ("pieces", json!("01")),
        ("pieces", json!(10)),
        ("pieces", json!("1001")),
        ("posting_id", Value::Null),
        ("posted_at", json!("2026-11-28T10:30:02Z")),
        ("requested_at", json!("yesterday")),
        ("unexpected", json!(true)),
    ] {
        let mut malformed = example["accepted"].clone();
        malformed[key] = value;
        assert_bad_read(reply(200, &malformed));
    }
    for key in ["posted_at", "posting_id"] {
        let mut malformed = example["shipped"].clone();
        malformed.as_object_mut().unwrap().remove(key).unwrap();
        assert_bad_read(reply(200, &malformed));
    }
    let mut duplicated = reply(200, &example["accepted"]);
    duplicated
        .response
        .body
        .splice(..1, br#"{"state":"pending","#.iter().copied());
    assert_bad_read(duplicated);
    let mut oversized = reply(200, &example["accepted"]);
    oversized.response.body.resize(DISPATCH_MAX_BYTES + 1, b' ');
    assert_bad_read(oversized);
}

fn assert_bad_read(reply: ResponseWithMetadata) {
    let response = RefCell::new(Some(reply));
    let client = AsyncClient::with_transport(AsyncScopedTransport::new(SCOPE, |_, _, _| {
        ready(Ok::<_, ()>(response.borrow_mut().take().unwrap()))
    }));
    assert!(matches!(
        complete(client.dispatch(ORDER, LINE)),
        Err(Error::InvalidResponse)
    ));
}

#[test]
fn lost_or_unusable_write_reply_is_uncertain_and_never_resent_by_the_client() {
    let example = example();
    let command = serde_json::from_value(example["request"].clone()).unwrap();
    let mut no_store_missing = reply(202, &example["accepted"]);
    no_store_missing.metadata.cache_control.clear();
    let mut wrong_media = reply(200, &example["shipped"]);
    wrong_media
        .metadata
        .content_type
        .push(b"text/plain".to_vec());
    let mut wrong_revision = example["accepted"].clone();
    wrong_revision["order_revision"] = json!(3);
    let mut wrong_quantity = example["accepted"].clone();
    wrong_quantity["pieces"] = json!("6");
    for response in [
        Err("private adapter diagnostic"),
        Ok(reply(503, &Value::Null)),
        Ok(reply(302, &Value::Null)),
        Ok(reply(422, &Value::Null)),
        Ok(reply(202, &example["shipped"])),
        Ok(reply(202, &wrong_revision)),
        Ok(reply(200, &wrong_quantity)),
        Ok(reply(409, &json!({"code": "private owner diagnostic"}))),
        Ok(no_store_missing),
        Ok(wrong_media),
    ] {
        let send = RefCell::new(Some(response));
        let client = AsyncClient::with_transport(AsyncScopedTransport::new(
            SCOPE,
            |_, request: erp4us_sales::Request, _| {
                if request.method == Method::Get {
                    return ready(Ok(reply(200, &example["accepted"])));
                }
                ready(
                    send.borrow_mut()
                        .take()
                        .expect("POST must be sent only once"),
                )
            },
        ));
        let error = complete(client.request_dispatch(ORDER, LINE, &command)).unwrap_err();
        assert!(matches!(error, Error::DispatchOutcomeUnknown(_)));
        assert!(!format!("{error:?}").contains("private"));
        assert!(send.borrow().is_none());
        assert_eq!(
            complete(client.dispatch(ORDER, LINE)).unwrap().state,
            DispatchState::Pending
        );
    }
}
