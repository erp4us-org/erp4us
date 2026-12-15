//! The assistant's typed read tools over Articles: search with filters and sort, and what an
//! Article costs at which supplier. Registry discovers them at `GET /v1/assistant/tools`; each
//! runs with the caller's own credentials and permission.
use crate::{
    article_commercial::Kind,
    article_search::Query,
    domain::{Article, Scope},
    http::{problem, unavailable},
    store::Store,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use erp4us_assistant_tools::{
    CATALOG_PATH, Catalog, Column, ColumnType, Param, ParamType, Spec, Table,
};
use erp4us_identity::{Auth, Denial};
use erp4us_values::UnitPrice;
use mongodb::bson::{Document, doc};
use serde_json::{Map, Value, json};
use std::{cmp::Ordering, collections::BTreeMap, time::Duration};
use tokio::time::timeout;
use uuid::Uuid;

const ARTICLE_READ: &str = "master-data.article.read";
const PARTNER_READ: &str = "master-data.partner.read";
const DEADLINE: Duration = Duration::from_secs(5);
/// Filters and sorting consider at most this many matching Articles.
const CANDIDATES: i64 = 1000;
const KINDS: [&str; 4] = ["machine", "spare_part", "bought_in_part", "service"];

fn article_search() -> Spec {
    Spec {
        name: "article_search".into(),
        description: "Find articles by words of their SKU or name, by a list of SKUs (for \
                      example from the previous result) and by kind, sorted by SKU, name, sales \
                      price or purchase price. Without text or SKUs it lists all articles."
            .into(),
        permission: ARTICLE_READ.into(),
        kind: "article".into(),
        parameters: vec![
            Param::new("text", ParamType::Text, "Words or the SKU of the article"),
            Param::new("skus", ParamType::Texts, "Only these SKUs"),
            Param::new("kind", ParamType::Choice, "Only articles of this kind").choices(&KINDS),
            Param::new(
                "sort",
                ParamType::Choice,
                "Order of the rows; prices ascending, articles without a price last",
            )
            .choices(&["sku", "name", "sales_price", "purchase_price"]),
            Param::new(
                "limit",
                ParamType::Integer,
                "At most this many rows (default 25)",
            )
            .maximum(50),
        ],
        columns: vec![
            Column::new("sku", "SKU", ColumnType::Text),
            Column::new("name", "Name", ColumnType::Text),
            Column::new("kind", "Kind", ColumnType::Text),
            Column::new("sales_price", "Sales price", ColumnType::Money),
            Column::new("purchase_price", "Purchase price", ColumnType::Money),
        ],
    }
}

fn article_prices() -> Spec {
    Spec {
        name: "article_prices".into(),
        description: "What an article costs: its sales price and the purchase price, lead time \
                      and article number at its preferred supplier."
            .into(),
        permission: ARTICLE_READ.into(),
        kind: "article".into(),
        parameters: vec![
            Param::new("sku", ParamType::Text, "The SKU of one article"),
            Param::new("skus", ParamType::Texts, "The SKUs of several articles").maximum(50),
        ],
        columns: vec![
            Column::new("sku", "SKU", ColumnType::Text),
            Column::new("name", "Name", ColumnType::Text),
            Column::new("sales_price", "Sales price", ColumnType::Money),
            Column::new("purchase_price", "Purchase price", ColumnType::Money),
            Column::new("supplier", "Supplier", ColumnType::Text),
            Column::new(
                "supplier_article_number",
                "Supplier article number",
                ColumnType::Text,
            ),
            Column::new("lead_time_days", "Lead time (days)", ColumnType::Number),
        ],
    }
}

fn specs() -> [Spec; 2] {
    [article_search(), article_prices()]
}

pub(crate) fn routes(auth: &Auth) -> Router<Store> {
    let catalog_auth = auth.clone();
    let run_auth = auth.clone();
    Router::new()
        .route(
            CATALOG_PATH,
            get(move |headers: HeaderMap| async move { catalog(&catalog_auth, &headers) }),
        )
        .route(
            "/v1/assistant/tools/{name}",
            post(
                move |State(store): State<Store>,
                      Path(name): Path<String>,
                      headers: HeaderMap,
                      body: Bytes| async move {
                    let mut response = run(&run_auth, &store, &name, &headers, &body).await;
                    response
                        .headers_mut()
                        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    response
                },
            ),
        )
}

fn denied(denial: Denial) -> Response {
    match denial {
        Denial::Unauthenticated => (
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            problem(
                StatusCode::UNAUTHORIZED,
                "A valid bearer access token is required",
            ),
        )
            .into_response(),
        Denial::InvalidScope => problem(
            StatusCode::BAD_REQUEST,
            "Valid tenant and organization headers are required",
        ),
        Denial::Forbidden => problem(
            StatusCode::FORBIDDEN,
            "Operation not permitted in the requested scope",
        ),
    }
}

/// The tools the caller may run in the requested scope.
fn catalog(auth: &Auth, headers: &HeaderMap) -> Response {
    let mut tools = Vec::new();
    for spec in specs() {
        match auth.authorize(headers, &spec.permission) {
            Ok(_) => tools.push(spec),
            Err(Denial::Forbidden) => {}
            Err(denial) => return denied(denial),
        }
    }
    Json(Catalog { tools }).into_response()
}

async fn run(auth: &Auth, store: &Store, name: &str, headers: &HeaderMap, body: &[u8]) -> Response {
    let Some(spec) = specs().into_iter().find(|spec| spec.name == name) else {
        return problem(StatusCode::NOT_FOUND, "Unknown assistant tool");
    };
    let scope = match auth.authorize(headers, &spec.permission) {
        Ok(scope) => scope,
        Err(denial) => return denied(denial),
    };
    let Ok(arguments) = serde_json::from_slice::<Value>(body) else {
        return problem(StatusCode::BAD_REQUEST, "Arguments must be a JSON object");
    };
    let arguments = match spec.arguments(&arguments) {
        Ok(arguments) => arguments,
        Err(detail) => return problem(StatusCode::UNPROCESSABLE_ENTITY, detail),
    };
    let partners = auth.authorize(headers, PARTNER_READ).is_ok();
    let result = timeout(DEADLINE, async {
        match spec.name.as_str() {
            "article_search" => search(store, scope, &spec, arguments).await,
            _ => prices(store, scope, &spec, arguments, partners).await,
        }
    })
    .await;
    match result {
        Ok(Ok(Ok(table))) => Json(table).into_response(),
        Ok(Ok(Err(detail))) => problem(StatusCode::UNPROCESSABLE_ENTITY, detail),
        Ok(Err(error)) => unavailable("assistant_tool", error),
        Err(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "Persistence unavailable"),
    }
}

type Outcome = mongodb::error::Result<Result<Table, &'static str>>;

fn texts(arguments: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    let list = arguments.get(key)?.as_array()?;
    Some(
        list.iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
    )
}

fn price(price: Option<&UnitPrice>) -> Option<Value> {
    price.and_then(|price| serde_json::to_value(price).ok())
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Machine => "machine",
        Kind::SparePart => "spare_part",
        Kind::BoughtInPart => "bought_in_part",
        Kind::Service => "service",
    }
}

/// Prices of one currency compare by amount; articles without a price come last.
fn by_price(left: Option<&UnitPrice>, right: Option<&UnitPrice>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left
            .currency
            .to_string()
            .cmp(&right.currency.to_string())
            .then_with(|| left.amount.cmp(&right.amount)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

async fn search(
    store: &Store,
    scope: Scope,
    spec: &Spec,
    arguments: Map<String, Value>,
) -> Outcome {
    // Text matches and listed SKUs narrow the Articles together.
    let mut wanted: Option<Vec<String>> = None;
    if let Some(text) = arguments.get("text").and_then(Value::as_str) {
        let Some(query) = Query::text(text) else {
            return Ok(Err("The search text is not valid"));
        };
        let found = store.search_articles(scope, query, 100).await?;
        wanted = Some(
            found
                .matches
                .into_iter()
                .map(|article| article.sku)
                .collect(),
        );
    }
    if let Some(listed) = texts(&arguments, "skus") {
        let listed: Vec<String> = listed.iter().map(|sku| sku.to_ascii_uppercase()).collect();
        wanted = Some(match wanted {
            Some(found) => found
                .into_iter()
                .filter(|sku| listed.contains(sku))
                .collect(),
            None => listed,
        });
    }
    let mut filter = Store::scope_selector(scope);
    if let Some(skus) = wanted {
        filter.insert("sku", doc! { "$in": skus });
    }
    if let Some(kind) = arguments.get("kind").and_then(Value::as_str) {
        filter.insert("commercial.kind", kind);
    }
    let mut articles = read(store, filter.clone()).await?;
    let total = if articles.len() < CANDIDATES as usize {
        articles.len() as u64
    } else {
        store.articles().count_documents(filter).await?
    };
    let sales = |article: &Article| {
        article
            .commercial
            .as_ref()
            .and_then(|c| c.facts.sales_price.clone())
    };
    let purchase = |article: &Article| {
        article
            .commercial
            .as_ref()
            .and_then(|c| c.facts.purchase_price.clone())
    };
    match arguments.get("sort").and_then(Value::as_str) {
        Some("name") => articles.sort_by(|l, r| l.name.cmp(&r.name).then(l.sku.cmp(&r.sku))),
        Some("sales_price") => articles
            .sort_by(|l, r| by_price(sales(l).as_ref(), sales(r).as_ref()).then(l.sku.cmp(&r.sku))),
        Some("purchase_price") => articles.sort_by(|l, r| {
            by_price(purchase(l).as_ref(), purchase(r).as_ref()).then(l.sku.cmp(&r.sku))
        }),
        _ => articles.sort_by(|l, r| l.sku.cmp(&r.sku)),
    }
    let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
    let rows = articles
        .iter()
        .take(limit)
        .map(|article| {
            let facts = article.commercial.as_ref().map(|c| &c.facts);
            row(json!({
                "sku": article.sku,
                "name": article.name,
                "kind": facts.map(|f| kind_name(f.kind)),
                "sales_price": price(facts.and_then(|f| f.sales_price.as_ref())),
                "purchase_price": price(facts.and_then(|f| f.purchase_price.as_ref())),
            }))
        })
        .collect();
    Ok(Ok(Table::new(spec, arguments, rows, total)))
}

async fn prices(
    store: &Store,
    scope: Scope,
    spec: &Spec,
    arguments: Map<String, Value>,
    partners: bool,
) -> Outcome {
    let mut skus = texts(&arguments, "skus").unwrap_or_default();
    if let Some(sku) = arguments.get("sku").and_then(Value::as_str) {
        skus.insert(0, sku.to_owned());
    }
    if skus.is_empty() {
        return Ok(Err("Name an article by its SKU"));
    }
    // A person may write the SKU in lower case; SKUs are stored in upper case.
    let skus: Vec<String> = skus.iter().map(|sku| sku.to_ascii_uppercase()).collect();
    let mut filter = Store::scope_selector(scope);
    filter.insert("sku", doc! { "$in": &skus });
    let mut articles = read(store, filter).await?;
    articles.sort_by_key(|article| skus.iter().position(|sku| *sku == article.sku));
    let suppliers: Vec<Uuid> = articles
        .iter()
        .filter_map(|article| {
            Some(
                article
                    .commercial
                    .as_ref()?
                    .facts
                    .preferred_supplier
                    .as_ref()?
                    .partner_id,
            )
        })
        .collect();
    let names = if partners {
        partner_names(store, scope, &suppliers).await?
    } else {
        BTreeMap::new()
    };
    let rows: Vec<_> = articles
        .iter()
        .map(|article| {
            let facts = article.commercial.as_ref().map(|c| &c.facts);
            let supplier = facts.and_then(|f| f.preferred_supplier.as_ref());
            row(json!({
                "sku": article.sku,
                "name": article.name,
                "sales_price": price(facts.and_then(|f| f.sales_price.as_ref())),
                "purchase_price": price(facts.and_then(|f| f.purchase_price.as_ref())),
                "supplier": supplier.and_then(|s| names.get(&s.partner_id)),
                "supplier_article_number": supplier.and_then(|s| s.supplier_article_number.as_ref()),
                "lead_time_days": supplier.map(|s| s.lead_time_days),
            }))
        })
        .collect();
    let total = rows.len() as u64;
    Ok(Ok(Table::new(spec, arguments, rows, total)))
}

/// A row without its empty cells.
fn row(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(cells) => cells.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => Map::new(),
    }
}

async fn read(store: &Store, filter: Document) -> mongodb::error::Result<Vec<Article>> {
    let mut cursor = store
        .articles()
        .find(filter)
        .sort(doc! { "sku": 1 })
        .collation(Store::binary_collation())
        .limit(CANDIDATES)
        .await?;
    let mut articles = Vec::new();
    while cursor.advance().await? {
        articles.push(cursor.deserialize_current()?);
    }
    Ok(articles)
}

async fn partner_names(
    store: &Store,
    scope: Scope,
    ids: &[Uuid],
) -> mongodb::error::Result<BTreeMap<Uuid, String>> {
    let mut filter = Store::scope_selector(scope);
    filter.insert(
        "_id",
        doc! { "$in": ids.iter().map(ToString::to_string).collect::<Vec<_>>() },
    );
    let mut cursor = store
        .database()
        .collection::<Document>("partners")
        .find(filter)
        .projection(doc! { "_id": 1, "name": 1 })
        .await?;
    let mut names = BTreeMap::new();
    while cursor.advance().await? {
        let partner = cursor.deserialize_current()?;
        if let (Some(id), Ok(name)) = (
            partner
                .get_str("_id")
                .ok()
                .and_then(|id| Uuid::try_parse(id).ok()),
            partner.get_str("name"),
        ) {
            names.insert(id, name.to_owned());
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_is_valid() {
        for spec in specs() {
            assert!(spec.valid(), "{}", spec.name);
        }
    }
}
