use super::ConfirmedLine;
use crate::{netting, owner_http};
use axum::http::{HeaderValue, StatusCode, uri::Authority};
use erp4us_identity::Scope;
use erp4us_owner_http::{
    AsyncScopedTransport, Method, Request, Scope as OwnerScope,
    hyper_transport::{JsonResponseError, check_no_store_json_response},
};
use erp4us_sales::{AsyncClient, Error, Order, OrderState, Pieces, Unit};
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
    pieces: Pieces,
    unit: Unit,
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
        .await;
    let saved: PartialLine =
        check_no_store_json_response(reply, limit, &[200]).map_err(|error| match error {
            JsonResponseError::Status(401) => StatusCode::UNAUTHORIZED,
            JsonResponseError::Status(403) => StatusCode::FORBIDDEN,
            JsonResponseError::Status(404) => StatusCode::NOT_FOUND,
            JsonResponseError::Status(409) => StatusCode::CONFLICT,
            _ => UNAVAILABLE,
        })?;
    if saved.order_id != order
        || saved.line_id != line
        || saved.confirmation_event_id.is_nil()
        || saved.unit != Unit::Each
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
    let requested = saved.pieces.as_str().parse().map_err(|_| UNAVAILABLE)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        http::{HeaderMap, header},
        routing::get,
    };
    use erp4us_identity::{ORGANIZATION_HEADER, TENANT_HEADER};
    use serde_json::json;
    use tokio::{net::TcpListener, task::JoinSet};

    #[tokio::test]
    async fn partial_line_read_preserves_scope_status_mapping_and_response_bounds() {
        let scope = Scope {
            tenant: Uuid::from_u128(1),
            organization: Uuid::from_u128(2),
            actor: Uuid::from_u128(3),
        };
        let order = Uuid::from_u128(4);
        let line = Uuid::from_u128(5);
        let event = Uuid::from_u128(6);
        let bearer = HeaderValue::from_static("Bearer synthetic-caller");
        let path = format!("/v1/sales/partial-orders/{order}/lines/{line}");
        let snapshot = json!({
            "order_id": order,
            "line_id": line,
            "order_revision": 2,
            "confirmation_event_id": event,
            "sku": "PART-1",
            "product_revision": "A",
            "pieces": "3",
            "unit": "EA",
            "shipment_terms": "partial-delivery",
        })
        .to_string();
        for (case, status, expected) in [
            ("at limit", StatusCode::OK, Ok(3)),
            ("duplicate cache control", StatusCode::OK, Err(UNAVAILABLE)),
            ("non-JSON content type", StatusCode::OK, Err(UNAVAILABLE)),
            ("invalid JSON", StatusCode::OK, Err(UNAVAILABLE)),
            ("oversize", StatusCode::OK, Err(UNAVAILABLE)),
            (
                "unauthenticated",
                StatusCode::UNAUTHORIZED,
                Err(StatusCode::UNAUTHORIZED),
            ),
            ("denied", StatusCode::FORBIDDEN, Err(StatusCode::FORBIDDEN)),
            ("missing", StatusCode::NOT_FOUND, Err(StatusCode::NOT_FOUND)),
            ("conflict", StatusCode::CONFLICT, Err(StatusCode::CONFLICT)),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let peer = listener.local_addr().unwrap().to_string().parse().unwrap();
            let snapshot = snapshot.clone();
            let app = Router::new().route(
                &path,
                get(move |headers: HeaderMap| async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer synthetic-caller");
                    assert_eq!(headers[TENANT_HEADER], scope.tenant.to_string());
                    assert_eq!(headers[ORGANIZATION_HEADER], scope.organization.to_string());
                    if status != StatusCode::OK {
                        return (status, HeaderMap::new(), " ".repeat(2049));
                    }
                    let mut metadata = HeaderMap::new();
                    metadata.insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    );
                    metadata.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    let body = match case {
                        "at limit" => format!("{snapshot:<2048}"),
                        "oversize" => format!("{snapshot:<2049}"),
                        "invalid JSON" => "{".into(),
                        "duplicate cache control" => {
                            metadata.append(
                                header::CACHE_CONTROL,
                                HeaderValue::from_static("no-store"),
                            );
                            snapshot
                        }
                        "non-JSON content type" => {
                            metadata.insert(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("text/plain"),
                            );
                            snapshot
                        }
                        _ => unreachable!(),
                    };
                    (status, metadata, body)
                }),
            );
            let mut tasks = JoinSet::new();
            tasks.spawn(async move { axum::serve(listener, app).await.unwrap() });
            let result = read_partial(&peer, scope, bearer.clone(), order, line, 2)
                .await
                .map(|saved| {
                    assert_eq!(saved.order_id, order);
                    assert_eq!(saved.line_id, line);
                    assert_eq!(saved.order_revision, 2);
                    assert_eq!(saved.confirmation_event_id, event);
                    assert_eq!(saved.item.sku, "PART-1");
                    assert_eq!(saved.item.revision.as_deref(), Some("A"));
                    saved.requested
                });
            assert_eq!(result, expected, "{case}");
            tasks.shutdown().await;
        }
    }
}
