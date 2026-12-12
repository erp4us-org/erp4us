use super::ConfirmedLine;
use crate::netting;
use axum::{
    body::Bytes,
    http::{HeaderValue, Request, StatusCode, header, uri::Authority},
};
use erp4us_identity::Scope;
use erp4us_owner_http::{Response as OwnerResponse, Scope as OwnerScope};
use erp4us_sales::{ORDERS_PATH, Order, OrderState};
use erp4us_service_runtime::config::{self, ConfigError};
use http_body_util::{BodyExt, Empty, Limited};
use hyper_util::rt::TokioIo;
use std::{io, time::Duration};
use tokio::{net::TcpStream, task::JoinSet, time::timeout};
use uuid::Uuid;

const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

pub(crate) fn sales_peer() -> io::Result<Option<Authority>> {
    match config::parse::<Authority>("INVENTORY_SALES_ADMISSION_PEER") {
        Ok(peer)
            if !peer.host().is_empty()
                && peer.port_u16().is_some_and(|port| port > 0)
                && !peer.as_str().contains('@') =>
        {
            Ok(Some(peer))
        }
        Err(ConfigError::Missing(_)) => Ok(None),
        _ => Err(io::Error::other(
            "Inventory Sales admission requires a trusted host:port",
        )),
    }
}

fn eligible(
    snapshot: Order,
    order: Uuid,
    line: Uuid,
    revision: u32,
) -> Result<ConfirmedLine, StatusCode> {
    if snapshot.id != order {
        return Err(UNAVAILABLE);
    }
    if snapshot.line.id != line {
        return Err(StatusCode::NOT_FOUND);
    }
    if snapshot.state.revision() != revision || snapshot.line.shipment_terms.is_some() {
        return Err(StatusCode::CONFLICT);
    }
    let OrderState::Confirmed {
        confirmation_event_id,
        ..
    } = snapshot.state
    else {
        return Err(StatusCode::CONFLICT);
    };
    let item = netting::Item {
        sku: snapshot.line.sku,
        revision: Some(snapshot.line.product_revision),
    };
    let requested = netting::positive(snapshot.line.pieces.as_str())
        .filter(|quantity| *quantity <= 1000)
        .ok_or(UNAVAILABLE)?;
    if !item.valid() {
        return Err(UNAVAILABLE);
    }
    Ok(ConfirmedLine {
        order_id: order,
        line_id: line,
        order_revision: revision,
        confirmation_event_id,
        item,
        requested,
    })
}

pub(crate) async fn read_confirmed(
    peer: &Authority,
    scope: Scope,
    mut bearer: HeaderValue,
    order: Uuid,
    line: Uuid,
    revision: u32,
) -> Result<ConfirmedLine, StatusCode> {
    bearer.set_sensitive(true);
    let scope = OwnerScope {
        tenant_id: scope.tenant,
        organization_id: scope.organization,
    };
    let mut request = Request::get(format!("{ORDERS_PATH}/{order}"))
        .header(header::HOST, peer.as_str())
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer);
    for (name, value) in scope.headers() {
        request = request.header(name, value);
    }
    let request = request
        .body(Empty::<Bytes>::new())
        .map_err(|_| UNAVAILABLE)?;
    // Keep the async transport: the SDK Sales client takes a synchronous adapter.
    // Only the operator's peer can receive the caller's bearer; redirects fail closed.
    let snapshot = timeout(Duration::from_secs(3), async {
        let socket = TcpStream::connect(peer.as_str())
            .await
            .map_err(|_| UNAVAILABLE)?;
        let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
            .await
            .map_err(|_| UNAVAILABLE)?;
        let mut connection_task = JoinSet::new();
        connection_task.spawn(connection);
        let response = client
            .send_request(request)
            .await
            .map_err(|_| UNAVAILABLE)?;
        match response.status() {
            StatusCode::OK
                if response.headers().get(header::CONTENT_TYPE)
                    == Some(&HeaderValue::from_static("application/json")) => {}
            status @ (StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => return Err(status),
            _ => return Err(UNAVAILABLE),
        }
        let status = response.status().as_u16();
        let body = Limited::new(response.into_body(), 32 * 1024)
            .collect()
            .await
            .map_err(|_| UNAVAILABLE)?
            .to_bytes();
        OwnerResponse {
            status,
            location: None,
            body: body.to_vec(),
        }
        .decode()
        .map_err(|_| UNAVAILABLE)
    })
    .await
    .map_err(|_| UNAVAILABLE)??;
    eligible(snapshot, order, line, revision)
}
