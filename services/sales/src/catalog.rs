//! Resolve sales references through the owners' published, scoped HTTP APIs.
use crate::domain::{CreateDraft, Customer, Product};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use erp4us_identity::Scope;
use erp4us_owner_http::{Method, Request, Scope as OwnerScope, hyper_transport::Peer};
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
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    match result.response.status {
        200 => {
            result
                .metadata
                .require_json()
                .and_then(|()| result.metadata.require_no_store())
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            result
                .response
                .decode_bounded(MAX_RESPONSE_BYTES)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
        }
        401 => Err(StatusCode::UNAUTHORIZED),
        403 => Err(StatusCode::FORBIDDEN),
        404 => Err(StatusCode::UNPROCESSABLE_ENTITY),
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}
