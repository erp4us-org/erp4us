//! Resolve sales references through the owners' published, scoped HTTP APIs.
use crate::domain::{CreateDraft, Customer, Product};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use erp4us_identity::Scope;
use erp4us_owner_http::{
    Method, Request, Scope as OwnerScope,
    hyper_transport::{JsonResponseError, Peer, check_no_store_json_response},
};
use erp4us_partner_catalog::{Partner, partner_path};
use serde::de::DeserializeOwned;
use std::time::Duration;

const OWNER_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

pub(crate) async fn resolve(
    headers: &HeaderMap,
    scope: Scope,
    draft: &CreateDraft,
) -> Result<(Customer, Product), StatusCode> {
    let (customer, products) = snapshots(headers, scope, draft.customer_id).await?;
    let product = products
        .into_iter()
        .find(|product| product.sku == draft.sku && product.revision == draft.product_revision)
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok((customer, product))
}

pub(crate) async fn snapshots(
    headers: &HeaderMap,
    scope: Scope,
    customer_id: uuid::Uuid,
) -> Result<(Customer, Vec<Product>), StatusCode> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let scope = OwnerScope {
        tenant_id: scope.tenant,
        organization_id: scope.organization,
    };
    let (partner, products) = tokio::try_join!(
        get::<Partner>(
            "master-data:8080",
            "master-data",
            partner_path(customer_id),
            bearer,
            scope,
        ),
        get::<Vec<Product>>(
            "manufacturing:8090",
            "manufacturing",
            "/v1/manufacturing/products".into(),
            bearer,
            scope,
        )
    )?;
    if partner.tenant_id != scope.tenant_id
        || partner.organization_id != scope.organization_id
        || partner.schema_version != 1
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let customer =
        Customer::from_partner(partner, customer_id).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok((customer, products))
}

/// The catalog products with their current sales prices.
pub(crate) async fn products(
    headers: &HeaderMap,
    scope: Scope,
) -> Result<Vec<Product>, StatusCode> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    get::<Vec<Product>>(
        "manufacturing:8090",
        "manufacturing",
        "/v1/manufacturing/products".into(),
        bearer,
        OwnerScope {
            tenant_id: scope.tenant,
            organization_id: scope.organization,
        },
    )
    .await
}

async fn get<T: DeserializeOwned>(
    address: &str,
    host: &str,
    path: String,
    bearer: &HeaderValue,
    scope: OwnerScope,
) -> Result<T, StatusCode> {
    let peer =
        Peer::new(address, host, OWNER_TIMEOUT).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let request = Request {
        method: Method::Get,
        path,
        query: None,
        body: None,
    };
    let result = peer
        .send(bearer, scope, request, MAX_RESPONSE_BYTES, &[200])
        .await;
    check_no_store_json_response(result, MAX_RESPONSE_BYTES, &[200]).map_err(|error| match error {
        JsonResponseError::Status(401) => StatusCode::UNAUTHORIZED,
        JsonResponseError::Status(403) => StatusCode::FORBIDDEN,
        JsonResponseError::Status(404) => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing};
    use erp4us_identity::{ORGANIZATION_HEADER, TENANT_HEADER};
    use tokio::{net::TcpListener, task::JoinSet};
    use uuid::Uuid;

    #[tokio::test]
    async fn catalog_get_preserves_scope_status_mapping_and_response_bounds() {
        let scope = OwnerScope {
            tenant_id: Uuid::from_u128(1),
            organization_id: Uuid::from_u128(2),
        };
        let bearer = HeaderValue::from_static("Bearer synthetic-caller");
        let path = "/v1/manufacturing/products";
        let unavailable = Err(StatusCode::SERVICE_UNAVAILABLE);
        for (case, status, expected) in [
            ("at limit", StatusCode::OK, Ok(true)),
            ("duplicate content type", StatusCode::OK, unavailable),
            ("cacheable", StatusCode::OK, unavailable),
            ("invalid JSON", StatusCode::OK, unavailable),
            ("oversize", StatusCode::OK, unavailable),
            (
                "unauthenticated",
                StatusCode::UNAUTHORIZED,
                Err(StatusCode::UNAUTHORIZED),
            ),
            ("denied", StatusCode::FORBIDDEN, Err(StatusCode::FORBIDDEN)),
            (
                "missing",
                StatusCode::NOT_FOUND,
                Err(StatusCode::UNPROCESSABLE_ENTITY),
            ),
            ("conflict", StatusCode::CONFLICT, unavailable),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let app = Router::new().route(
                path,
                routing::get(move |headers: HeaderMap| async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer synthetic-caller");
                    assert_eq!(headers[TENANT_HEADER], scope.tenant_id.to_string());
                    assert_eq!(
                        headers[ORGANIZATION_HEADER],
                        scope.organization_id.to_string()
                    );
                    // Non-200 replies have no JSON metadata and exceed the body cap.
                    if status != StatusCode::OK {
                        return (status, HeaderMap::new(), " ".repeat(64 * 1024 + 1));
                    }
                    let mut metadata = HeaderMap::new();
                    metadata.insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    );
                    metadata.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    let body = match case {
                        "at limit" => format!("true{}", " ".repeat(64 * 1024 - 4)),
                        "oversize" => format!("true{}", " ".repeat(64 * 1024 - 3)),
                        "invalid JSON" => "{".into(),
                        "duplicate content type" => {
                            metadata.append(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("application/json"),
                            );
                            "true".into()
                        }
                        "cacheable" => {
                            metadata
                                .insert(header::CACHE_CONTROL, HeaderValue::from_static("public"));
                            "true".into()
                        }
                        _ => unreachable!(),
                    };
                    (status, metadata, body)
                }),
            );
            let mut tasks = JoinSet::new();
            tasks.spawn(async move { axum::serve(listener, app).await.unwrap() });
            assert_eq!(
                get(&address, &address, path.into(), &bearer, scope).await,
                expected,
                "{case}"
            );
            tasks.shutdown().await;
        }
    }
}
