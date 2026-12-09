//! Bounded HTTP response reads from operator-selected service peers.
use crate::Scope;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use erp4us_identity::{ORGANIZATION_HEADER, TENANT_HEADER};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, body::Bytes};
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, task::JoinSet};

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Invalid,
    Unauthenticated,
    Forbidden,
    Unavailable,
}

pub(super) async fn get(
    owner: (&str, u16),
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
    max_bytes: usize,
) -> Result<Option<Bytes>, Failure> {
    let request = request(owner, bearer, scope, path)?;
    send(owner, request, max_bytes)
        .await
        .map(|response| response.map(|(_, bytes)| bytes))
}

pub(super) fn request(
    owner: (&str, u16),
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
) -> Result<Request<Empty<Bytes>>, Failure> {
    let mut bearer = bearer.clone();
    bearer.set_sensitive(true);
    Request::get(path)
        .header(header::HOST, format!("{}:{}", owner.0, owner.1))
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer)
        .header(TENANT_HEADER, scope.tenant_id.to_string())
        .header(ORGANIZATION_HEADER, scope.organization_id.to_string())
        .body(Empty::<Bytes>::new())
        .map_err(|_| Failure::Unavailable)
}

pub(super) async fn send(
    owner: (&str, u16),
    request: Request<Empty<Bytes>>,
    max_bytes: usize,
) -> Result<Option<(HeaderMap, Bytes)>, Failure> {
    let socket = TcpStream::connect(owner)
        .await
        .map_err(|_| Failure::Unavailable)?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|_| Failure::Unavailable)?;
    // Dropping the lookup aborts the connection, including on timeout.
    let mut tasks = JoinSet::new();
    tasks.spawn(connection);
    let response = sender
        .send_request(request)
        .await
        .map_err(|_| Failure::Unavailable)?;
    match response.status() {
        StatusCode::OK => {
            let (parts, body) = response.into_parts();
            let bytes = Limited::new(body, max_bytes)
                .collect()
                .await
                .map_err(|_| Failure::Unavailable)?
                .to_bytes();
            Ok(Some((parts.headers, bytes)))
        }
        StatusCode::NOT_FOUND => Ok(None),
        StatusCode::UNAUTHORIZED => Err(Failure::Unauthenticated),
        StatusCode::FORBIDDEN => Err(Failure::Forbidden),
        _ => Err(Failure::Unavailable),
    }
}
