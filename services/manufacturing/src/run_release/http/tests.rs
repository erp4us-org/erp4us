use super::*;
use crate::run_release::{
    PREVIEW_SCOPE, Release, fixture, instruct, store::tests::fixture_options,
};
use axum::{body::to_bytes, http::Method, serve::Listener};
use mongodb::Client;
use serde_json::{Value, json};
use std::{fs, future::pending};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

#[path = "../../../../../tests/integration/receipt_identity.rs"]
mod identity_fixture;
use identity_fixture::{AUDIENCE, BEARER, ISSUER, JWKS, SUBJECT};

const SCOPE: Scope = Scope {
    tenant: Uuid::from_u128(1),
    organization: Uuid::from_u128(2),
    actor: Uuid::from_u128(3),
};
const COMPLETER: Scope = Scope {
    actor: Uuid::from_u128(10),
    ..SCOPE
};
const PLAN: Uuid = Uuid::from_u128(7);
const RUN: Uuid = Uuid::from_u128(8);
const AT: DateTime = DateTime::from_millis(1_800_000_000_000);

fn auth(scope: Scope, permissions: &[&str]) -> Auth {
    let directory = std::env::temp_dir().join(format!("manufacturing-http-{}", Uuid::new_v4()));
    fs::create_dir(&directory).unwrap();
    let policy = directory.join("policy.json");
    let jwks = directory.join("jwks.json");
    fs::write(&jwks, JWKS).unwrap();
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
    let auth = Auth::load(policy.to_str().unwrap(), jwks.to_str().unwrap());
    fs::remove_file(policy).unwrap();
    fs::remove_file(jwks).unwrap();
    fs::remove_dir(directory).unwrap();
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

fn binding(scope: Scope, kind: ActorKind) -> CompletionActorBinding {
    CompletionActorBinding { scope, kind }
}

fn uri(resource: &str) -> String {
    let run = fixture().0.run;
    format!(
        "/v1/manufacturing/orders/{}/lines/{}/production-runs/NM-1100/A/{resource}",
        run.order, run.line,
    )
}

fn release_body() -> String {
    json!({"command_id": Uuid::from_u128(6), "expected_plan_id": PLAN}).to_string()
}

fn completion_body(run: Uuid, pieces: &str) -> Value {
    json!({
        "command_id": Uuid::from_u128(9),
        "run_id": run,
        "unit": "EA",
        "output_pieces": pieces,
        "inputs": [{"sku": "NM-ENDPLATE", "revision": null, "pieces": "20"}]
    })
}

// Exercise Axum's complete router and extractors through an in-memory stream.
// No TCP socket, peer, OIDC provider or MongoDB is needed for the HTTP fixtures.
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

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(())
    }
}

async fn call(
    router: &Router,
    method: Method,
    path: &str,
    headers: HeaderMap,
    payload: &str,
) -> (StatusCode, String) {
    let (mut client, server) = duplex(16 * 1024);
    let router = router.clone();
    let task = tokio::spawn(async move {
        axum::serve(OneConnection(Some(server)), router)
            .await
            .unwrap();
    });
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: test.invalid\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    for (name, value) in &headers {
        request.push_str(&format!("{name}: {}\r\n", value.to_str().unwrap()));
    }
    request.push_str("\r\n");
    request.push_str(payload);
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        client.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    })
    .await;
    task.abort();
    let response = result.unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers
        .lines()
        .next()
        .unwrap()
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse::<StatusCode>()
        .unwrap();
    let values = |name| {
        headers
            .lines()
            .filter_map(|line| line.strip_prefix(name))
            .collect::<Vec<_>>()
    };
    assert_eq!(values("cache-control: "), ["no-store"]);
    assert_eq!(
        values("www-authenticate: "),
        if status == StatusCode::UNAUTHORIZED {
            &["Bearer"][..]
        } else {
            &[]
        }
    );
    (status, body.to_owned())
}

#[derive(Default)]
struct FixtureRecords {
    get: bool,
    release: bool,
    complete: Option<ActorKind>,
}

impl Records for FixtureRecords {
    async fn release(&self, run: &RunKey) -> Result<Option<store::Saved>, store::Failure> {
        assert!(
            self.get,
            "an unauthorized or invalid release read reached storage"
        );
        assert_eq!(run, &fixture().0.run);
        Ok(None)
    }

    async fn establish(
        &self,
        intent: Intent,
        observe: impl Future<Output = Result<Observation, store::Failure>> + Send,
    ) -> Result<store::Outcome, store::Failure> {
        assert!(
            self.release,
            "an unauthorized or invalid release reached storage"
        );
        assert_eq!(intent, fixture().0);
        let instruction = instruct(&intent, &observe.await?).map_err(store::Failure::Rejected)?;
        Ok(store::Outcome::Created(store::Saved {
            release: Release {
                id: RUN,
                intent,
                instruction,
            },
            released_at: AT,
        }))
    }

    async fn completion(
        &self,
        run: &RunKey,
    ) -> Result<Option<completed::Saved>, completed::Failure> {
        assert!(
            self.get,
            "an unauthorized or invalid completion read reached storage"
        );
        assert_eq!(run, &fixture().0.run);
        Ok(None)
    }

    async fn record(
        &self,
        command: Completion,
        kind: ActorKind,
    ) -> Result<completed::Outcome, completed::Failure> {
        assert_eq!(
            self.complete,
            Some(kind),
            "unexpected completion or actor binding"
        );
        let run = fixture().0.run;
        let expected = Completion::new(
            COMPLETER,
            run.order,
            run.line,
            run.assembly,
            Measured {
                command: Uuid::from_u128(9),
                released_run: RUN,
                output: 0,
                inputs: vec![(
                    Item {
                        sku: "NM-ENDPLATE".into(),
                        revision: None,
                    },
                    20,
                )],
            },
        )
        .unwrap();
        assert_eq!(command, expected);
        Err(completed::Failure::Rejected(
            completion::Reject::QuantityVariance,
        ))
    }
}

fn api(
    scope: Scope,
    permissions: &[&str],
    completion_actors: Vec<CompletionActorBinding>,
    store: FixtureRecords,
) -> Router {
    routes(Api {
        store,
        auth: auth(scope, permissions),
        allowed_scope: (SCOPE.tenant, SCOPE.organization),
        observe: Box::new(|_| panic!("unexpected readiness lookup")),
        completion_actors,
    })
}

#[tokio::test]
async fn each_post_requires_current_read_and_operation_grants_before_recovery() {
    for (resource, permission, body) in [
        ("release", RUN_RELEASE, release_body()),
        (
            "completion",
            RUN_COMPLETE,
            completion_body(RUN, "0").to_string(),
        ),
    ] {
        for grants in [&[RUN_READ][..], &[permission][..]] {
            let app = api(
                SCOPE,
                grants,
                vec![binding(SCOPE, ActorKind::User)],
                FixtureRecords::default(),
            );
            assert_eq!(
                call(&app, Method::POST, &uri(resource), headers(SCOPE), &body)
                    .await
                    .0,
                StatusCode::FORBIDDEN,
            );
        }
        let app = api(
            SCOPE,
            &[RUN_READ],
            vec![],
            FixtureRecords {
                get: true,
                ..Default::default()
            },
        );
        assert_eq!(
            call(&app, Method::GET, &uri(resource), headers(SCOPE), "")
                .await
                .0,
            StatusCode::NOT_FOUND,
        );
        let mut invalid_token = headers(SCOPE);
        invalid_token.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer bad"),
        );
        assert_eq!(
            call(&app, Method::GET, &uri(resource), invalid_token, "")
                .await
                .0,
            StatusCode::UNAUTHORIZED,
        );
        for wrong_scope in [
            Scope {
                tenant: Uuid::from_u128(99),
                ..SCOPE
            },
            Scope {
                organization: Uuid::from_u128(99),
                ..SCOPE
            },
        ] {
            assert_eq!(
                call(&app, Method::GET, &uri(resource), headers(wrong_scope), "")
                    .await
                    .0,
                StatusCode::FORBIDDEN,
            );
        }
    }
}

#[tokio::test]
async fn execution_rejects_granted_foreign_scopes_before_reading_owner_state() {
    let (tenant, organization) = PREVIEW_SCOPE;
    for (tenant, organization) in [(SCOPE.tenant, organization), (tenant, SCOPE.organization)] {
        let scope = Scope {
            tenant,
            organization,
            ..COMPLETER
        };
        let app = routes(Api {
            store: FixtureRecords::default(),
            auth: auth(scope, &[RUN_READ, RUN_RELEASE, RUN_COMPLETE]),
            allowed_scope: PREVIEW_SCOPE,
            observe: Box::new(|_| panic!("unexpected readiness lookup")),
            completion_actors: vec![binding(scope, ActorKind::User)],
        });
        for resource in ["release", "completion"] {
            for method in [Method::GET, Method::POST] {
                assert_eq!(
                    call(&app, method, &uri(resource), headers(scope), "")
                        .await
                        .0,
                    StatusCode::FORBIDDEN,
                );
            }
        }
    }
}

#[tokio::test]
async fn requires_canonical_scope_path_and_command_ids() {
    let app = api(
        SCOPE,
        &[RUN_READ, RUN_RELEASE],
        vec![],
        FixtureRecords::default(),
    );
    let canonical = uri("release");
    for path in [
        canonical.replace(
            &Uuid::from_u128(4).to_string(),
            &Uuid::from_u128(4).simple().to_string(),
        ),
        canonical.replace(&Uuid::from_u128(5).to_string(), &Uuid::nil().to_string()),
        canonical.replace("NM-1100", "nm-1100"),
        canonical.replace("/A/", "/A%2FB/"),
    ] {
        assert_eq!(
            call(&app, Method::GET, &path, headers(SCOPE), "").await.0,
            BAD_REQUEST
        );
    }
    for name in [TENANT_HEADER, ORGANIZATION_HEADER] {
        let mut duplicate = headers(SCOPE);
        duplicate.append(name, duplicate[name].clone());
        assert_eq!(
            call(&app, Method::GET, &canonical, duplicate, "").await.0,
            BAD_REQUEST
        );
        let mut noncanonical = headers(SCOPE);
        noncanonical.insert(
            name,
            HeaderValue::from_static("00000000000000000000000000000001"),
        );
        assert_eq!(
            call(&app, Method::GET, &canonical, noncanonical, "")
                .await
                .0,
            BAD_REQUEST
        );
    }
    let command = Uuid::from_u128(0xabc).to_string().to_ascii_uppercase();
    for malformed in [
        json!({"command_id": command, "expected_plan_id": PLAN}),
        json!({"command_id": Uuid::nil(), "expected_plan_id": PLAN}),
        json!({"command_id": RUN, "expected_plan_id": PLAN, "output_pieces": "10"}),
        json!({"command_id": RUN}),
    ] {
        assert_eq!(
            call(
                &app,
                Method::POST,
                &canonical,
                headers(SCOPE),
                &malformed.to_string()
            )
            .await
            .0,
            BAD_REQUEST,
        );
    }
}

#[tokio::test]
async fn each_command_enforces_its_byte_limit_and_exact_content() {
    let app = routes(Api {
        store: FixtureRecords {
            release: true,
            complete: Some(ActorKind::User),
            ..Default::default()
        },
        auth: auth(SCOPE, &[RUN_READ, RUN_RELEASE]),
        allowed_scope: (SCOPE.tenant, SCOPE.organization),
        observe: Box::new(|request| {
            Box::pin(async move {
                assert_eq!(request.authorization, BEARER);
                assert!(request.authorization.is_sensitive());
                assert_eq!(request.scope.actor, SCOPE.actor);
                assert_eq!(request.scope.tenant, SCOPE.tenant);
                assert_eq!(request.scope.organization, SCOPE.organization);
                assert_eq!(request.run, fixture().0.run);
                let mut observation = fixture().1;
                observation.ready = true;
                observation.inputs[0].held = 20;
                observation.inputs[0].missing = 0;
                Ok(observation)
            })
        }),
        completion_actors: vec![],
    });
    let complete_app = api(
        COMPLETER,
        &[RUN_READ, RUN_COMPLETE],
        vec![binding(COMPLETER, ActorKind::User)],
        FixtureRecords {
            complete: Some(ActorKind::User),
            ..Default::default()
        },
    );
    for (app, resource, scope, limit, mut body, status) in [
        (
            &app,
            "release",
            SCOPE,
            RELEASE_BODY_LIMIT,
            release_body(),
            StatusCode::CREATED,
        ),
        (
            &complete_app,
            "completion",
            COMPLETER,
            COMPLETION_BODY_LIMIT,
            completion_body(RUN, "0").to_string(),
            StatusCode::CONFLICT,
        ),
    ] {
        body.push_str(&" ".repeat(limit - body.len()));
        assert_eq!(body.len(), limit);
        let result = call(app, Method::POST, &uri(resource), headers(scope), &body).await;
        assert_eq!(result.0, status);
        let data: Value = serde_json::from_str(&result.1).unwrap();
        if resource == "release" {
            assert_eq!(
                data,
                json!({
                    "state": "released", "run_id": RUN, "order_id": Uuid::from_u128(4),
                    "line_id": Uuid::from_u128(5), "plan_id": PLAN, "sku": "NM-1100",
                    "revision": "A", "output_pieces": "10", "unit": "EA",
                    "inputs": [{"sku": "NM-ENDPLATE", "revision": null, "pieces": "20"}],
                    "released_at": "2027-01-15T08:00:00Z",
                })
            );
        } else {
            assert_eq!(data, json!({"code": "quantity_variance"}));
        }
        body.push(' ');
        assert_eq!(
            call(app, Method::POST, &uri(resource), headers(scope), &body)
                .await
                .0,
            StatusCode::PAYLOAD_TOO_LARGE,
        );
    }
}

#[tokio::test]
async fn completion_requires_a_reviewed_binding_and_explicit_measurements() {
    let uri = uri("completion");
    let command = completion_body(RUN, "0");
    let mut spoofed = headers(COMPLETER);
    spoofed.insert("x-erp4us-actor-kind", HeaderValue::from_static("user"));
    for bindings in [
        vec![],
        vec![binding(SCOPE, ActorKind::User)],
        vec![binding(
            Scope {
                organization: Uuid::from_u128(99),
                ..COMPLETER
            },
            ActorKind::User,
        )],
        vec![
            binding(COMPLETER, ActorKind::User),
            binding(COMPLETER, ActorKind::Agent),
        ],
    ] {
        let app = api(
            COMPLETER,
            &[RUN_READ, RUN_COMPLETE],
            bindings,
            FixtureRecords::default(),
        );
        assert_eq!(
            call(
                &app,
                Method::POST,
                &uri,
                spoofed.clone(),
                &command.to_string()
            )
            .await
            .0,
            StatusCode::FORBIDDEN,
        );
    }

    let app = api(
        COMPLETER,
        &[RUN_READ, RUN_COMPLETE],
        vec![binding(COMPLETER, ActorKind::Agent)],
        FixtureRecords {
            complete: Some(ActorKind::Agent),
            ..Default::default()
        },
    );
    assert_eq!(
        call(&app, Method::POST, &uri, spoofed, &command.to_string())
            .await
            .0,
        StatusCode::CONFLICT,
    );

    for (key, value) in [
        ("actor_kind", json!("user")),
        ("unit", json!("ea")),
        ("output_pieces", json!(0)),
        ("output_pieces", json!("01")),
        ("output_pieces", json!("+1")),
        ("output_pieces", json!("1000001")),
        ("output_pieces", json!("1\n")),
        ("inputs", json!([{"sku": "NM-ENDPLATE", "pieces": "20"}])),
        (
            "inputs",
            json!([{"sku": "NM-ENDPLATE", "revision": null, "pieces": "20", "units": "EA"}]),
        ),
        (
            "inputs",
            json!([{"sku": "NM-ENDPLATE", "revision": null, "pieces": "20"}, {"sku": "NM-ENDPLATE", "revision": null, "pieces":"21"}]),
        ),
        ("inputs", json!([])),
    ] {
        let mut bad = command.clone();
        bad[key] = value;
        assert_eq!(
            call(
                &app,
                Method::POST,
                &uri,
                headers(COMPLETER),
                &bad.to_string()
            )
            .await
            .0,
            BAD_REQUEST,
            "malformed {key}: {bad}",
        );
    }
}

#[tokio::test]
async fn store_and_readiness_conflicts_have_contract_codes() {
    let cases = [
        (Reject::InputsBlocked.into(), "inputs_blocked"),
        (Reject::PlanChanged.into(), "plan_changed"),
        (
            store::Failure::Readiness(ReadinessFailure::Ineligible).into(),
            "run_ineligible",
        ),
        (Reject::AlreadyReleased.into(), "already_released"),
        (Reject::CommandConflict.into(), "command_conflict"),
        (
            completed::Failure::Rejected(completion::Reject::RunChanged).into(),
            "run_changed",
        ),
        (
            completed::Failure::Rejected(completion::Reject::QuantityVariance).into(),
            "quantity_variance",
        ),
        (
            completed::Failure::AlreadyRecorded.into(),
            "already_recorded",
        ),
        (
            completed::Failure::CommandConflict.into(),
            "command_conflict",
        ),
    ];
    for (rejection, code) in cases {
        let rejection: Rejection = rejection;
        let response = rejection.into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = to_bytes(response.into_body(), 256).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"code": code})
        );
    }
    for (error, status) in [
        (ReadinessFailure::Forbidden, StatusCode::FORBIDDEN),
        (ReadinessFailure::NotFound, StatusCode::NOT_FOUND),
        (ReadinessFailure::Unavailable, UNAVAILABLE),
    ] {
        assert_eq!(
            Rejection::from(store::Failure::Readiness(error))
                .into_response()
                .status(),
            status
        );
    }
}

#[tokio::test]
#[ignore = "requires a dedicated loopback test replica set"]
async fn mongo_http_reopens_original_release_and_completion() {
    let options = fixture_options().await;
    let db = Client::with_options(options)
        .unwrap()
        .default_database()
        .unwrap();
    let release = router(
        completed::Store::open(db.clone()).await.unwrap(),
        auth(SCOPE, &[RUN_READ, RUN_RELEASE]),
        (SCOPE.tenant, SCOPE.organization),
        |_| async {
            let mut observation = fixture().1;
            observation.ready = true;
            observation.inputs[0].held = 20;
            observation.inputs[0].missing = 0;
            Ok(observation)
        },
        vec![],
    );
    let release_uri = uri("release");
    let completion_uri = uri("completion");
    let (status, released) = call(
        &release,
        Method::POST,
        &release_uri,
        headers(SCOPE),
        &release_body(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let run: Uuid = serde_json::from_str::<Value>(&released).unwrap()["run_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let original_release = router(
        completed::Store::open(db.clone()).await.unwrap(),
        auth(SCOPE, &[RUN_READ, RUN_RELEASE]),
        (SCOPE.tenant, SCOPE.organization),
        |_| async { panic!("exact recovery must not invoke the readiness callback") },
        vec![],
    );
    assert_eq!(
        call(
            &original_release,
            Method::POST,
            &release_uri,
            headers(SCOPE),
            &release_body()
        )
        .await,
        (StatusCode::OK, released.clone()),
    );
    assert_eq!(
        call(
            &original_release,
            Method::GET,
            &release_uri,
            headers(SCOPE),
            ""
        )
        .await,
        (StatusCode::OK, released),
    );

    let app = router(
        completed::Store::open(db).await.unwrap(),
        auth(COMPLETER, &[RUN_READ, RUN_COMPLETE]),
        (SCOPE.tenant, SCOPE.organization),
        |_| async { panic!("completion must not invoke readiness") },
        vec![binding(COMPLETER, ActorKind::User)],
    );
    let body = completion_body(run, "10").to_string();
    let (status, recorded) = call(
        &app,
        Method::POST,
        &completion_uri,
        headers(COMPLETER),
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let data: Value = serde_json::from_str(&recorded).unwrap();
    let completion_id = data["completion_id"].as_str().unwrap();
    id(completion_id).unwrap_or_else(|_| panic!("invalid completion ID"));
    assert_eq!(
        data,
        json!({
            "state": "completion_recorded", "completion_id": completion_id, "run_id": run,
            "order_id": Uuid::from_u128(4), "line_id": Uuid::from_u128(5), "plan_id": PLAN,
            "sku": "NM-1100", "revision": "A", "output_pieces": "10", "unit": "EA",
            "inputs": [{"sku": "NM-ENDPLATE", "revision": null, "pieces": "20"}],
            "recorded_at": data["recorded_at"],
        })
    );
    assert!(OffsetDateTime::parse(data["recorded_at"].as_str().unwrap(), &Rfc3339).is_ok());
    assert_eq!(
        call(
            &app,
            Method::POST,
            &completion_uri,
            headers(COMPLETER),
            &body
        )
        .await,
        (StatusCode::OK, recorded.clone()),
    );
    assert_eq!(
        call(&app, Method::GET, &completion_uri, headers(COMPLETER), "").await,
        (StatusCode::OK, recorded),
    );
}
