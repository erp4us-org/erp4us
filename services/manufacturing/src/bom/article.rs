use axum::http::{HeaderValue, StatusCode};
use erp4us_identity::Scope;
use erp4us_owner_http::{Method, Request, Scope as OwnerScope, hyper_transport::Peer};
use serde::Deserialize;
use std::{collections::BTreeMap, env, sync::OnceLock, time::Duration};
use tokio::task::JoinSet;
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
fn peer() -> Option<&'static Peer> {
    static PEER: OnceLock<Option<Peer>> = OnceLock::new();
    PEER.get_or_init(|| {
        let configured = env::var("MANUFACTURING_MASTER_DATA_ADDR").unwrap_or_default();
        let (host, port) = configured
            .rsplit_once(':')
            .and_then(|(host, port)| Some((host, port.parse::<u16>().ok()?)))
            .filter(|(host, _)| !host.is_empty())
            .unwrap_or(("master-data", 8080));
        // The enclosing BOM operation still bounds the complete batch of lookups.
        Peer::new(&format!("{host}:{port}"), host, Duration::from_secs(10)).ok()
    })
    .as_ref()
}

/// Sends one request to the Article owner with the caller's own credentials.
async fn send(
    bearer: &HeaderValue,
    scope: Scope,
    request: Request,
    limit: usize,
    body_statuses: &[u16],
) -> Result<(StatusCode, Vec<u8>), StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let scope = OwnerScope {
        tenant_id: scope.tenant,
        organization_id: scope.organization,
    };
    let reply = peer()
        .ok_or(unavailable)?
        .send(bearer, scope, request, limit, body_statuses)
        .await
        .map_err(|_| unavailable)?
        .response;
    let status = StatusCode::from_u16(reply.status).map_err(|_| unavailable)?;
    Ok((status, reply.body))
}

/// The caller bounds the complete series of lookups with one deadline.
pub(crate) async fn lookup(
    bearer: &HeaderValue,
    scope: Scope,
    sku: &str,
) -> Result<Article, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let request = Request::encode(
        Method::Get,
        "/v1/articles:find-by-sku".into(),
        Some(&serde_json::json!({ "sku": sku })),
    )
    .map_err(|_| unavailable)?;
    let (status, body) = send(bearer, scope, request, 4096, &[200, 401, 403, 404]).await?;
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
    let request = Request::encode(
        Method::Post,
        "/v1/articles:catalog".into(),
        Some(&serde_json::json!({ "query": sku, "limit": 10 })),
    )
    .map_err(|_| unavailable)?;
    let (status, body) = send(bearer, scope, request, 65_536, &[200, 401, 403]).await?;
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
