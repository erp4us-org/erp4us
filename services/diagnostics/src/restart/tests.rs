use super::*;
use axum::body::Body;
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::fs;
use tokio::net::{TcpListener, TcpStream};

#[path = "../../../../tests/integration/receipt_identity.rs"]
mod identity_fixture;
use identity_fixture::{AUDIENCE, BEARER, ISSUER, JWKS, SUBJECT};

const ACTOR: Uuid = Uuid::from_u128(1);
const OTHER_ACTOR: Uuid = Uuid::from_u128(2);
const TARGET: Target = Target {
    deployment_id: Uuid::from_u128(3),
    service_id: ServiceId::Manufacturing,
};
const INITIAL: Snapshot = Snapshot {
    revision: Uuid::from_u128(4),
    state: RuntimeState::Running,
};

#[derive(Clone)]
struct TestHost(Arc<Mutex<TestRuntime>>);

struct TestRuntime {
    snapshot: Snapshot,
    online: bool,
    readiness_after_restart: bool,
    restart_count: u128,
}

impl TestHost {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(TestRuntime {
            snapshot: INITIAL,
            online: true,
            readiness_after_restart: true,
            restart_count: 0,
        })))
    }

    fn boundary(&self) -> Boundary {
        Boundary::new(Some(TARGET.deployment_id), self.clone())
    }
}

impl Host for TestHost {
    fn snapshot(&self, target: Target) -> BoxFuture<'_, Result<Snapshot, Reason>> {
        async move {
            assert_eq!(target, TARGET);
            let runtime = self.0.lock().unwrap();
            runtime
                .online
                .then_some(runtime.snapshot)
                .ok_or(Reason::HostUnavailable)
        }
        .boxed()
    }

    fn compare_and_restart(
        &self,
        actor: Uuid,
        preview: Preview,
    ) -> BoxFuture<'_, Result<(), Reason>> {
        async move {
            assert_eq!(actor, ACTOR);
            assert_eq!(preview.target, TARGET);
            let mut runtime = self.0.lock().unwrap();
            if !runtime.online {
                return Err(Reason::HostUnavailable);
            }
            if runtime.snapshot != preview.snapshot
                || unix_ms().unwrap() >= preview.expires_at_unix_ms
            {
                return Err(Reason::StateChanged);
            }
            runtime.restart_count += 1;
            runtime.snapshot.revision =
                Uuid::from_u128(INITIAL.revision.as_u128() + runtime.restart_count);
            if runtime.readiness_after_restart {
                runtime.snapshot.state = RuntimeState::Running;
                Ok(())
            } else {
                runtime.snapshot.state = RuntimeState::Exited;
                Err(Reason::RecoveryRequired)
            }
        }
        .boxed()
    }
}

fn confirmation(preview: Preview) -> Confirmation {
    Confirmation {
        preview_id: preview.preview_id,
        target: preview.target,
        confirm_restart: true,
    }
}

#[tokio::test]
async fn confirmation_is_one_use_and_bound_to_actor_and_deployment() {
    let host = TestHost::new();
    let boundary = host.boundary();
    let preview = boundary.preview(ACTOR, TARGET).await.unwrap();
    assert_eq!(preview.snapshot, INITIAL);
    assert_eq!(host.0.lock().unwrap().restart_count, 0);
    let request = confirmation(preview);
    assert_eq!(
        boundary.execute(OTHER_ACTOR, request).await,
        Reason::PreviewGone
    );
    assert_eq!(
        boundary
            .execute(
                ACTOR,
                Confirmation {
                    target: Target {
                        deployment_id: OTHER_ACTOR,
                        ..TARGET
                    },
                    ..request
                }
            )
            .await,
        Reason::TargetDenied
    );
    assert_eq!(
        boundary
            .execute(
                ACTOR,
                Confirmation {
                    confirm_restart: false,
                    ..request
                }
            )
            .await,
        Reason::ConfirmationRequired
    );
    assert_eq!(host.0.lock().unwrap().restart_count, 0);

    let (first, second) = tokio::join!(
        boundary.execute(ACTOR, request),
        boundary.execute(ACTOR, request)
    );
    assert_eq!(first, Reason::RestartVerified);
    assert_eq!(second, Reason::RestartVerified);
    assert_eq!(host.0.lock().unwrap().restart_count, 1);
    {
        let mut plans = boundary.plans.lock().unwrap();
        plans.get_mut(&request.preview_id).unwrap().issued -= VALIDITY;
    }
    assert_eq!(
        boundary.execute(ACTOR, request).await,
        Reason::RestartVerified
    );
    {
        let mut plans = boundary.plans.lock().unwrap();
        plans.get_mut(&request.preview_id).unwrap().issued -= RETENTION;
    }
    assert_eq!(boundary.execute(ACTOR, request).await, Reason::PreviewGone);
    assert_eq!(
        host.boundary().execute(ACTOR, request).await,
        Reason::PreviewGone
    );
}

#[tokio::test]
async fn state_revision_and_expiry_are_each_checked_before_mutation() {
    let host = TestHost::new();
    let boundary = host.boundary();
    for changed in [
        Snapshot {
            state: RuntimeState::Exited,
            ..INITIAL
        },
        Snapshot {
            revision: Uuid::from_u128(42),
            ..INITIAL
        },
    ] {
        host.0.lock().unwrap().snapshot = INITIAL;
        let request = confirmation(boundary.preview(ACTOR, TARGET).await.unwrap());
        host.0.lock().unwrap().snapshot = changed;
        assert_eq!(boundary.execute(ACTOR, request).await, Reason::StateChanged);
        host.0.lock().unwrap().snapshot = INITIAL;
        assert_eq!(boundary.execute(ACTOR, request).await, Reason::StateChanged);
    }

    let request = confirmation(boundary.preview(ACTOR, TARGET).await.unwrap());
    boundary
        .plans
        .lock()
        .unwrap()
        .get_mut(&request.preview_id)
        .unwrap()
        .issued -= VALIDITY;
    assert_eq!(boundary.execute(ACTOR, request).await, Reason::PreviewGone);
    assert_eq!(host.0.lock().unwrap().restart_count, 0);
}

#[tokio::test]
async fn outage_and_failed_readiness_require_a_new_preview_after_recovery() {
    let host = TestHost::new();
    let boundary = host.boundary();
    let before_outage = confirmation(boundary.preview(ACTOR, TARGET).await.unwrap());
    host.0.lock().unwrap().online = false;
    assert_eq!(
        boundary.preview(ACTOR, TARGET).await.unwrap_err(),
        Reason::HostUnavailable
    );
    assert_eq!(
        boundary.execute(ACTOR, before_outage).await,
        Reason::HostUnavailable
    );
    {
        let mut runtime = host.0.lock().unwrap();
        runtime.online = true;
        runtime.readiness_after_restart = false;
    }
    assert_eq!(
        boundary.execute(ACTOR, before_outage).await,
        Reason::HostUnavailable
    );
    assert_eq!(host.0.lock().unwrap().restart_count, 0);

    let before_failure = confirmation(boundary.preview(ACTOR, TARGET).await.unwrap());
    assert_eq!(
        boundary.execute(ACTOR, before_failure).await,
        Reason::RecoveryRequired
    );
    host.0.lock().unwrap().readiness_after_restart = true;
    assert_eq!(
        boundary.execute(ACTOR, before_failure).await,
        Reason::RecoveryRequired
    );
    let recovery = boundary.preview(ACTOR, TARGET).await.unwrap();
    assert_eq!(recovery.snapshot.state, RuntimeState::Exited);
    assert_eq!(
        boundary.execute(ACTOR, confirmation(recovery)).await,
        Reason::RestartVerified
    );
    assert_eq!(host.0.lock().unwrap().restart_count, 2);
}

fn auth(platform_grants: &[&str], business_grants: &[&str]) -> Auth {
    let directory = std::env::temp_dir().join(format!("diagnostics-restart-{}", Uuid::new_v4()));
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
                "actor_id": ACTOR,
                "platform_permissions": platform_grants,
                "grants": [{
                    "tenant_id": Uuid::from_u128(51),
                    "organization_id": Uuid::from_u128(52),
                    "permissions": business_grants
                }]
            }}
        })
        .to_string(),
    )
    .unwrap();
    let auth = Auth::load(policy.to_str().unwrap(), jwks.to_str().unwrap()).unwrap();
    fs::remove_file(policy).unwrap();
    fs::remove_file(jwks).unwrap();
    fs::remove_dir(directory).unwrap();
    auth
}

async fn call(
    router: Router,
    path: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Value,
) -> (StatusCode, Value) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move { axum::serve(listener, router).await.unwrap() });
    let socket = TcpStream::connect(address).await.unwrap();
    let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .unwrap();
    tasks.spawn(async move { connection.await.unwrap() });
    let mut request = hyper::Request::post(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, token);
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = client
        .send_request(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

const PREVIEW: &str = "/v1/admin/service-restarts:preview";
const EXECUTE: &str = "/v1/admin/service-restarts:execute";

fn disabled_router(auth: Auth, deployment: Option<Uuid>) -> Router {
    router(auth, Boundary::new(deployment, host::LocalHost::default()))
}

#[tokio::test]
async fn server_checks_grant_target_and_selectors_and_fails_closed_without_a_host() {
    let operator = disabled_router(auth(&[PERMISSION], &[]), Some(TARGET.deployment_id));
    let observer = disabled_router(
        auth(
            &[
                "platform.health.read",
                "platform.runtime.read",
                "platform.logs.read",
            ],
            &[],
        ),
        Some(TARGET.deployment_id),
    );
    // Even the exact permission string in tenant scope confers no platform authority.
    let company_admin = disabled_router(
        auth(&[], &["tenant.admin", PERMISSION]),
        Some(TARGET.deployment_id),
    );
    let business = disabled_router(
        auth(&[], &["procurement.proposal.read"]),
        Some(TARGET.deployment_id),
    );
    let target = json!(TARGET);
    for path in [PREVIEW, EXECUTE] {
        assert_eq!(
            call(operator.clone(), path, None, &[], Value::Null).await.0,
            StatusCode::UNAUTHORIZED
        );
        for denied in [&observer, &company_admin, &business] {
            assert_eq!(
                call(denied.clone(), path, Some(BEARER), &[], Value::Null)
                    .await
                    .0,
                StatusCode::FORBIDDEN
            );
        }
    }
    for selector in [TENANT_HEADER, ORGANIZATION_HEADER] {
        assert_eq!(
            call(
                operator.clone(),
                PREVIEW,
                Some(BEARER),
                &[(selector, "foreign-scope")],
                target.clone()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let foreign = json!(Target {
        deployment_id: OTHER_ACTOR,
        ..TARGET
    });
    assert_eq!(
        call(operator.clone(), PREVIEW, Some(BEARER), &[], foreign)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let invalid =
        json!({"deployment_id": TARGET.deployment_id, "service_id": "synthetic-raw-canary"});
    assert_eq!(
        call(operator.clone(), PREVIEW, Some(BEARER), &[], invalid).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"state": "not_started", "reason": "invalid_request"}),
        )
    );
    assert_eq!(
        call(operator.clone(), PREVIEW, Some(BEARER), &[], target.clone()).await,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"state": "not_started", "reason": "host_unavailable"}),
        )
    );
    assert_eq!(
        call(
            operator,
            EXECUTE,
            Some(BEARER),
            &[],
            json!({
                "target": target, "preview_id": Uuid::new_v4(), "confirm_restart": true,
            })
        )
        .await,
        (
            StatusCode::GONE,
            json!({"state": "not_started", "reason": "preview_gone"}),
        )
    );
}

#[cfg(target_os = "linux")]
mod socket_fixture;

#[tokio::test]
async fn authorized_http_preview_and_execution_use_the_exact_test_plan() {
    let host = TestHost::new();
    let router = router(auth(&[PERMISSION], &[]), host.boundary());
    let (status, preview) = call(router.clone(), PREVIEW, Some(BEARER), &[], json!(TARGET)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["target"], json!(TARGET));
    assert_eq!(preview["snapshot"], json!(INITIAL));
    assert!(preview["expires_at_unix_ms"].as_u64().unwrap() > unix_ms().unwrap());
    let request =
        json!({"target": TARGET, "preview_id": preview["preview_id"], "confirm_restart": true});
    let mut invalid = request.clone();
    invalid["command"] = json!("synthetic-payload-canary");
    assert_eq!(
        call(router.clone(), EXECUTE, Some(BEARER), &[], invalid).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"state": "not_started", "reason": "invalid_request"}),
        )
    );
    assert_eq!(host.0.lock().unwrap().restart_count, 0);
    for _ in 0..2 {
        assert_eq!(
            call(router.clone(), EXECUTE, Some(BEARER), &[], request.clone()).await,
            (
                StatusCode::OK,
                json!({"state": "restarted", "reason": "restart_verified"}),
            )
        );
    }
    assert_eq!(host.0.lock().unwrap().restart_count, 1);
}
