//! The assistant's typed read tool over stock: how much of each article is on hand and
//! available across all warehouses. It runs the stock directory read with the caller's own
//! credentials.
use super::directory::{self, Filter, Order, Sku, Sort};
use crate::{query::Inventory, values::count_unit};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use erp4us_assistant_tools::{
    CATALOG_PATH, Catalog, Column, ColumnType, Param, ParamType, Spec, Table, quantity,
};
use erp4us_identity::Denial;
use serde_json::{Map, Value, json};
use std::time::Duration;

const DIRECTORY_READ: &str = "inventory.warehouse-stock.directory.read";
/// Stock rows read per article: one per warehouse location holding it.
const ROWS_PER_ARTICLE: usize = 50;

fn stock_spec() -> Spec {
    Spec {
        name: "article_stock".into(),
        description: "How much of each article is in stock over all warehouses: on hand and \
                      available (not reserved). With in_stock only the articles that have stock."
            .into(),
        permission: DIRECTORY_READ.into(),
        kind: "article".into(),
        parameters: vec![
            Param::new(
                "skus",
                ParamType::Texts,
                "The SKUs, for example from the previous result",
            )
            .required()
            .maximum(50),
            Param::new(
                "in_stock",
                ParamType::Boolean,
                "Only articles with stock on hand or available",
            ),
        ],
        columns: vec![
            Column::new("sku", "SKU", ColumnType::Text),
            Column::new("on_hand", "On hand", ColumnType::Quantity),
            Column::new("available", "Available", ColumnType::Quantity),
        ],
    }
}

pub(super) fn routes(router: Router<Inventory>) -> Router<Inventory> {
    router
        .route(CATALOG_PATH, get(catalog))
        .route("/v1/assistant/tools/{name}", post(run))
}

fn denied(denial: Denial) -> StatusCode {
    match denial {
        Denial::Unauthenticated => StatusCode::UNAUTHORIZED,
        Denial::InvalidScope => StatusCode::BAD_REQUEST,
        Denial::Forbidden => StatusCode::FORBIDDEN,
    }
}

/// The tools the caller may run in the requested scope.
async fn catalog(
    State(state): State<Inventory>,
    headers: HeaderMap,
) -> Result<Json<Catalog>, StatusCode> {
    let spec = stock_spec();
    let tools = match state.auth.authorize(&headers, &spec.permission) {
        Ok(_) => vec![spec],
        Err(Denial::Forbidden) => Vec::new(),
        Err(denial) => return Err(denied(denial)),
    };
    Ok(Json(Catalog { tools }))
}

async fn run(
    State(state): State<Inventory>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Table>, StatusCode> {
    let spec = stock_spec();
    if spec.name != name {
        return Err(StatusCode::NOT_FOUND);
    }
    let scope = state
        .auth
        .authorize(&headers, &spec.permission)
        .map_err(denied)?;
    let arguments = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|arguments| spec.arguments(&arguments).ok())
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let skus: Vec<String> = arguments["skus"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sku| sku.as_str().map(str::to_ascii_uppercase))
        .collect();
    let in_stock = arguments.get("in_stock") == Some(&Value::Bool(true));
    let read = async {
        let mut rows = Vec::new();
        for sku in skus {
            let filter = Filter {
                sku: Some(Sku::Exact(sku.clone())),
                revision: None,
                warehouse: None,
                location: None,
                placement: None,
                include_empty: false,
                sort: Sort::Article,
                order: Order::Asc,
            };
            let page = directory::list(&state.db, scope, filter, None, ROWS_PER_ARTICLE).await?;
            let page = serde_json::to_value(&page).unwrap_or_default();
            let sum = |key: &str| -> i64 {
                page["rows"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|row| row[key].as_str()?.parse::<i64>().ok())
                    .sum()
            };
            let (on_hand, available) = (sum("physical"), sum("available"));
            if in_stock && on_hand <= 0 && available <= 0 {
                continue;
            }
            let unit = count_unit();
            rows.push(row(json!({
                "sku": sku,
                "on_hand": quantity(&on_hand.to_string(), unit),
                "available": quantity(&available.to_string(), unit),
            })));
        }
        Ok::<_, mongodb::error::Error>(rows)
    };
    let rows = tokio::time::timeout(Duration::from_secs(8), read)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(super::http::storage_status)?;
    let total = rows.len() as u64;
    Ok(Json(Table::new(&spec, arguments, rows, total)))
}

fn row(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(cells) => cells,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_catalog_is_valid() {
        assert!(super::stock_spec().valid());
    }
}
