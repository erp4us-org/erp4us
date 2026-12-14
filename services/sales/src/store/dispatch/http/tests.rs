use super::*;
use crate::store::dispatch::{
    VerifiedShipComplete,
    persistence::DispatchStore,
    tests::{fixture, six},
};
use axum::{body::Body, http::Method, serve::Listener};
use erp4us_identity::{ORGANIZATION_HEADER, TENANT_HEADER};
use http_body_util::BodyExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{fs, future::pending, time::Duration};
use tokio::io::{DuplexStream, duplex};

#[path = "../../../../../../tests/integration/receipt_identity.rs"]
mod identity_fixture;
use identity_fixture::{AUDIENCE, BEARER, ISSUER, JWKS, SUBJECT};

const CONTRACT: &str =
    include_str!("../../../../../../contracts/examples/sales/novamotion-ship-complete-v1.json");
const OTHER: Uuid = Uuid::from_u128(100);

fn caller(request: Request) -> Scope {
    Scope {
        tenant: request.line.tenant_id,
        organization: request.line.organization_id,
        actor: request.actor,
    }
}

fn auth(scope: Scope, permissions: &[&str]) -> Auth {
    let path = std::env::temp_dir().join(format!("sales-dispatch-http-{}", Uuid::new_v4()));
    fs::create_dir(&path).unwrap();
    let policy = path.join("policy.json");
    let key = path.join("jwks.json");
    fs::write(&key, JWKS).unwrap();
    fs::write(
        &policy,
        json!({
            "issuer": ISSUER,
            "audience": AUDIENCE,
            "principals": {(SUBJECT): {
                "actor_id": scope.actor,
                "grants": [{
                    "tenant_id": scope.tenant,
                    "organization_id": scope.organization,
                    "permissions": permissions
                }]
            }}
        })
        .to_string(),
    )
    .unwrap();
    let auth = Auth::load(policy.to_str().unwrap(), key.to_str().unwrap());
    fs::remove_file(policy).unwrap();
    fs::remove_file(key).unwrap();
    fs::remove_dir(path).unwrap();
    auth.unwrap()
}

fn headers(scope: Scope) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static(BEARER));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(TENANT_HEADER, scope.tenant.to_string().parse().unwrap());
    headers.insert(
        ORGANIZATION_HEADER,
        scope.organization.to_string().parse().unwrap(),
    );
    headers
}

fn dispatcher(scope: Scope) -> DispatcherBinding {
    DispatcherBinding {
        scope,
        kind: ActorKind::Agent,
    }
}

fn uri(line: LineKey) -> String {
    format!(
        "/v1/sales/orders/{}/lines/{}/dispatch",
        line.order_id, line.line_id
    )
}

fn body(request: Request) -> Value {
    json!({
        "command_id": request.command_id,
        "expected_revision": request.expected_revision,
        "pieces": request.pieces.to_string()
    })
}

struct OneConnection(Option<DuplexStream>);

impl Listener for OneConnection {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.0.take() {
            Some(stream) => (stream, ()),
            None => pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    headers: HeaderMap,
    payload: &str,
) -> (StatusCode, Value) {
    let (client, server) = duplex(16 * 1024);
    let app = app.clone();
    let serve = tokio::spawn(async move {
        axum::serve(OneConnection(Some(server)), app).await.unwrap();
    });
    let (mut send, connection) = http1::handshake::<_, Body>(TokioIo::new(client))
        .await
        .unwrap();
    let connection = tokio::spawn(connection);
    let mut request = HttpRequest::builder()
        .method(method)
        .uri(path)
        .body(Body::from(payload.to_owned()))
        .unwrap();
    *request.headers_mut() = headers;
    request
        .headers_mut()
        .insert(header::HOST, HeaderValue::from_static("sales.invalid"));
    let (parts, bytes) = tokio::time::timeout(Duration::from_secs(15), async {
        let response = send.send_request(request).await.unwrap();
        let (parts, body) = response.into_parts();
        (parts, body.collect().await.unwrap().to_bytes())
    })
    .await
    .unwrap();
    connection.abort();
    serve.abort();
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    if parts.status == StatusCode::UNAUTHORIZED {
        assert_eq!(parts.headers[header::WWW_AUTHENTICATE], "Bearer");
    }
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (parts.status, body)
}

struct NoOwner;

impl Records for NoOwner {
    async fn by_line(&self, _: LineKey) -> Result<Option<Accepted>, Reject> {
        panic!("denied or invalid read reached the Sales store");
    }

    async fn accept(&self, _: Request, _: ActorKind) -> Result<Outcome, Reject> {
        panic!("denied or invalid action reached the Sales store");
    }
}

fn denial_router(scope: Scope, grants: &[&str], dispatchers: Vec<DispatcherBinding>) -> Router {
    routes(Api {
        store: NoOwner,
        auth: auth(scope, grants),
        tenant: scope.tenant,
        organization: scope.organization,
        dispatchers,
    })
}

#[tokio::test]
async fn current_grants_and_verified_scope_precede_parsing_or_lookup() {
    let (_, request, _) = fixture();
    let scope = caller(request);
    let path = uri(request.line);
    let malformed_path = path.replace(&request.line.order_id.to_string(), "invalid");
    for grants in [&[READ][..], &[DISPATCH][..]] {
        let app = denial_router(scope, grants, vec![dispatcher(scope)]);
        for (path, payload) in [
            (path.as_str(), body(request).to_string()),
            (malformed_path.as_str(), "{".into()),
        ] {
            assert_eq!(
                call(&app, Method::POST, path, headers(scope), &payload)
                    .await
                    .0,
                StatusCode::FORBIDDEN,
            );
        }
    }

    let app = denial_router(scope, &[DISPATCH], vec![dispatcher(scope)]);
    assert_eq!(
        call(&app, Method::GET, &malformed_path, headers(scope), "")
            .await
            .0,
        StatusCode::FORBIDDEN,
    );

    let app = denial_router(scope, &[READ, DISPATCH], vec![dispatcher(scope)]);
    let mut anonymous = headers(scope);
    anonymous.remove(header::AUTHORIZATION);
    let mut bad_scope = headers(scope);
    bad_scope.append(TENANT_HEADER, scope.tenant.to_string().parse().unwrap());
    for method in [Method::GET, Method::POST] {
        for (headers, status) in [
            (anonymous.clone(), StatusCode::UNAUTHORIZED),
            (bad_scope.clone(), StatusCode::BAD_REQUEST),
            (
                headers(Scope {
                    tenant: OTHER,
                    ..scope
                }),
                StatusCode::FORBIDDEN,
            ),
            (
                headers(Scope {
                    organization: OTHER,
                    ..scope
                }),
                StatusCode::FORBIDDEN,
            ),
        ] {
            assert_eq!(
                call(&app, method.clone(), &malformed_path, headers, "{")
                    .await
                    .0,
                status,
            );
        }
    }

    // Even an otherwise valid Sales read grant must match the enabled route's organization.
    let foreign_grant = Scope {
        organization: OTHER,
        ..scope
    };
    let app = routes(Api {
        store: NoOwner,
        auth: auth(foreign_grant, &[READ, DISPATCH]),
        tenant: scope.tenant,
        organization: scope.organization,
        dispatchers: vec![dispatcher(foreign_grant)],
    });
    for method in [Method::GET, Method::POST] {
        assert_eq!(
            call(&app, method, &malformed_path, headers(foreign_grant), "{")
                .await
                .0,
            StatusCode::FORBIDDEN,
        );
    }
}

#[tokio::test]
async fn dispatcher_requires_one_binding_for_actor_and_both_scope_ids() {
    let (_, request, _) = fixture();
    let scope = caller(request);
    let path = uri(request.line);
    let mut spoofed = headers(scope);
    spoofed.insert("x-erp4us-actor-kind", HeaderValue::from_static("user"));
    for bindings in [
        vec![],
        vec![dispatcher(Scope {
            actor: OTHER,
            ..scope
        })],
        vec![dispatcher(Scope {
            tenant: OTHER,
            ..scope
        })],
        vec![dispatcher(Scope {
            organization: OTHER,
            ..scope
        })],
        vec![
            dispatcher(scope),
            DispatcherBinding {
                scope,
                kind: ActorKind::Service,
            },
        ],
    ] {
        let app = denial_router(scope, &[READ, DISPATCH], bindings);
        assert_eq!(
            call(&app, Method::POST, &path, spoofed.clone(), "{")
                .await
                .0,
            StatusCode::FORBIDDEN,
        );
    }
}

#[tokio::test]
async fn dispatch_rejects_invalid_selectors_and_command_shapes_before_storage() {
    let (_, request, _) = fixture();
    let scope = caller(request);
    let path = uri(request.line);
    let app = denial_router(scope, &[READ, DISPATCH], vec![dispatcher(scope)]);
    for invalid in [
        Uuid::nil().to_string(),
        "00000000-0000-0000-0000-00000000000A".into(),
    ] {
        let invalid_path = path.replace(&request.line.line_id.to_string(), &invalid);
        assert_eq!(
            call(&app, Method::GET, &invalid_path, headers(scope), "")
                .await
                .0,
            StatusCode::BAD_REQUEST,
        );
    }
    for (field, invalid) in [
        ("command_id", json!(Uuid::nil())),
        ("command_id", json!("00000000-0000-0000-0000-00000000000A")),
        ("expected_revision", json!(0)),
        ("expected_revision", json!(4_294_967_296_u64)),
        ("pieces", json!(10)),
        ("pieces", json!("010")),
        ("pieces", json!("10\n")),
        ("terms", json!("ship-complete")),
        ("actor_kind", json!("user")),
        ("warehouse_id", json!(OTHER)),
    ] {
        let mut invalid_body = body(request);
        invalid_body[field] = invalid;
        assert_eq!(
            call(
                &app,
                Method::POST,
                &path,
                headers(scope),
                &invalid_body.to_string()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST,
            "{field}",
        );
    }
    let payload = format!("{}{}", body(request), " ".repeat(BODY_LIMIT));
    assert_eq!(
        call(&app, Method::POST, &path, headers(scope), &payload)
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE,
    );
    let mut wrong_media = headers(scope);
    wrong_media.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    assert_eq!(
        call(
            &app,
            Method::POST,
            &path,
            wrong_media,
            &body(request).to_string()
        )
        .await
        .0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
    );
}

fn contract_view(saved: &Accepted) -> Value {
    let intent = &saved.dispatch.intent;
    let request = intent.request;
    let example: Value = serde_json::from_str(CONTRACT).unwrap();
    let mut view = match saved.posting() {
        None => example["accepted"].clone(),
        Some((posting_id, posted_at)) => {
            let mut view = example["shipped"].clone();
            view["posting_id"] = json!(posting_id);
            view["posted_at"] = json!(posted_at);
            view
        }
    };
    view["dispatch_id"] = json!(saved.dispatch.id);
    view["order_id"] = json!(request.line.order_id);
    view["line_id"] = json!(request.line.line_id);
    view["requested_at"] = json!(saved.requested_at);
    view
}

struct FixtureRecords {
    store: DispatchStore,
    terms: Option<VerifiedShipComplete>,
}

impl Records for FixtureRecords {
    async fn by_line(&self, line: LineKey) -> Result<Option<Accepted>, Reject> {
        self.store.by_line(line).await
    }

    async fn accept(&self, request: Request, kind: ActorKind) -> Result<Outcome, Reject> {
        self.store.accept(request, self.terms, kind).await
    }
}

fn fixture_router(
    auth: Auth,
    store: DispatchStore,
    allowed: Scope,
    terms: Option<VerifiedShipComplete>,
    dispatchers: Vec<DispatcherBinding>,
) -> Router {
    routes(Api {
        auth,
        store: FixtureRecords { store, terms },
        tenant: allowed.tenant,
        organization: allowed.organization,
        dispatchers,
    })
}

pub(in crate::store::dispatch) async fn prove_acceptance(
    store: &DispatchStore,
    request: Request,
    terms: VerifiedShipComplete,
) -> Accepted {
    let scope = caller(request);
    let auth = auth(scope, &[READ, DISPATCH]);
    let path = uri(request.line);
    let without_terms = fixture_router(
        auth.clone(),
        store.clone(),
        scope,
        None,
        vec![dispatcher(scope)],
    );
    assert_eq!(
        call(&without_terms, Method::GET, &path, headers(scope), "").await,
        (StatusCode::NOT_FOUND, Value::Null),
    );
    assert_eq!(
        call(
            &without_terms,
            Method::POST,
            &path,
            headers(scope),
            &body(request).to_string()
        )
        .await,
        (StatusCode::CONFLICT, json!({"code": "dispatch_ineligible"})),
    );
    let app = fixture_router(
        auth,
        store.clone(),
        scope,
        Some(terms),
        vec![dispatcher(scope)],
    );
    for (changed, code) in [
        (
            Request {
                pieces: six(),
                ..request
            },
            "ship_complete_required",
        ),
        (
            Request {
                expected_revision: 1,
                ..request
            },
            "order_changed",
        ),
    ] {
        assert_eq!(
            call(
                &app,
                Method::POST,
                &path,
                headers(scope),
                &body(changed).to_string()
            )
            .await,
            (StatusCode::CONFLICT, json!({"code": code})),
        );
    }
    let unknown = uri(LineKey {
        line_id: OTHER,
        ..request.line
    });
    assert_eq!(
        call(
            &app,
            Method::POST,
            &unknown,
            headers(scope),
            &body(request).to_string()
        )
        .await,
        (StatusCode::NOT_FOUND, Value::Null),
    );
    assert!(store.by_line(request.line).await.unwrap().is_none());
    let mut payload = body(request).to_string();
    payload.push_str(&" ".repeat(BODY_LIMIT - payload.len()));
    let (status, response) = call(&app, Method::POST, &path, headers(scope), &payload).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let saved = store.by_line(request.line).await.unwrap().unwrap();
    assert!(saved.posting().is_none());
    assert_eq!(response, contract_view(&saved));
    saved
}

pub(in crate::store::dispatch) async fn prove_recovery(store: &DispatchStore, saved: &Accepted) {
    let request = saved.dispatch.intent.request;
    let scope = caller(request);
    let path = uri(request.line);
    let other = Scope {
        actor: OTHER,
        ..scope
    };
    let read = fixture_router(auth(other, &[READ]), store.clone(), scope, None, vec![]);
    assert_eq!(
        call(&read, Method::GET, &path, headers(other), "").await,
        (StatusCode::OK, contract_view(saved)),
    );
    let retry = fixture_router(
        auth(scope, &[READ, DISPATCH]),
        store.clone(),
        scope,
        None,
        vec![dispatcher(scope)],
    );
    assert_eq!(
        call(
            &retry,
            Method::POST,
            &path,
            headers(scope),
            &body(request).to_string()
        )
        .await,
        (StatusCode::OK, contract_view(saved)),
    );
    let different_actor = fixture_router(
        auth(other, &[READ, DISPATCH]),
        store.clone(),
        scope,
        None,
        vec![dispatcher(other)],
    );
    assert_eq!(
        call(
            &different_actor,
            Method::POST,
            &path,
            headers(other),
            &body(request).to_string()
        )
        .await,
        (StatusCode::CONFLICT, json!({"code": "dispatch_conflict"})),
    );
    for foreign in [
        Scope {
            tenant: OTHER,
            ..other
        },
        Scope {
            organization: OTHER,
            ..other
        },
    ] {
        let foreign_read =
            fixture_router(auth(foreign, &[READ]), store.clone(), scope, None, vec![]);
        assert_eq!(
            call(&foreign_read, Method::GET, &path, headers(foreign), "").await,
            (StatusCode::FORBIDDEN, Value::Null),
        );
    }
}
