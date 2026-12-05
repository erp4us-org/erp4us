//! Bounded reads from the fixed Master Data owner, forwarding the caller's verified scope.
use crate::Scope;
use axum::http::{HeaderValue, StatusCode, header};
use erp4us_identity::{ORGANIZATION_HEADER, TENANT_HEADER};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, body::Bytes};
use hyper_util::rt::TokioIo;
use std::time::Duration;
use tokio::{net::TcpStream, task::JoinSet};

pub(super) mod articles;

// Fixed Compose owner, as in Sales. No client-selected endpoint or redirect.
const OWNER: (&str, u16) = ("master-data", 8080);
pub(super) const OWNER_DEADLINE: Duration = Duration::from_secs(3);
const MAX_RESPONSE_BYTES: usize = 65_536;

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Invalid,
    Unauthenticated,
    Forbidden,
    Unavailable,
}

/// Call inside an operation deadline. An authorized 404 is distinct from an outage.
pub(super) async fn get(
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
) -> Result<Option<Bytes>, Failure> {
    let request = Request::get(path)
        .header(header::HOST, format!("{}:{}", OWNER.0, OWNER.1))
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer)
        .header(TENANT_HEADER, scope.tenant_id.to_string())
        .header(ORGANIZATION_HEADER, scope.organization_id.to_string())
        .body(Empty::<Bytes>::new())
        .map_err(|_| Failure::Unavailable)?;
    let socket = TcpStream::connect(OWNER)
        .await
        .map_err(|_| Failure::Unavailable)?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|_| Failure::Unavailable)?;
    // Abort the connection if this lookup is cancelled or reaches its deadline.
    let mut tasks = JoinSet::new();
    tasks.spawn(connection);
    let response = sender
        .send_request(request)
        .await
        .map_err(|_| Failure::Unavailable)?;
    match response.status() {
        StatusCode::OK => Ok(Some(
            Limited::new(response.into_body(), MAX_RESPONSE_BYTES)
                .collect()
                .await
                .map_err(|_| Failure::Unavailable)?
                .to_bytes(),
        )),
        StatusCode::NOT_FOUND => Ok(None),
        StatusCode::UNAUTHORIZED => Err(Failure::Unauthenticated),
        StatusCode::FORBIDDEN => Err(Failure::Forbidden),
        _ => Err(Failure::Unavailable),
    }
}
