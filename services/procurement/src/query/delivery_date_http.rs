//! When a quotation or a Sales order can be delivered (#685). A read: it reserves, orders and
//! stores nothing. The rule is in `order_purchasing::delivery`; this joins its inputs from the
//! owners: Inventory's stock and waiting lines, this service's purchase orders with their
//! confirmed dates, and the preferred supplier's lead time from Master Data.
use super::{
    Api, LOOKUP_TIMEOUT, before, bounded,
    order_purchasing_http::{bearer, body, id, reader, today},
};
use crate::{
    Scope,
    material_plan::revision,
    order_purchasing::{
        OrderState, Part, Pieces,
        delivery::{Demand, Origin, Source, Supply, Undated, line_date, order_date},
        owners::{self, ArticleStock},
    },
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    routing::{get, post},
};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tokio::time::Instant;
use uuid::Uuid;

const MAX_LINES: usize = 50;
const BODY_LIMIT: usize = 8 * 1024;

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route(
            "/v1/procurement/delivery-date-proposal",
            post(propose_for_lines).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route(
            "/v1/procurement/sales-orders/{order_id}/delivery-date-proposal",
            get(propose_for_order),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ask {
    lines: Vec<AskedLine>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskedLine {
    sku: String,
    #[serde(default)]
    product_revision: Option<String>,
    quantity: Pieces,
}

/// One line to date: how much is reserved already, how much is still needed, and where the
/// line stands among the order lines waiting for the same article.
struct Wanted {
    line_id: Option<Uuid>,
    part: Part,
    reserved: i64,
    need: i64,
    /// `None`: a new line, behind everything that waits already.
    queued: Option<(Uuid, Uuid)>,
}

#[derive(Serialize)]
struct LineView {
    #[serde(skip_serializing_if = "Option::is_none")]
    line_id: Option<Uuid>,
    sku: String,
    product_revision: Option<String>,
    name: Option<String>,
    quantity: Pieces,
    delivery_date: Option<String>,
    unknown: Option<Undated>,
    sources: Vec<Source>,
}

#[derive(Serialize)]
struct Proposed {
    today: String,
    /// The latest line date; `null` if any line has no date.
    delivery_date: Option<String>,
    lines: Vec<LineView>,
}

#[derive(Serialize)]
struct OrderProposed {
    sales_order_id: Uuid,
    sales_revision: Option<i64>,
    blocked: bool,
    #[serde(flatten)]
    proposed: Proposed,
}

async fn propose_for_lines(
    State(api): State<Api>,
    request: Request,
) -> Result<Json<Proposed>, StatusCode> {
    let headers = request.headers().clone();
    let scope = reader(&api, &headers, true)?;
    let bearer = bearer(&headers)?;
    let ask: Ask = body(&api, request).await?;
    if !(1..=MAX_LINES).contains(&ask.lines.len())
        || ask.lines.iter().any(|line| {
            !erp4us_article_code::is_valid(&line.sku)
                || line.quantity.0 == 0
                || line
                    .product_revision
                    .as_deref()
                    .is_some_and(|value| !revision(value))
        })
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let wanted = ask
        .lines
        .into_iter()
        .map(|line| Wanted {
            line_id: None,
            part: Part {
                offered_version: None,
                sku: line.sku,
                product_revision: line.product_revision,
            },
            reserved: 0,
            need: line.quantity.0,
            queued: None,
        })
        .collect();
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    bounded(&api.operations.clone(), deadline, async move {
        Ok(Json(
            propose(&api, &bearer, scope, wanted, true, deadline).await?,
        ))
    })
    .await
}

async fn propose_for_order(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(order_id): Path<String>,
) -> Result<Json<OrderProposed>, StatusCode> {
    let scope = reader(&api, &headers, true)?;
    let order_id = id(&order_id)?;
    let bearer = bearer(&headers)?;
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    bounded(&api.operations.clone(), deadline, async move {
        let coverage = api.inventory.coverage(&bearer, scope, order_id).await?;
        if coverage.state == OrderState::Cancelled {
            return Err(StatusCode::CONFLICT);
        }
        before(deadline)?;
        let wanted = coverage
            .lines
            .iter()
            .map(|line| Wanted {
                line_id: Some(line.line_id),
                part: Part {
                    offered_version: line.offered_version.clone(),
                    sku: line.sku.clone(),
                    product_revision: line.product_revision.clone(),
                },
                reserved: line.reserved.0,
                need: line.outstanding.0,
                queued: Some((order_id, line.line_id)),
            })
            .collect();
        let proposed = propose(&api, &bearer, scope, wanted, false, deadline).await?;
        Ok(Json(OrderProposed {
            sales_order_id: order_id,
            sales_revision: coverage.sales_revision,
            blocked: coverage.blocked,
            proposed,
        }))
    })
    .await
}

fn date(value: &str) -> Result<Date, StatusCode> {
    value.parse().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

/// Free stock, then the open purchase order lines by due date: the date this service has for
/// the line (confirmed, else expected), else the expected date Inventory knows.
fn supply_of(
    stock: Option<&ArticleStock>,
    due: &HashMap<(Uuid, Uuid), (String, bool)>,
    today: Date,
) -> Result<Vec<Supply>, StatusCode> {
    let Some(stock) = stock else {
        return Ok(Vec::new());
    };
    let free: i64 = stock.warehouses.iter().map(|w| w.available.0).sum();
    let mut orders = Vec::new();
    for receipt in stock.warehouses.iter().flat_map(|w| &w.purchase_orders) {
        if receipt.open.0 == 0 {
            continue;
        }
        let (when, confirmed) = match due.get(&(receipt.purchase_order_id, receipt.line_id)) {
            Some((when, confirmed)) => (date(when)?, *confirmed),
            None => match &receipt.expected_date {
                Some(when) => (date(when)?, false),
                // Nobody knows when it comes; it cannot promise a date.
                None => continue,
            },
        };
        orders.push(Supply {
            date: when,
            quantity: receipt.open.0,
            origin: Origin::PurchaseOrder {
                purchase_order_id: receipt.purchase_order_id,
                purchase_order_number: receipt.purchase_order_number.clone(),
                confirmed,
            },
        });
    }
    orders.sort_by_key(|supply| {
        let Origin::PurchaseOrder {
            purchase_order_id, ..
        } = &supply.origin
        else {
            return (supply.date, Uuid::nil());
        };
        (supply.date, *purchase_order_id)
    });
    let mut supply = Vec::with_capacity(orders.len() + 1);
    if free > 0 {
        supply.push(Supply {
            date: today,
            quantity: free,
            origin: Origin::Stock,
        });
    }
    supply.extend(orders);
    Ok(supply)
}

/// What the lines waiting before this one still need. A new line waits behind all of them.
fn waiting_ahead(stock: Option<&ArticleStock>, queued: Option<(Uuid, Uuid)>) -> i64 {
    let Some(stock) = stock else {
        return 0;
    };
    if let Some((order_id, line_id)) = queued {
        for warehouse in &stock.warehouses {
            if let Some(position) = warehouse
                .orders
                .iter()
                .position(|line| (line.sales_order_id, line.line_id) == (order_id, line_id))
            {
                return warehouse.orders[..position]
                    .iter()
                    .map(|line| line.outstanding.0)
                    .sum();
            }
        }
    }
    stock
        .warehouses
        .iter()
        .flat_map(|w| &w.orders)
        .filter(|line| {
            queued.is_none_or(|(order, id)| (line.sales_order_id, line.line_id) != (order, id))
        })
        .map(|line| line.outstanding.0)
        .sum()
}

async fn propose(
    api: &Api,
    bearer: &HeaderValue,
    scope: Scope,
    wanted: Vec<Wanted>,
    any_revision: bool,
    deadline: Instant,
) -> Result<Proposed, StatusCode> {
    let today = today();
    let mut parts: Vec<Part> = wanted.iter().map(|line| line.part.clone()).collect();
    parts.sort();
    parts.dedup();
    let stocks = owners::article_stocks(
        &api.inventory,
        bearer,
        scope,
        parts.iter().cloned(),
        any_revision,
    )
    .await?;
    before(deadline)?;
    let mut skus: Vec<String> = parts.iter().map(|part| part.sku.clone()).collect();
    skus.dedup();
    let facts = owners::articles(bearer, scope, skus.into_iter()).await?;
    before(deadline)?;
    let suppliers = owners::suppliers(
        bearer,
        scope,
        facts
            .values()
            .flatten()
            .filter_map(|facts| facts.preferred_supplier.as_ref())
            .map(|supplier| supplier.partner_id),
    )
    .await?;
    before(deadline)?;
    let mut ids: Vec<Uuid> = stocks
        .values()
        .flatten()
        .flat_map(|stock| &stock.warehouses)
        .flat_map(|w| &w.purchase_orders)
        .map(|receipt| receipt.purchase_order_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let due = api
        .order_purchases
        .due_dates(scope, &ids)
        .await
        .map_err(StatusCode::from)?;
    let mut supplies = HashMap::new();
    for part in &parts {
        let stock = stocks.get(part).and_then(Option::as_ref);
        supplies.insert(part.clone(), supply_of(stock, &due, today)?);
    }
    // Earlier new lines of the same article in this question come first.
    let mut asked_before: HashMap<Part, i64> = HashMap::new();
    let mut dates = Vec::with_capacity(wanted.len());
    let mut lines = Vec::with_capacity(wanted.len());
    for line in wanted {
        let stock = stocks.get(&line.part).and_then(Option::as_ref);
        let mut ahead = waiting_ahead(stock, line.queued);
        if line.queued.is_none() {
            let before = asked_before.entry(line.part.clone()).or_default();
            ahead += *before;
            *before += line.need;
        }
        let article = facts.get(&line.part.sku).and_then(Option::as_ref);
        let purchase = match article {
            None => Err(Undated::UnknownArticle),
            Some(article) => match &article.preferred_supplier {
                None => Err(Undated::NoLeadTime),
                Some(preferred) => suppliers
                    .get(&preferred.partner_id)
                    .map(|supplier| (supplier, preferred.lead_time_days))
                    .ok_or(Undated::SupplierUnavailable),
            },
        };
        let dated = line_date(
            today,
            Demand {
                reserved: line.reserved,
                need: line.need,
                ahead,
                supply: supplies.get(&line.part).map_or(&[][..], Vec::as_slice),
                purchase,
            },
        );
        lines.push(LineView {
            line_id: line.line_id,
            name: article.map(|article| article.name.clone()),
            sku: line.part.sku,
            product_revision: line.part.product_revision,
            quantity: Pieces(line.reserved + line.need),
            delivery_date: dated.date.map(|date| date.to_string()),
            unknown: dated.unknown,
            sources: dated.sources.clone(),
        });
        dates.push(dated);
    }
    Ok(Proposed {
        today: today.to_string(),
        delivery_date: order_date(&dates).map(|date| date.to_string()),
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order_purchasing::owners::{ExpectedReceipt, WaitingLine, WarehouseStock};

    fn stock() -> ArticleStock {
        let waiting = |n: u128, outstanding| WaitingLine {
            sales_order_id: Uuid::from_u128(n),
            line_id: Uuid::from_u128(n + 100),
            outstanding: Pieces(outstanding),
        };
        let receipt = |n: u128, expected: Option<&str>, open| ExpectedReceipt {
            purchase_order_id: Uuid::from_u128(n),
            purchase_order_number: Some(format!("PO-{n:08}")),
            line_id: Uuid::from_u128(n + 100),
            expected_date: expected.map(str::to_owned),
            open: Pieces(open),
        };
        ArticleStock {
            sku: "MB-GUIDE".into(),
            product_revision: None,
            warehouses: vec![WarehouseStock {
                available: Pieces(1),
                orders: vec![waiting(1, 2), waiting(2, 3)],
                purchase_orders: vec![
                    receipt(7, Some("2027-01-20"), 4),
                    receipt(8, Some("2027-01-02"), 2),
                    receipt(9, None, 5),
                    receipt(10, Some("2027-01-01"), 0),
                ],
            }],
        }
    }

    #[test]
    fn supply_is_free_stock_then_purchase_orders_by_their_due_date() {
        let today = Date::constant(2026, 12, 15);
        let due = HashMap::from([(
            (Uuid::from_u128(7), Uuid::from_u128(107)),
            ("2026-12-28".to_owned(), true),
        )]);
        let supply = supply_of(Some(&stock()), &due, today).unwrap();
        let dated: Vec<_> = supply
            .iter()
            .map(|supply| (supply.date.to_string(), supply.quantity))
            .collect();
        // The confirmed date replaces Inventory's expected date; an order without any date
        // and a fully received line promise nothing.
        assert_eq!(
            dated,
            [
                ("2026-12-15".to_owned(), 1),
                ("2026-12-28".to_owned(), 4),
                ("2027-01-02".to_owned(), 2)
            ]
        );
        assert!(supply_of(None, &due, today).unwrap().is_empty());
    }

    #[test]
    fn a_new_line_waits_behind_every_waiting_line_and_an_order_line_keeps_its_place() {
        let stock = stock();
        assert_eq!(waiting_ahead(Some(&stock), None), 5);
        let second = Some((Uuid::from_u128(2), Uuid::from_u128(102)));
        assert_eq!(waiting_ahead(Some(&stock), second), 2);
        let first = Some((Uuid::from_u128(1), Uuid::from_u128(101)));
        assert_eq!(waiting_ahead(Some(&stock), first), 0);
        assert_eq!(waiting_ahead(None, None), 0);
    }
}
