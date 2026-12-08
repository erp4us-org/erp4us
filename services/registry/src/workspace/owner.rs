use super::{intent::Intent, quote::Handoff};
use axum::http::{HeaderValue, StatusCode, header};
use erp4us_identity::{ORGANIZATION_HEADER, Scope, TENANT_HEADER};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::{net::SocketAddr, time::Duration};
use tokio::{net::TcpStream, task::JoinSet, time::timeout};
use uuid::Uuid;

const OWNER_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_OWNER_BYTES: usize = 256 * 1024;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const QUOTE_PREVIEW: &str = "/v1/procurement/supplier-quote-draft-preview/policy-versioned";

pub(super) struct Owners {
    master_data: SocketAddr,
    inventory: SocketAddr,
    procurement: Option<SocketAddr>,
}

pub(super) struct Read {
    target: SocketAddr,
    pub(super) evidence: String,
    missing: Missing,
}

#[derive(Clone, Copy)]
pub(super) enum Missing {
    Article,
    StockEvidence,
}

pub(super) enum Observation {
    Answer(Value),
    Missing(Missing),
}

impl Owners {
    pub(super) fn new(
        master_data: SocketAddr,
        inventory: SocketAddr,
        procurement: Option<SocketAddr>,
    ) -> Option<Self> {
        [master_data, inventory]
            .into_iter()
            .chain(procurement)
            .all(|address| address.ip().is_loopback() && address.port() != 0)
            .then_some(Self {
                master_data,
                inventory,
                procurement,
            })
    }

    pub(super) fn quote_enabled(&self) -> bool {
        self.procurement.is_some()
    }

    pub(super) async fn preview_quote(
        &self,
        handoff: &mut Handoff,
        scope: Scope,
        bearer: &HeaderValue,
    ) -> Result<(), StatusCode> {
        if !handoff.missing.is_empty() {
            return Ok(());
        }
        let target = self.procurement.ok_or(UNAVAILABLE)?;
        let terms = serde_json::to_value(&handoff.terms).map_err(|_| UNAVAILABLE)?;
        let body = serde_json::to_vec(&terms).map_err(|_| UNAVAILABLE)?;
        let request = Request::post(QUOTE_PREVIEW).header(header::CONTENT_TYPE, "application/json");
        let calculation = observe(target, request, body.into(), scope, bearer).await?;
        let rounding = serde_json::json!({
            "policy": "supplier-quote-net-line", "revision": 2, "mode": "half-up", "scale": 2
        });
        let fields = [
            "terms",
            "supplier",
            "pack_rule",
            "stock_quantity",
            "unrounded_net",
            "rounded_net",
            "rounding",
        ];
        let rule = &calculation["pack_rule"];
        if !calculation.as_object().is_some_and(|object| {
            object.len() == fields.len() && fields.iter().all(|field| object.contains_key(*field))
        }) || calculation["terms"] != terms
            || calculation["rounding"] != rounding
            || rule["tenant_id"].as_str() != Some(&scope.tenant.to_string())
            || rule["organization_id"].as_str() != Some(&scope.organization.to_string())
            || rule["article_id"] != terms["article_id"]
            || rule["purchase_unit"] != terms["quantity"]["unit"]
            || !rule["revision"]
                .as_u64()
                .is_some_and(|revision| revision > 0)
            || calculation["supplier"]["id"] != terms["supplier_id"]
        {
            return Err(UNAVAILABLE);
        }
        if let Some(size) = &handoff.reported_pack_size
            && rule["stock_per_purchase"]["value"]
                .as_str()
                .ok_or(UNAVAILABLE)?
                != size
        {
            return Err(StatusCode::CONFLICT);
        }
        handoff.preview = Some(calculation);
        Ok(())
    }

    pub(super) fn read(&self, intent: Intent, warehouse: Option<Uuid>) -> Option<Read> {
        fn query(key: &str, value: &str) -> String {
            form_urlencoded::Serializer::new(String::new())
                .append_pair(key, value)
                .finish()
        }
        let (target, evidence, missing) = match intent {
            Intent::Sku(sku) => (
                self.master_data,
                format!("/v1/articles:find-by-sku?{}", query("sku", &sku)),
                Missing::Article,
            ),
            Intent::Name(name) => (
                self.master_data,
                format!("/v1/articles:find-by-name?{}", query("name", &name)),
                Missing::Article,
            ),
            Intent::Stock(threshold) => (
                self.inventory,
                format!(
                    "/v1/inventory/warehouses/{}/stock-threshold?unit=EA&threshold={threshold}",
                    warehouse?
                ),
                Missing::StockEvidence,
            ),
            Intent::Quote(_) => return None,
        };
        Some(Read {
            target,
            evidence,
            missing,
        })
    }
}

impl Read {
    pub(super) async fn observe(
        &self,
        scope: Scope,
        bearer: &HeaderValue,
    ) -> Result<Observation, StatusCode> {
        match observe(
            self.target,
            Request::get(&self.evidence),
            Bytes::new(),
            scope,
            bearer,
        )
        .await
        {
            Ok(data) => Ok(Observation::Answer(data)),
            Err(StatusCode::NOT_FOUND) => Ok(Observation::Missing(self.missing)),
            Err(StatusCode::CONFLICT) => Err(UNAVAILABLE),
            Err(status) => Err(status),
        }
    }
}

async fn observe(
    target: SocketAddr,
    request: hyper::http::request::Builder,
    body: Bytes,
    scope: Scope,
    bearer: &HeaderValue,
) -> Result<Value, StatusCode> {
    let request = request
        .header(header::HOST, target.to_string())
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer)
        .header(TENANT_HEADER, scope.tenant.to_string())
        .header(ORGANIZATION_HEADER, scope.organization.to_string())
        .body(Full::new(body))
        .map_err(|_| UNAVAILABLE)?;
    timeout(OWNER_TIMEOUT, exchange(target, request))
        .await
        .map_err(|_| UNAVAILABLE)?
}

async fn exchange(target: SocketAddr, request: Request<Full<Bytes>>) -> Result<Value, StatusCode> {
    let stream = TcpStream::connect(target).await.map_err(|_| UNAVAILABLE)?;
    let (mut client, connection) = http1::Builder::new()
        .max_buf_size(16 * 1024)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| UNAVAILABLE)?;
    // The socket driver is aborted when the request finishes, times out or is dropped.
    let mut connection_task = JoinSet::new();
    connection_task.spawn(connection);
    let response = client
        .send_request(request)
        .await
        .map_err(|_| UNAVAILABLE)?;
    match response.status() {
        StatusCode::OK => {
            let bytes = Limited::new(response.into_body(), MAX_OWNER_BYTES)
                .collect()
                .await
                .map_err(|_| UNAVAILABLE)?
                .to_bytes();
            let data: Value = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
            if !data.is_object() {
                return Err(UNAVAILABLE);
            }
            Ok(data)
        }
        status @ (StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND
        | StatusCode::CONFLICT
        | StatusCode::UNPROCESSABLE_ENTITY) => Err(status),
        _ => Err(UNAVAILABLE),
    }
}
