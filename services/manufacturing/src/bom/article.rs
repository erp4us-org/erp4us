use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use erp4us_identity::{ORGANIZATION_HEADER, Scope, TENANT_HEADER};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::{collections::BTreeMap, env, sync::OnceLock};
use tokio::{net::TcpStream, task::JoinSet};
use uuid::Uuid;

const CONCURRENT_LOOKUPS: usize = 8;

#[derive(Deserialize)]
pub(crate) struct Article {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    sku: String,
    tenant_id: Uuid,
    organization_id: Uuid,
    schema_version: u32,
    revision: u32,
}

/// Where Manufacturing reaches the Article owner; override it for a standalone run.
fn address() -> &'static (String, u16) {
    static ADDRESS: OnceLock<(String, u16)> = OnceLock::new();
    ADDRESS.get_or_init(|| {
        let configured = env::var("MANUFACTURING_MASTER_DATA_ADDR").unwrap_or_default();
        configured
            .rsplit_once(':')
            .and_then(|(host, port)| Some((host.to_owned(), port.parse().ok()?)))
            .filter(|(host, _)| !host.is_empty())
            .unwrap_or_else(|| ("master-data".into(), 8080))
    })
}

/// Sends one request to the Article owner with the caller's own credentials.
async fn send(
    bearer: &HeaderValue,
    scope: Scope,
    method: Method,
    path: &str,
    body: Bytes,
    limit: usize,
) -> Result<(StatusCode, Bytes), StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let (host, port) = address();
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host.as_str())
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer)
        .header(TENANT_HEADER, scope.tenant.to_string())
        .header(ORGANIZATION_HEADER, scope.organization.to_string());
    if !body.is_empty() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let request = request.body(Full::new(body)).map_err(|_| unavailable)?;
    let socket = TcpStream::connect((host.as_str(), *port))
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
    let status = response.status();
    let body = Limited::new(response.into_body(), limit)
        .collect()
        .await
        .map_err(|_| unavailable)?
        .to_bytes();
    Ok((status, body))
}

/// The caller bounds the complete series of lookups with one deadline.
pub(crate) async fn lookup(
    bearer: &HeaderValue,
    scope: Scope,
    sku: &str,
) -> Result<Article, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    // SKUs have already been validated; no query delimiters or escaping are needed.
    let path = format!("/v1/articles:find-by-sku?sku={sku}");
    let (status, body) = send(bearer, scope, Method::GET, &path, Bytes::new(), 4096).await?;
    match status {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => return Err(StatusCode::UNPROCESSABLE_ENTITY),
        status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => return Err(status),
        _ => return Err(unavailable),
    }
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

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Lifecycle {
    Draft,
    Active,
    PhaseOut,
    Obsolete,
    Blocked,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NewDocumentUse {
    Allowed,
    Discouraged,
    Denied,
}

#[derive(Deserialize)]
struct Management {
    lifecycle: Lifecycle,
    new_document_use: NewDocumentUse,
    #[serde(default)]
    replacement_count: u32,
}

#[derive(Deserialize)]
struct Item {
    id: Uuid,
    sku: String,
    name: String,
    management: Management,
}

#[derive(Deserialize)]
struct Page {
    items: Vec<Item>,
}

/// What the Article owner currently says about an Article.
#[derive(Clone, Debug)]
pub(crate) struct Facts {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) lifecycle: Lifecycle,
    pub(crate) new_document_use: NewDocumentUse,
    pub(crate) replacement_count: u32,
}

/// Reads the exact SKU from the Article catalog; `None` means no such Article in the scope.
pub(crate) async fn facts(
    bearer: &HeaderValue,
    scope: Scope,
    sku: &str,
) -> Result<Option<Facts>, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let request = serde_json::json!({ "query": sku, "limit": 10 });
    let body = Bytes::from(serde_json::to_vec(&request).map_err(|_| unavailable)?);
    let (status, body) = send(
        bearer,
        scope,
        Method::POST,
        "/v1/articles:catalog",
        body,
        65_536,
    )
    .await?;
    match status {
        StatusCode::OK => {}
        status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => return Err(status),
        _ => return Err(unavailable),
    }
    let page: Page = serde_json::from_slice(&body).map_err(|_| unavailable)?;
    let Some(item) = page.items.into_iter().find(|item| item.sku == sku) else {
        return Ok(None);
    };
    if item.id.is_nil() || item.name.trim().is_empty() {
        return Err(unavailable);
    }
    Ok(Some(Facts {
        id: item.id,
        name: item.name,
        lifecycle: item.management.lifecycle,
        new_document_use: item.management.new_document_use,
        replacement_count: item.management.replacement_count,
    }))
}

/// Looks up distinct SKUs with bounded concurrency; one failure fails the batch.
pub(crate) async fn facts_many(
    bearer: &HeaderValue,
    scope: Scope,
    skus: &[String],
) -> Result<BTreeMap<String, Option<Facts>>, StatusCode> {
    let mut found = BTreeMap::new();
    for chunk in skus.chunks(CONCURRENT_LOOKUPS) {
        let mut tasks = JoinSet::new();
        for sku in chunk {
            let (bearer, sku) = (bearer.clone(), sku.clone());
            tasks.spawn(async move { (sku.clone(), facts(&bearer, scope, &sku).await) });
        }
        while let Some(joined) = tasks.join_next().await {
            let (sku, result) = joined.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            found.insert(sku, result?);
        }
    }
    Ok(found)
}
