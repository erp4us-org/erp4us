//! Bounded Hyper exchange for Inventory's trusted owner peers.
use axum::{
    body::Bytes,
    http::{HeaderName, HeaderValue, Request, StatusCode, header, request::Builder},
};
use erp4us_owner_http::{
    Method, Request as OwnerRequest, Response, ResponseMetadata, ResponseWithMetadata, Scope,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use std::time::Duration;
use tokio::{
    net::{TcpStream, ToSocketAddrs},
    task::JoinSet,
    time::timeout,
};

const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
pub(crate) const OWNER_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) fn scoped_request(
    mut request: Builder,
    scope: Scope,
    host: &str,
    bearer: &HeaderValue,
) -> Builder {
    let mut bearer = bearer.clone();
    bearer.set_sensitive(true);
    request = request
        .header(header::HOST, host)
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer);
    for (name, value) in scope.headers() {
        request = request.header(name, value);
    }
    request
}

pub(crate) async fn get(
    peer: impl ToSocketAddrs,
    host: &str,
    bearer: &HeaderValue,
    scope: Scope,
    request: OwnerRequest,
    max_bytes: usize,
) -> Result<ResponseWithMetadata, StatusCode> {
    if request.method != Method::Get
        || request.query.is_some()
        || request.body.is_some()
        || !request.path.starts_with('/')
        || request.path.starts_with("//")
    {
        return Err(UNAVAILABLE);
    }
    let request = scoped_request(Request::get(request.path), scope, host, bearer)
        .header(header::ACCEPT, "application/json")
        .body(Full::new(Bytes::new()))
        .map_err(|_| UNAVAILABLE)?;
    exchange(peer, request, max_bytes).await
}

pub(crate) async fn exchange(
    peer: impl ToSocketAddrs,
    request: Request<Full<Bytes>>,
    max_bytes: usize,
) -> Result<ResponseWithMetadata, StatusCode> {
    timeout(OWNER_TIMEOUT, async {
        let socket = TcpStream::connect(peer).await.map_err(|_| UNAVAILABLE)?;
        let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
            .await
            .map_err(|_| UNAVAILABLE)?;
        // Dropping the exchange on timeout or cancellation also aborts the HTTP driver.
        let mut connection_task = JoinSet::new();
        connection_task.spawn(connection);
        let (parts, body) = client
            .send_request(request)
            .await
            .map_err(|_| UNAVAILABLE)?
            .into_parts();
        let values = |name: HeaderName| {
            parts
                .headers
                .get_all(name)
                .iter()
                .map(|value| value.as_bytes().to_vec())
                .collect()
        };
        let body = if parts.status == StatusCode::OK {
            Limited::new(body, max_bytes)
                .collect()
                .await
                .map_err(|_| UNAVAILABLE)?
                .to_bytes()
                .to_vec()
        } else {
            Vec::new()
        };
        Ok(ResponseWithMetadata {
            response: Response {
                status: parts.status.as_u16(),
                location: None,
                body,
            },
            metadata: ResponseMetadata {
                content_type: values(header::CONTENT_TYPE),
                cache_control: values(header::CACHE_CONTROL),
            },
        })
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}
