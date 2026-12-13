use super::ConfirmedLine;
use crate::{netting, owner_http};
use axum::http::{HeaderValue, StatusCode, uri::Authority};
use erp4us_identity::Scope;
use erp4us_owner_http::{AsyncScopedTransport, Method, Request, Scope as OwnerScope};
use erp4us_sales::{AsyncClient, Error, Order, OrderState};
use erp4us_service_runtime::config::{self, ConfigError};
use serde::Deserialize;
use std::io;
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
    bearer: HeaderValue,
    order: Uuid,
    line: Uuid,
    revision: u32,
) -> Result<ConfirmedLine, StatusCode> {
    let scope = OwnerScope {
        tenant_id: scope.tenant,
        organization_id: scope.organization,
    };
    let peer = owner_http::peer(peer.as_str(), peer.as_str())?;
    let transport = AsyncScopedTransport::new(scope, |scope, request, max_bytes| {
        peer.send(&bearer, scope, request, max_bytes, &[200])
    });
    let snapshot = AsyncClient::with_transport(transport)
        .order(order)
        .await
        .map_err(|error| match error {
            Error::Forbidden => StatusCode::FORBIDDEN,
            Error::NotFound => StatusCode::NOT_FOUND,
            _ => UNAVAILABLE,
        })?;
    eligible(snapshot, order, line, revision)
}

#[derive(Deserialize)]
struct PartialLine {
    order_id: Uuid,
    line_id: Uuid,
    order_revision: u32,
    confirmation_event_id: Uuid,
    sku: String,
    product_revision: String,
    pieces: String,
    unit: String,
    shipment_terms: String,
}

pub(crate) async fn read_partial(
    peer: &Authority,
    scope: Scope,
    bearer: HeaderValue,
    order: Uuid,
    line: Uuid,
    revision: u32,
) -> Result<ConfirmedLine, StatusCode> {
    let peer = owner_http::peer(peer.as_str(), peer.as_str())?;
    let request = Request {
        method: Method::Get,
        path: format!("/v1/sales/partial-orders/{order}/lines/{line}"),
        query: None,
        body: None,
    };
    let limit = 2048;
    let reply = peer
        .send(
            &bearer,
            OwnerScope {
                tenant_id: scope.tenant,
                organization_id: scope.organization,
            },
            request,
            limit,
            &[200],
        )
        .await
        .map_err(|_| UNAVAILABLE)?;
    match reply.response.status {
        200 => reply
            .metadata
            .require_json()
            .and_then(|()| reply.metadata.require_no_store())
            .map_err(|_| UNAVAILABLE)?,
        401 => return Err(StatusCode::UNAUTHORIZED),
        403 => return Err(StatusCode::FORBIDDEN),
        404 => return Err(StatusCode::NOT_FOUND),
        409 => return Err(StatusCode::CONFLICT),
        _ => return Err(UNAVAILABLE),
    }
    let saved: PartialLine = reply
        .response
        .decode_bounded(limit)
        .map_err(|_| UNAVAILABLE)?;
    if saved.order_id != order
        || saved.line_id != line
        || saved.confirmation_event_id.is_nil()
        || saved.unit != "EA"
        || saved.shipment_terms != "partial-delivery"
    {
        return Err(UNAVAILABLE);
    }
    if saved.order_revision != revision {
        return Err(StatusCode::CONFLICT);
    }
    let item = netting::Item {
        sku: saved.sku,
        revision: Some(saved.product_revision),
    };
    let requested = netting::positive(&saved.pieces)
        .filter(|quantity| *quantity <= 1000)
        .ok_or(UNAVAILABLE)?;
    if !item.valid() {
        return Err(UNAVAILABLE);
    }
    Ok(ConfirmedLine {
        order_id: order,
        line_id: line,
        order_revision: revision,
        confirmation_event_id: saved.confirmation_event_id,
        item,
        requested,
    })
}
