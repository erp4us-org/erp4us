use axum::http::{HeaderValue, Request, StatusCode, header};
use erp4us_identity::{ORGANIZATION_HEADER, Scope, TENANT_HEADER};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::{net::TcpStream, task::JoinSet};
use uuid::Uuid;

#[derive(Deserialize)]
pub(super) struct Article {
    pub(super) id: Uuid,
    pub(super) name: String,
    sku: String,
    tenant_id: Uuid,
    organization_id: Uuid,
    schema_version: u32,
    revision: u32,
}

/// The caller bounds the complete series of lookups with one deadline.
pub(super) async fn lookup(
    bearer: &HeaderValue,
    scope: Scope,
    sku: &str,
) -> Result<Article, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    // SKUs have already been validated; no query delimiters or escaping are needed.
    let request = Request::get(format!("/v1/articles:find-by-sku?sku={sku}"))
        .header(header::HOST, "master-data")
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer)
        .header(TENANT_HEADER, scope.tenant.to_string())
        .header(ORGANIZATION_HEADER, scope.organization.to_string())
        .body(Empty::<Bytes>::new())
        .map_err(|_| unavailable)?;
    let socket = TcpStream::connect(("master-data", 8080))
        .await
        .map_err(|_| unavailable)?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|_| unavailable)?;
    let mut tasks = JoinSet::new();
    tasks.spawn(connection);
    let response = sender
        .send_request(request)
        .await
        .map_err(|_| unavailable)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => return Err(StatusCode::UNPROCESSABLE_ENTITY),
        status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => return Err(status),
        _ => return Err(unavailable),
    }
    let body = Limited::new(response.into_body(), 4096)
        .collect()
        .await
        .map_err(|_| unavailable)?
        .to_bytes();
    let article: Article = serde_json::from_slice(&body).map_err(|_| unavailable)?;
    if article.sku != sku
        || article.tenant_id != scope.tenant
        || article.organization_id != scope.organization
        || article.schema_version != 1
        || article.revision == 0
        || article.id.is_nil()
        || article.name.trim().is_empty()
        || article.name.chars().count() > 120
        || article.name.chars().any(|ch| ch.is_ascii_control())
    {
        return Err(unavailable);
    }
    Ok(article)
}
