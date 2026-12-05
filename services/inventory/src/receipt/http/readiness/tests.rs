use super::*;
use crate::{
    netting::readiness::InputEvidence,
    receipt::source::{fixture_auth, fixture_headers},
};
use axum::{
    body::Bytes,
    http::{HeaderValue, Method, Request, header},
};
use erp4us_identity::{ORGANIZATION_HEADER, Scope, TENANT_HEADER};
use http_body_util::Empty;
use hyper_util::rt::TokioIo;
use mongodb::{Client, options::ClientOptions};
use serde_json::{Value, json};
use std::{collections::BTreeMap, net::SocketAddr, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};

const ORDER: &str = "acf27f04-dfdf-445b-b38d-55514cc9c433";
const LINE: &str = "5b83b773-f8b2-42e0-b995-64d565c0ae2d";
const PLAN: &str = "bcccc5c5-f640-4142-a722-f730f1fdc9b0";
const SCOPE: Scope = Scope {
    tenant: Uuid::from_u128(0xabc),
    organization: Uuid::from_u128(2),
    actor: Uuid::from_u128(3),
};

async fn call(
    address: SocketAddr,
    method: Method,
    uri: &str,
    headers: HeaderMap,
) -> (StatusCode, HeaderMap) {
    timeout(Duration::from_secs(2), async {
        let stream = TcpStream::connect(address).await.unwrap();
        let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        let mut tasks = JoinSet::new();
        tasks.spawn(connection);
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Empty::<Bytes>::new())
            .unwrap();
        *request.headers_mut() = headers;
        let response = client.send_request(request).await.unwrap();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        (response.status(), response.headers().clone())
    })
    .await
    .expect("isolated response deadline")
}

#[tokio::test]
async fn checks_both_current_scope_grants_before_parsing_or_reading() {
    let options = ClientOptions::builder()
        .hosts(Vec::new())
        .server_selection_timeout(Duration::from_millis(50))
        .build();
    let db = Client::with_options(options)
        .unwrap()
        .database("execution_readiness_http_no_storage");
    let allowed = Warehouse {
        tenant: SCOPE.tenant,
        organization: SCOPE.organization,
        id: Uuid::from_u128(4),
    };
    let store = Store::for_execution(&db, allowed.id);
    let app = Router::new()
        .nest(
            "/both",
            router(
                store.clone(),
                fixture_auth(SCOPE, None, &[PLAN_READ, READINESS_READ]),
                allowed,
            ),
        )
        .nest(
            "/plan-only",
            router(
                store.clone(),
                fixture_auth(SCOPE, None, &[PLAN_READ]),
                allowed,
            ),
        )
        .nest(
            "/readiness-only",
            router(
                store.clone(),
                fixture_auth(SCOPE, None, &[READINESS_READ]),
                allowed,
            ),
        )
        .nest(
            "/foreign-binding",
            router(
                store,
                fixture_auth(SCOPE, None, &[PLAN_READ, READINESS_READ]),
                Warehouse {
                    organization: Uuid::from_u128(5),
                    ..allowed
                },
            ),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut tasks = JoinSet::new();
    tasks.spawn(async move { axum::serve(listener, app).await.unwrap() });

    let get = |policy: &str, order: &str, line: &str, sku: &str, revision: &str| {
        format!(
            "/{policy}/v1/inventory/reservations/{order}/{line}/material-plan/execution-readiness/{sku}/{revision}"
        )
    };
    let valid = get("both", ORDER, LINE, "NM-1100", "A");
    let invalid = get("both", ORDER, LINE, "NM-1100", "%FF");
    let foreign_binding = get("foreign-binding", ORDER, LINE, "NM-1100", "A");
    assert_eq!(
        call(
            address,
            Method::GET,
            &foreign_binding,
            fixture_headers(SCOPE)
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let mut invalid_bearer = fixture_headers(SCOPE);
    invalid_bearer.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer invalid"),
    );
    for unauthenticated in [HeaderMap::new(), invalid_bearer] {
        let (status, headers) = call(address, Method::GET, &invalid, unauthenticated).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(headers[header::WWW_AUTHENTICATE], "Bearer");
    }
    for policy in ["plan-only", "readiness-only"] {
        let path = get(policy, ORDER, LINE, "NM-1100", "%FF");
        assert_eq!(
            call(address, Method::GET, &path, fixture_headers(SCOPE))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    for selector in [TENANT_HEADER, ORGANIZATION_HEADER] {
        let mut foreign = fixture_headers(SCOPE);
        foreign.insert(selector, PLAN.parse().unwrap());
        assert_eq!(
            call(address, Method::GET, &valid, foreign).await.0,
            StatusCode::FORBIDDEN
        );
        let mut duplicate = fixture_headers(SCOPE);
        duplicate.append(selector, duplicate.get(selector).unwrap().clone());
        assert_eq!(
            call(address, Method::GET, &valid, duplicate).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call(address, Method::POST, &valid, fixture_headers(SCOPE))
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    for path in [
        invalid,
        get("both", &ORDER.to_uppercase(), LINE, "NM-1100", "A"),
        get("both", ORDER, &Uuid::nil().to_string(), "NM-1100", "A"),
        get("both", ORDER, LINE, "nm-1100", "A"),
        get("both", ORDER, LINE, &"N".repeat(65), "A"),
        get("both", ORDER, LINE, "NM-1100", "A%2FB"),
        get("both", ORDER, LINE, "NM-1100", &"A".repeat(33)),
    ] {
        assert_eq!(
            call(address, Method::GET, &path, fixture_headers(SCOPE))
                .await
                .0,
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    assert_eq!(
        call(address, Method::GET, &valid, fixture_headers(SCOPE))
            .await
            .0,
        UNAVAILABLE
    );

    let leaf = |policy: &str, plan: &str| {
        format!(
            "/{policy}/v1/inventory/reservations/{ORDER}/{LINE}/material-plan/{plan}/current-leaf-allocation"
        )
    };
    for (path, expected) in [
        (leaf("both", PLAN), UNAVAILABLE),
        (leaf("both", &PLAN.to_uppercase()), StatusCode::BAD_REQUEST),
        (leaf("plan-only", PLAN), StatusCode::FORBIDDEN),
        (leaf("readiness-only", PLAN), StatusCode::FORBIDDEN),
        (leaf("foreign-binding", PLAN), StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            call(address, Method::GET, &path, fixture_headers(SCOPE))
                .await
                .0,
            expected
        );
    }
    assert_eq!(
        call(
            address,
            Method::POST,
            &leaf("both", PLAN),
            fixture_headers(SCOPE)
        )
        .await
        .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[test]
fn maps_absent_ineligible_and_unverified_snapshot_outcomes() {
    for (failure, expected) in [
        (Failure::Rejected(Reject::NotFound), StatusCode::NOT_FOUND),
        (
            Failure::Rejected(Reject::PlanIneligible),
            StatusCode::CONFLICT,
        ),
        (Failure::Rejected(Reject::InvalidState), UNAVAILABLE),
        (
            Failure::Rejected(Reject::UnverifiedDestination),
            UNAVAILABLE,
        ),
        (Failure::Rejected(Reject::OverReceipt), UNAVAILABLE),
        (Failure::Unavailable, UNAVAILABLE),
    ] {
        assert_eq!(status(failure), expected);
    }
}

#[test]
fn serializes_the_contract_fixture_and_reports_ready_only_when_all_inputs_are_held() {
    let expected: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/examples/inventory/novamotion-frame-readiness-v1.json"
    )))
    .unwrap();
    let at = OffsetDateTime::parse("2026-11-28T09:00:00Z", &Rfc3339).unwrap();
    let view = |inputs: BTreeMap<_, _>| {
        let run = ReadinessPath {
            order_id: ORDER.into(),
            line_id: LINE.into(),
            sku: "NM-1100".into(),
            revision: "A".into(),
        }
        .parse()
        .unwrap();
        assert_eq!(run.order.to_string(), ORDER);
        assert_eq!(run.line.to_string(), LINE);
        let observation = Observation {
            plan: id(PLAN).unwrap(),
            output_pieces: 10,
            inputs,
        };
        serde_json::to_value(ReadinessView::observed(run, observation, at).unwrap()).unwrap()
    };
    let frame_inputs = |plates| {
        BTreeMap::from(
            [
                ("NM-SCREW", 120, 120),
                ("NM-PROFILE", 20, 20),
                ("NM-ENDPLATE", 20, plates),
            ]
            .map(|(sku, required, held)| {
                (
                    Item {
                        sku: sku.into(),
                        revision: None,
                    },
                    InputEvidence {
                        required,
                        held,
                        missing: required - held,
                    },
                )
            }),
        )
    };
    assert_eq!(view(frame_inputs(14)), expected);
    let mut inputs = frame_inputs(20);
    inputs.insert(
        Item {
            sku: "NM-BRACKET".into(),
            revision: Some("a.2-1_rc".into()),
        },
        InputEvidence {
            required: 10,
            held: 10,
            missing: 0,
        },
    );
    let ready = view(inputs);
    assert_eq!(ready["state"], "ready");
    assert_eq!(
        ready["inputs"][0],
        json!({"sku": "NM-BRACKET", "revision": "a.2-1_rc", "required_pieces": "10", "held_pieces": "10", "missing_pieces": "0"})
    );
    assert_eq!(ready["inputs"][1]["held_pieces"], "20");
    assert_eq!(ready["inputs"][1]["missing_pieces"], "0");
}
