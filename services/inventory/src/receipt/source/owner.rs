//! Inventory's test-gated HTTP boundary for a new receipt or intent.
//!
//! The caller must select the stored plan and contact the configured trusted
//! Procurement owner. The preview owners must use the same issuer-to-actor
//! binding. A syntactically valid owner response is not proof of that binding.

use super::{PurchaseLine, Reject, Selected, select};
use crate::owner_http;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use erp4us_identity::{Auth, ORGANIZATION_HEADER, Scope, TENANT_HEADER};
use erp4us_owner_http::{AsyncScopedTransport, Scope as OwnerScope};
use erp4us_procurement::{AsyncClient, Error, OwnerError, ReadError};
use uuid::Uuid;

const POST_PERMISSION: &str = "inventory.purchase-receipt.post";
pub(in crate::receipt) const READ_PERMISSION: &str = "inventory.purchase-receipt.read";
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

pub(crate) struct Receiver {
    identity: Scope,
    bearer: HeaderValue,
}

pub(in crate::receipt) fn verified_scope(
    auth: &Auth,
    incoming: &HeaderMap,
    permission: &str,
) -> Result<Scope, StatusCode> {
    let identity = crate::query::authorize(auth, incoming, permission)?;
    for (header, id) in [
        (TENANT_HEADER, identity.tenant),
        (ORGANIZATION_HEADER, identity.organization),
    ] {
        if id.is_nil()
            || incoming.get(header).and_then(|value| value.to_str().ok())
                != Some(id.to_string().as_str())
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    if identity.actor.is_nil() {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(identity)
}

impl Receiver {
    pub(crate) fn verify(auth: &Auth, incoming: &HeaderMap) -> Result<Self, StatusCode> {
        Self::with_permission(auth, incoming, POST_PERMISSION)
    }

    pub(in crate::receipt) fn verify_read(
        auth: &Auth,
        incoming: &HeaderMap,
    ) -> Result<Self, StatusCode> {
        Self::with_permission(auth, incoming, READ_PERMISSION)
    }

    fn with_permission(
        auth: &Auth,
        incoming: &HeaderMap,
        permission: &str,
    ) -> Result<Self, StatusCode> {
        let identity = verified_scope(auth, incoming, permission)?;
        let mut bearer = incoming
            .get(header::AUTHORIZATION)
            .ok_or(StatusCode::UNAUTHORIZED)?
            .clone();
        bearer.set_sensitive(true);
        Ok(Self { identity, bearer })
    }

    pub(crate) fn scope(&self) -> Scope {
        self.identity
    }

    fn owner_scope(&self) -> OwnerScope {
        OwnerScope {
            tenant_id: self.identity.tenant,
            organization_id: self.identity.organization,
        }
    }

    /// The future runtime caller must pass the fixed Compose peer selected by
    /// the operator, never an origin from the request. There is no redirect.
    pub(in crate::receipt) async fn fetch(
        &self,
        address: &str,
        plan: Uuid,
        purchase: PurchaseLine,
    ) -> Result<Selected, StatusCode> {
        if plan.is_nil() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let peer = owner_http::peer(address, "procurement")?;
        let transport = AsyncScopedTransport::new(self.owner_scope(), |scope, request, cap| {
            peer.send(&self.bearer, scope, request, cap, &[200])
        });
        let source = AsyncClient::with_transport(transport)
            .receipt_source(plan)
            .await
            .map_err(|error| match error {
                Error::Read(ReadError::Owner(OwnerError::Forbidden)) => StatusCode::FORBIDDEN,
                Error::Read(ReadError::Owner(OwnerError::NotFound)) => StatusCode::NOT_FOUND,
                // Inventory already authenticated the bearer. An owner 401 is a dependency failure.
                _ => UNAVAILABLE,
            })?;
        select(self.identity, purchase, &source).map_err(|reject| match reject {
            Reject::NotFound => StatusCode::NOT_FOUND,
            _ => UNAVAILABLE,
        })
    }

    #[cfg(test)]
    pub(crate) async fn fetch_exact(
        &self,
        port: u16,
        order: Uuid,
    ) -> Result<axum::body::Bytes, StatusCode> {
        use erp4us_owner_http::{Method, Request};
        if order.is_nil() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let peer = owner_http::peer(&format!("127.0.0.1:{port}"), "procurement")?;
        let reply = peer
            .send(
                &self.bearer,
                self.owner_scope(),
                Request {
                    method: Method::Get,
                    path: format!("/v3/procurement/purchase-orders/{order}/receipt-source"),
                    query: None,
                    body: None,
                },
                16 * 1024,
                &[200],
            )
            .await
            .map_err(|_| UNAVAILABLE)?;
        match reply.response.status {
            200 if reply
                .metadata
                .content_type
                .first()
                .is_some_and(|value| value == b"application/json")
                && reply
                    .metadata
                    .cache_control
                    .first()
                    .is_some_and(|value| value == b"no-store") =>
            {
                Ok(reply.response.body.into())
            }
            403 => Err(StatusCode::FORBIDDEN),
            404 => Err(StatusCode::NOT_FOUND),
            _ => Err(UNAVAILABLE),
        }
    }
}

#[cfg(test)]
#[path = "../../../../../tests/integration/receipt_identity.rs"]
mod receipt_identity;

#[cfg(test)]
pub(in crate::receipt) mod tests {
    use super::{receipt_identity::*, *};
    use axum::{Json, Router, body::Body, http::Response, routing::get};
    use serde_json::json;
    use std::fs;
    use tokio::{net::TcpListener, task::JoinSet, time::timeout};

    const TENANT: Uuid = Uuid::from_u128(101);
    const ORG: Uuid = Uuid::from_u128(102);
    const ACTOR: Uuid = Uuid::from_u128(103);
    const PLAN: Uuid = Uuid::from_u128(104);
    const PAIR: PurchaseLine = PurchaseLine {
        order: Uuid::from_u128(105),
        line: Uuid::from_u128(106),
    };
    const SOURCE_PERMISSION: &str = "procurement.purchase-order.receipt-source.read";

    const SCOPE: Scope = Scope {
        tenant: TENANT,
        organization: ORG,
        actor: ACTOR,
    };

    pub(crate) fn fixture_auth(scope: Scope, audience: Option<&str>, permissions: &[&str]) -> Auth {
        let folder = std::env::temp_dir().join(format!("inventory-owned-auth-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let policy = folder.join("policy.json");
        let jwks = folder.join("jwks.json");
        let config = json!({
            "issuer": ISSUER,
            "audience": audience.unwrap_or(AUDIENCE),
            "principals": {(SUBJECT): {
                "actor_id": scope.actor,
                "grants": [{
                    "tenant_id": scope.tenant, "organization_id": scope.organization,
                    "permissions": permissions,
                }]
            }}
        });
        fs::write(&policy, config.to_string()).unwrap();
        fs::write(&jwks, JWKS).unwrap();
        let auth = Auth::load(policy.to_str().unwrap(), jwks.to_str().unwrap());
        fs::remove_file(policy).unwrap();
        fs::remove_file(jwks).unwrap();
        fs::remove_dir(folder).unwrap();
        auth.unwrap()
    }

    pub(crate) fn fixture_headers(scope: Scope) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static(BEARER));
        headers.insert(TENANT_HEADER, scope.tenant.to_string().parse().unwrap());
        headers.insert(
            ORGANIZATION_HEADER,
            scope.organization.to_string().parse().unwrap(),
        );
        headers
    }

    fn owner_auth(audience: &str, permissions: &[&str]) -> Auth {
        fixture_auth(SCOPE, Some(audience), permissions)
    }

    fn headers() -> HeaderMap {
        fixture_headers(SCOPE)
    }

    #[test]
    fn does_not_prepare_an_owner_request_without_current_inventory_permission() {
        let inventory = owner_auth(AUDIENCE, &[POST_PERMISSION]);
        let no_post = owner_auth(AUDIENCE, &[SOURCE_PERMISSION]);
        let mut foreign = headers();
        foreign.insert(ORGANIZATION_HEADER, PLAN.to_string().parse().unwrap());
        let mut duplicate = headers();
        duplicate.append(header::AUTHORIZATION, HeaderValue::from_static(BEARER));
        let mut absent = headers();
        absent.remove(header::AUTHORIZATION);
        let mut noncanonical = headers();
        noncanonical.insert(TENANT_HEADER, TENANT.simple().to_string().parse().unwrap());
        let mut foreign_tenant = headers();
        foreign_tenant.insert(TENANT_HEADER, PLAN.to_string().parse().unwrap());
        for (policy, incoming, expected) in [
            (&no_post, headers(), StatusCode::FORBIDDEN),
            (&inventory, foreign, StatusCode::FORBIDDEN),
            (&inventory, foreign_tenant, StatusCode::FORBIDDEN),
            (&inventory, duplicate, StatusCode::UNAUTHORIZED),
            (&inventory, absent, StatusCode::UNAUTHORIZED),
            (&inventory, noncanonical, StatusCode::BAD_REQUEST),
        ] {
            assert_eq!(Receiver::verify(policy, &incoming).err(), Some(expected));
        }
    }

    #[test]
    fn checkpoint_requires_read_permission() {
        let reader = owner_auth(AUDIENCE, &[READ_PERMISSION]);
        let writer = owner_auth(AUDIENCE, &[POST_PERMISSION]);
        assert!(Receiver::verify_read(&reader, &headers()).is_ok());
        assert_eq!(
            Receiver::verify_read(&writer, &headers()).err(),
            Some(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            Receiver::verify(&reader, &headers()).err(),
            Some(StatusCode::FORBIDDEN)
        );
    }

    fn source_path() -> String {
        format!("/v1/procurement/proposals/by-plan/{PLAN}/purchase-orders/receipt-source")
    }

    fn source_document() -> serde_json::Value {
        json!({
            "plan_id": PLAN, "lines": [{
                "purchase_order_id": PAIR.order, "purchase_line_id": PAIR.line,
                "sku": "NM-ENDPLATE", "revision": null, "unit": "EA", "ordered_pieces": "12"
            }]
        })
    }

    #[tokio::test]
    async fn fails_closed_on_invalid_v1_metadata_body_or_owner_status() {
        use erp4us_procurement::RECEIPT_SOURCE_MAX_BYTES;

        let auth = owner_auth(AUDIENCE, &[POST_PERMISSION]);
        let receiver = Receiver::verify(&auth, &headers()).unwrap();
        let data = serde_json::to_vec(&source_document()).unwrap();
        for (status, mime, cache, body, expected) in [
            (
                StatusCode::OK,
                "text/html",
                &["no-store"][..],
                data.clone(),
                UNAVAILABLE,
            ),
            (
                StatusCode::OK,
                "application/json",
                &[],
                data.clone(),
                UNAVAILABLE,
            ),
            (
                StatusCode::OK,
                "application/json",
                &["private"],
                data.clone(),
                UNAVAILABLE,
            ),
            (
                StatusCode::OK,
                "application/json",
                &["no-store", "no-store"],
                data.clone(),
                UNAVAILABLE,
            ),
            (
                StatusCode::OK,
                "application/json",
                &["no-store"],
                vec![0; RECEIPT_SOURCE_MAX_BYTES + 1],
                UNAVAILABLE,
            ),
            (
                StatusCode::OK,
                "application/json",
                &["no-store"],
                b"{}".to_vec(),
                UNAVAILABLE,
            ),
            (
                StatusCode::TEMPORARY_REDIRECT,
                "application/json",
                &[],
                data,
                UNAVAILABLE,
            ),
            (
                StatusCode::UNAUTHORIZED,
                "application/json",
                &[],
                vec![],
                UNAVAILABLE,
            ),
            (
                StatusCode::FORBIDDEN,
                "application/json",
                &[],
                vec![],
                StatusCode::FORBIDDEN,
            ),
            (
                StatusCode::NOT_FOUND,
                "application/json",
                &[],
                vec![],
                StatusCode::NOT_FOUND,
            ),
        ] {
            let app = Router::new().route(
                &source_path(),
                get(move || {
                    let body = body.clone();
                    async move {
                        let mut reply = Response::builder()
                            .status(status)
                            .header(header::CONTENT_TYPE, mime);
                        for value in cache {
                            reply = reply.header(header::CACHE_CONTROL, *value);
                        }
                        reply.body(Body::from(body)).unwrap()
                    }
                }),
            );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let mut tasks = JoinSet::new();
            tasks.spawn(async { axum::serve(listener, app).await });
            assert_eq!(
                receiver
                    .fetch(&address.to_string(), PLAN, PAIR)
                    .await
                    .unwrap_err(),
                expected
            );
            tasks.shutdown().await;
        }
    }

    #[tokio::test]
    async fn exchanges_only_the_receipt_source_over_http_and_fails_closed_on_disconnect() {
        let inventory = owner_auth(AUDIENCE, &[POST_PERMISSION]);
        let procurement = owner_auth(AUDIENCE, &[SOURCE_PERMISSION]);
        let mut incoming = headers();
        incoming.insert("x-actor-id", HeaderValue::from_static("untrusted"));
        incoming.insert(header::HOST, HeaderValue::from_static("untrusted.invalid"));
        incoming.insert(header::COOKIE, HeaderValue::from_static("untrusted"));
        let receiver = Receiver::verify(&inventory, &incoming).unwrap();
        let expected = receiver.identity;
        let app = Router::new().route(
            &source_path(),
            get(move |headers: HeaderMap| async move {
                assert_eq!(headers.get(header::AUTHORIZATION).unwrap(), BEARER);
                assert!(!headers.contains_key("x-actor-id"));
                assert!(!headers.contains_key(header::COOKIE));
                let actor = crate::query::authorize(&procurement, &headers, SOURCE_PERMISSION)?;
                if actor.actor != expected.actor
                    || actor.tenant != expected.tenant
                    || actor.organization != expected.organization
                    || headers.get(header::HOST) != Some(&HeaderValue::from_static("procurement"))
                {
                    return Err(StatusCode::FORBIDDEN);
                }
                Ok((
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(source_document()),
                ))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut tasks = JoinSet::new();
        tasks.spawn(async { axum::serve(listener, app).await });
        let source = receiver
            .fetch(&address.to_string(), PLAN, PAIR)
            .await
            .unwrap();
        assert_eq!(source.as_issued().actor, ACTOR);
        assert_eq!(source.as_issued().purchase, PAIR);
        assert_eq!(source.as_issued().ordered, 12);
        tasks.shutdown().await;

        // The fixture accepts one connection but disconnects before replying.
        let disconnected = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = disconnected.local_addr().unwrap().to_string();
        let owner = async {
            drop(
                timeout(owner_http::OWNER_TIMEOUT, disconnected.accept())
                    .await
                    .unwrap()
                    .unwrap(),
            )
        };
        let (result, ()) = tokio::join!(receiver.fetch(&address, PLAN, PAIR), owner);
        assert_eq!(result.unwrap_err(), UNAVAILABLE);
    }
}
