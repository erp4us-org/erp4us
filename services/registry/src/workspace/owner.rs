use super::intent::Intent;
use axum::http::{HeaderValue, StatusCode, header};
use erp4us_identity::{ORGANIZATION_HEADER, Scope, TENANT_HEADER};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::{net::SocketAddr, time::Duration};
use tokio::{net::TcpStream, task::JoinSet, time::timeout};
use uuid::Uuid;

const OWNER_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_OWNER_BYTES: usize = 256 * 1024;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

pub(super) struct Owners {
    master_data: SocketAddr,
    inventory: SocketAddr,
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
    pub(super) fn new(master_data: SocketAddr, inventory: SocketAddr) -> Option<Self> {
        [master_data, inventory]
            .iter()
            .all(|address| address.ip().is_loopback() && address.port() != 0)
            .then_some(Self {
                master_data,
                inventory,
            })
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
        timeout(OWNER_TIMEOUT, self.exchange(scope, bearer))
            .await
            .map_err(|_| UNAVAILABLE)?
    }

    async fn exchange(
        &self,
        scope: Scope,
        bearer: &HeaderValue,
    ) -> Result<Observation, StatusCode> {
        let stream = TcpStream::connect(self.target)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let (mut client, connection) = http1::Builder::new()
            .max_buf_size(16 * 1024)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|_| UNAVAILABLE)?;
        let request = Request::get(&self.evidence)
            .header(header::HOST, self.target.to_string())
            .header(header::CONNECTION, "close")
            .header(header::AUTHORIZATION, bearer)
            .header(TENANT_HEADER, scope.tenant.to_string())
            .header(ORGANIZATION_HEADER, scope.organization.to_string())
            .body(Empty::<Bytes>::new())
            .map_err(|_| UNAVAILABLE)?;

        // The socket driver is aborted when the read finishes, times out or is dropped.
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
                Ok(Observation::Answer(data))
            }
            StatusCode::NOT_FOUND => Ok(Observation::Missing(self.missing)),
            status @ (StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
            | StatusCode::UNPROCESSABLE_ENTITY) => Err(status),
            _ => Err(UNAVAILABLE),
        }
    }
}
