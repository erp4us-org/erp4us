//! Procurement's status mapping for scoped, bounded owner reads.
use crate::Scope;
use axum::http::HeaderValue;
use erp4us_owner_http::{Method, Request, Scope as OwnerScope, hyper_transport::Peer};
use serde_json::Value;
use std::time::Duration;

pub(super) const OWNER_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Invalid,
    Unauthenticated,
    Forbidden,
    Unavailable,
}

pub(super) async fn get(
    owner: &str,
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
    query: Option<Value>,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, Failure> {
    let peer = Peer::new(owner, owner, OWNER_TIMEOUT).map_err(|_| Failure::Unavailable)?;
    get_from(&peer, bearer, scope, path, query, max_bytes).await
}

pub(super) async fn get_from(
    peer: &Peer,
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
    query: Option<Value>,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, Failure> {
    let scope = OwnerScope {
        tenant_id: scope.tenant_id,
        organization_id: scope.organization_id,
    };
    let request = Request {
        method: Method::Get,
        path,
        query,
        body: None,
    };
    let reply = peer
        .send(bearer, scope, request, max_bytes, &[200])
        .await
        .map_err(|_| Failure::Unavailable)?;
    match reply.response.status {
        200 => {
            reply
                .metadata
                .require_json()
                .and_then(|()| reply.metadata.require_no_store())
                .map_err(|_| Failure::Unavailable)?;
            Ok(Some(reply.response.body))
        }
        404 => Ok(None),
        401 => Err(Failure::Unauthenticated),
        403 => Err(Failure::Forbidden),
        _ => Err(Failure::Unavailable),
    }
}

/// A file an owner serves as a download: one of `media_types`, never cached.
pub(super) async fn get_file_from(
    peer: &Peer,
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
    media_types: &[&str],
    max_bytes: usize,
) -> Result<Option<(String, Vec<u8>)>, Failure> {
    let scope = OwnerScope {
        tenant_id: scope.tenant_id,
        organization_id: scope.organization_id,
    };
    let request = Request {
        method: Method::Get,
        path,
        query: None,
        body: None,
    };
    let reply = peer
        .send(bearer, scope, request, max_bytes, &[200])
        .await
        .map_err(|_| Failure::Unavailable)?;
    match reply.response.status {
        200 => {
            reply
                .metadata
                .require_no_store()
                .map_err(|_| Failure::Unavailable)?;
            let media_type = match reply.metadata.content_type.as_slice() {
                [value] => media_types
                    .iter()
                    .find(|media_type| value.as_slice() == media_type.as_bytes())
                    .ok_or(Failure::Unavailable)?,
                _ => return Err(Failure::Unavailable),
            };
            Ok(Some(((*media_type).to_owned(), reply.response.body)))
        }
        404 => Ok(None),
        401 => Err(Failure::Unauthenticated),
        403 => Err(Failure::Forbidden),
        _ => Err(Failure::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::{OriginalUri, Path},
        http::{HeaderMap, StatusCode, header},
        response::IntoResponse,
        routing::get as route_get,
    };
    use erp4us_identity::{ORGANIZATION_HEADER, TENANT_HEADER};
    use serde_json::json;
    use std::future::pending;
    use tokio::{net::TcpListener, task::JoinSet};
    use uuid::Uuid;

    #[tokio::test]
    async fn scoped_get_preserves_query_and_rejects_bad_owner_responses() {
        let scope = Scope {
            tenant_id: Uuid::from_u128(1),
            organization_id: Uuid::from_u128(2),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = listener.local_addr().unwrap().to_string();
        let host = peer.clone();
        let router = Router::new().route(
            "/{case}",
            route_get(
                move |Path(case): Path<String>,
                      OriginalUri(uri): OriginalUri,
                      headers: HeaderMap| {
                    let host = host.clone();
                    async move {
                        assert_eq!(headers[header::HOST], host);
                        assert_eq!(headers[header::AUTHORIZATION], "Bearer synthetic-caller");
                        assert_eq!(headers[TENANT_HEADER], scope.tenant_id.to_string());
                        assert_eq!(
                            headers[ORGANIZATION_HEADER],
                            scope.organization_id.to_string()
                        );
                        assert_eq!(uri.query(), Some("name=Socket+%2B+M12+%26+1%2F2"));
                        let mut reply = (
                            StatusCode::OK,
                            [
                                (header::CONTENT_TYPE, "application/json"),
                                (header::CACHE_CONTROL, "no-store"),
                            ],
                            "{}",
                        )
                            .into_response();
                        match case.as_str() {
                            "ok" => reply,
                            "duplicate-content-type" => {
                                reply.headers_mut().append(
                                    header::CONTENT_TYPE,
                                    HeaderValue::from_static("application/json"),
                                );
                                reply
                            }
                            "cacheable" => {
                                reply.headers_mut().insert(
                                    header::CACHE_CONTROL,
                                    HeaderValue::from_static("public"),
                                );
                                reply
                            }
                            "oversized" => (
                                [
                                    (header::CONTENT_TYPE, "application/json"),
                                    (header::CACHE_CONTROL, "no-store"),
                                ],
                                "[1,2,3,4,5]",
                            )
                                .into_response(),
                            "404" => (StatusCode::NOT_FOUND, "a missing body larger than the cap")
                                .into_response(),
                            "401" => StatusCode::UNAUTHORIZED.into_response(),
                            "403" => StatusCode::FORBIDDEN.into_response(),
                            "redirect" => (
                                StatusCode::TEMPORARY_REDIRECT,
                                [(header::LOCATION, "/ok?name=Socket+%2B+M12+%26+1%2F2")],
                            )
                                .into_response(),
                            "stall" => pending().await,
                            _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        }
                    }
                },
            ),
        );
        let mut tasks = JoinSet::new();
        tasks.spawn(async move { axum::serve(listener, router).await.unwrap() });
        for (case, expected) in [
            ("ok", Ok(Some(b"{}".to_vec()))),
            ("404", Ok(None)),
            ("401", Err(Failure::Unauthenticated)),
            ("403", Err(Failure::Forbidden)),
            ("duplicate-content-type", Err(Failure::Unavailable)),
            ("cacheable", Err(Failure::Unavailable)),
            ("oversized", Err(Failure::Unavailable)),
            ("redirect", Err(Failure::Unavailable)),
            ("503", Err(Failure::Unavailable)),
            ("stall", Err(Failure::Unavailable)),
        ] {
            let result = tokio::time::timeout(
                OWNER_TIMEOUT + Duration::from_secs(2),
                get(
                    &peer,
                    &HeaderValue::from_static("Bearer synthetic-caller"),
                    scope,
                    format!("/{case}"),
                    Some(json!({"name": "Socket + M12 & 1/2"})),
                    8,
                ),
            )
            .await
            .expect("owner transport did not enforce its own deadline");
            assert_eq!(result, expected, "{case}");
        }
        tasks.shutdown().await;
    }
}
