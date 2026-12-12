use super::ConfirmedLine;
use crate::netting;
use axum::{
    body::Bytes,
    http::{HeaderValue, Request, StatusCode, header, uri::Authority},
};
use erp4us_identity::{ORGANIZATION_HEADER, Scope, TENANT_HEADER};
use http_body_util::{BodyExt, Empty, Limited};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::{env, io, time::Duration};
use tokio::{net::TcpStream, task::JoinSet, time::timeout};
use uuid::Uuid;

const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

pub(crate) fn sales_peer() -> io::Result<Option<Authority>> {
    let value = match env::var("INVENTORY_SALES_ADMISSION_PEER") {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => return Ok(None),
        Err(error) => return Err(io::Error::other(error)),
    };
    value
        .parse::<Authority>()
        .ok()
        .filter(|peer| {
            !peer.host().is_empty()
                && peer.port_u16().is_some_and(|port| port > 0)
                && !value.contains('@')
        })
        .map(Some)
        .ok_or_else(|| io::Error::other("Inventory Sales admission requires a trusted host:port"))
}

#[derive(Deserialize)]
struct Order {
    id: Uuid,
    status: String,
    revision: u32,
    confirmation_event_id: Option<Uuid>,
    line: Line,
}

#[derive(Deserialize)]
struct Line {
    id: Uuid,
    sku: String,
    product_revision: String,
    unit: String,
    pieces: String,
    shipment_terms: Option<String>,
}

impl Order {
    fn eligible(self, order: Uuid, line: Uuid, revision: u32) -> Result<ConfirmedLine, StatusCode> {
        if self.id != order {
            return Err(UNAVAILABLE);
        }
        if self.line.id != line {
            return Err(StatusCode::NOT_FOUND);
        }
        if self.status != "confirmed"
            || self.revision != 2
            || self.revision != revision
            || self.line.shipment_terms.is_some()
        {
            return Err(StatusCode::CONFLICT);
        }
        let event = self
            .confirmation_event_id
            .filter(|id| !id.is_nil())
            .ok_or(UNAVAILABLE)?;
        let item = netting::Item {
            sku: self.line.sku,
            revision: Some(self.line.product_revision),
        };
        let requested = netting::positive(&self.line.pieces)
            .filter(|quantity| *quantity <= 1000)
            .ok_or(UNAVAILABLE)?;
        if self.line.unit != "EA" || !item.valid() {
            return Err(UNAVAILABLE);
        }
        Ok(ConfirmedLine {
            order_id: order,
            line_id: line,
            order_revision: revision,
            confirmation_event_id: event,
            item,
            requested,
        })
    }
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
    let request = Request::get(format!("/v1/sales/orders/{order}"))
        .header(header::HOST, peer.as_str())
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer)
        .header(TENANT_HEADER, scope.tenant.to_string())
        .header(ORGANIZATION_HEADER, scope.organization.to_string())
        .body(Empty::<Bytes>::new())
        .map_err(|_| UNAVAILABLE)?;
    // The operator selects the peer. Neither the request nor a redirect can
    // send the caller's bearer token to another destination.
    let snapshot: Order = timeout(Duration::from_secs(3), async {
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
        let body = Limited::new(response.into_body(), 32 * 1024)
            .collect()
            .await
            .map_err(|_| UNAVAILABLE)?
            .to_bytes();
        serde_json::from_slice(&body).map_err(|_| UNAVAILABLE)
    })
    .await
    .map_err(|_| UNAVAILABLE)??;
    snapshot.eligible(order, line, revision)
}
