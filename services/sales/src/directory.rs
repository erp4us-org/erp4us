use crate::{
    READ, Sales,
    domain::valid_sku,
    scope, storage,
    store::directory::{Entry, Filter},
};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Search {
    order_number: Option<String>,
    order_id: Option<Uuid>,
    customer_id: Option<Uuid>,
    customer_code: Option<String>,
    sku: Option<String>,
    after: Option<Uuid>,
    limit: Option<u8>,
}

#[derive(Serialize)]
pub(crate) struct Page {
    items: Vec<Entry>,
    next_after: Option<Uuid>,
}

impl Search {
    fn filter(self) -> Result<Option<Filter>, StatusCode> {
        let malformed = self
            .order_number
            .as_deref()
            .is_some_and(|number| !valid_number(number))
            || self.order_id.is_some_and(|id| id.is_nil())
            || self.customer_id.is_some_and(|id| id.is_nil())
            || self
                .customer_code
                .as_deref()
                .is_some_and(|code| code.len() > 32 || !valid_sku(code))
            || self.sku.as_deref().is_some_and(|sku| !valid_sku(sku));
        if malformed {
            return Err(StatusCode::BAD_REQUEST);
        }
        let mut filters = [
            self.order_number.map(Filter::Number),
            self.order_id.map(Filter::OrderId),
            self.customer_id.map(Filter::CustomerId),
            self.customer_code.map(Filter::CustomerCode),
            self.sku.map(Filter::Sku),
        ]
        .into_iter()
        .flatten();
        let filter = filters.next();
        if filters.next().is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(filter)
    }
}

fn valid_number(number: &str) -> bool {
    number.strip_prefix("SO-").is_some_and(|digits| {
        (8..=19).contains(&digits.len())
            && digits.bytes().all(|byte| byte.is_ascii_digit())
            && digits != "00000000"
            && (digits.len() == 8 || !digits.starts_with('0'))
    })
}

pub(crate) async fn list(
    State(app): State<Sales>,
    headers: HeaderMap,
    query: Result<Query<Search>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page>, StatusCode> {
    let scope = scope(&app.auth, &headers, READ)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let limit = query.limit.unwrap_or(25);
    let after = query.after;
    if !(1..=50).contains(&limit) || after.is_some_and(|id| id.is_nil()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (items, next_after) = app
        .orders
        .directory(scope, query.filter()?, after, usize::from(limit))
        .await
        .map_err(storage)?;
    Ok(Json(Page { items, next_after }))
}
