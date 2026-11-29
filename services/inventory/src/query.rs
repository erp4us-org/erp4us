use crate::{line_key, material_plan, preview};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use erp4us_identity::{Auth, Denial, Scope};
use mongodb::{
    Database,
    bson::{Document, doc},
};
use serde::Serialize;
use std::{env, io};
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Inventory {
    pub db: Database,
    pub auth: Auth,
    pub allocation_epoch: Option<Uuid>,
}

pub(super) fn authorize(
    auth: &Auth,
    headers: &HeaderMap,
    permission: &str,
) -> Result<Scope, StatusCode> {
    auth.authorize(headers, permission)
        .map_err(|error| match error {
            Denial::Unauthenticated => StatusCode::UNAUTHORIZED,
            Denial::InvalidScope => StatusCode::BAD_REQUEST,
            Denial::Forbidden => StatusCode::FORBIDDEN,
        })
}

#[derive(Serialize)]
struct Reservation {
    order_id: Uuid,
    line_id: Uuid,
    warehouse_id: Uuid,
    sku: String,
    product_revision: String,
    unit: &'static str,
    requested: String,
    reserved: String,
    outstanding: String,
    source_event_id: Uuid,
}

fn view(order_id: Uuid, line_id: Uuid, row: &Document) -> Option<Reservation> {
    let stock = row.get_document("stock").ok()?;
    if stock.get_str("unit") != Ok("EA") {
        return None;
    }
    let quantity = |name| {
        row.get_i32(name)
            .ok()
            .filter(|n| (0..=1000).contains(n))
            .map(|n| n.to_string())
    };
    Some(Reservation {
        order_id,
        line_id,
        warehouse_id: Uuid::parse_str(stock.get_str("warehouseId").ok()?).ok()?,
        sku: stock.get_str("catalogSku").ok()?.into(),
        product_revision: stock.get_str("productRevision").ok()?.into(),
        unit: "EA",
        requested: quantity("requested")?,
        reserved: quantity("reserved")?,
        outstanding: quantity("outstanding")?,
        source_event_id: Uuid::parse_str(row.get_str("sourceEventId").ok()?).ok()?,
    })
}

async fn lookup(
    State(state): State<Inventory>,
    headers: HeaderMap,
    Path((order, line)): Path<(Uuid, Uuid)>,
) -> Result<Json<Reservation>, StatusCode> {
    let scope = authorize(&state.auth, &headers, "inventory.reservation.read")?;
    if order.is_nil() || line.is_nil() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let key = line_key(
        &preview::scoped(scope.tenant, scope.organization),
        order,
        line,
    );
    let row = preview::reservations(&state.db)
        .find_one(doc! {"_id": key, "sourceEventId": {"$exists": true}})
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    view(order, line, &row)
        .map(Json)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

fn proof_setting(value: Result<&str, &env::VarError>) -> io::Result<bool> {
    match value {
        Err(env::VarError::NotPresent) | Ok("0") => Ok(false),
        Ok("1") if cfg!(feature = "preview-receiving-proof") => Ok(true),
        _ => Err(io::Error::other(
            "Receiving proof requires the dedicated proof build and explicit opt-in",
        )),
    }
}

fn allocation_epoch(
    value: Result<&str, &env::VarError>,
    receiving_proof: bool,
) -> io::Result<Option<Uuid>> {
    match value {
        Err(env::VarError::NotPresent) => Ok(None),
        Ok(value) if receiving_proof => Uuid::try_parse(value)
            .ok()
            .filter(|id| id.get_version_num() == 4 && id.to_string() == value)
            .map(Some)
            .ok_or_else(|| io::Error::other("Allocation proof requires a canonical v4 epoch")),
        _ => Err(io::Error::other(
            "Allocation proof requires an explicit receiving proof opt-in",
        )),
    }
}

pub(super) async fn serve() -> io::Result<()> {
    let receiving_proof = proof_setting(env::var("ERP4US_INVENTORY_RECEIVING_PROOF").as_deref())?;
    let allocation_epoch = allocation_epoch(
        env::var("ERP4US_INVENTORY_ALLOCATION_PROOF_EPOCH").as_deref(),
        receiving_proof,
    )?;
    let auth = Auth::load(
        &preview::required("ERP4US_IDENTITY_POLICY")?,
        &preview::required("ERP4US_ISSUER_JWKS")?,
    )?;
    let db = preview::open().await?;
    #[cfg(feature = "preview-receiving-proof")]
    let proof = if receiving_proof {
        Some(crate::receipt::proof_router(&db, auth.clone(), allocation_epoch).await?)
    } else {
        None
    };
    #[cfg(not(feature = "preview-receiving-proof"))]
    let _ = receiving_proof;
    let ready = db.clone();
    let bind = env::var("ERP4US_BIND").unwrap_or_else(|_| "127.0.0.1:8093".into());
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let router = Router::new()
        .route("/health/live", get(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/health/ready",
            get(move || async move {
                if ready.run_command(doc! {"ping": 1}).await.is_ok() {
                    StatusCode::NO_CONTENT
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                }
            }),
        )
        .route(
            "/v1/inventory/reservations/{order_id}/{line_id}",
            get(lookup),
        )
        .route(
            "/v1/inventory/reservations/{order_id}/{line_id}/material-plan",
            get(material_plan::get).post(material_plan::create),
        )
        .route(
            "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/procurement-handoff",
            get(material_plan::handoff::get).post(material_plan::handoff::send),
        )
        .layer(DefaultBodyLimit::max(1024))
        .layer(middleware::from_fn(
            |request: Request, next: Next| async move {
                let mut response: Response = next.run(request).await;
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                if response.status() == StatusCode::UNAUTHORIZED {
                    response
                        .headers_mut()
                        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
                }
                response
            },
        ))
        .with_state(Inventory {
            db,
            auth,
            allocation_epoch,
        });
    #[cfg(feature = "preview-receiving-proof")]
    let router = match proof {
        Some(proof) => router.merge(proof),
        None => router,
    };
    axum::serve(listener, router).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_never_enables_receiving_and_only_the_proof_build_accepts_opt_in() {
        assert!(!proof_setting(Err(&env::VarError::NotPresent)).unwrap());
        assert!(!proof_setting(Ok("0")).unwrap());
        assert!(proof_setting(Ok("true")).is_err());
        if cfg!(feature = "preview-receiving-proof") {
            assert!(proof_setting(Ok("1")).unwrap());
        } else {
            assert!(proof_setting(Ok("1")).is_err());
        }
    }

    #[test]
    fn material_allocation_requires_a_separate_explicit_epoch() {
        let id = Uuid::new_v4();
        let text = id.to_string();
        assert_eq!(
            allocation_epoch(Err(&env::VarError::NotPresent), true).unwrap(),
            None
        );
        assert!(allocation_epoch(Ok(&text), false).is_err());
        assert!(allocation_epoch(Ok("1"), true).is_err());
        assert!(allocation_epoch(Ok(&id.simple().to_string()), true).is_err());
        assert_eq!(allocation_epoch(Ok(&text), true).unwrap(), Some(id));
    }
}
