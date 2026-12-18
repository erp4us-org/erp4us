//! Where each customer order stands: its stage in the company's order process and how it is
//! doing (ok, at risk, blocked), for the order board and the process bar of the order file.
//!
//! The stage comes from what Sales keeps (confirmation, shipments, invoices, payments). Before
//! anything ships, Procurement's view of the order adds the supply: whether every part is
//! reserved or on order (else blocked) and whether a purchase order is due after the order
//! (at risk). Procurement is read with the caller's token; without it the order stays in
//! procurement and the board names Procurement as incomplete.
use crate::{
    READ, Sales, invoice, scope, storage,
    store::{
        SavedOrder,
        invoice::SavedInvoice,
        timeline::{INVOICE, ORDER},
    },
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    routing::get,
};
use erp4us_identity::Scope;
use erp4us_owner_http::{
    Method, Request, Scope as OwnerScope,
    hyper_transport::{Peer, check_no_store_json_response},
};
use erp4us_record_file::{
    Actor, RecordRef, Title,
    stage::{Board, Health, Progress, Reason, RecordStage, Stage},
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::domain::{ShipmentStatus, Status, fulfillment, parse_date};

const OWNER_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const PROCUREMENT: (&str, &str) = ("procurement:8094", "procurement");
/// Registry knows who took over an open step (#826); it is optional, so without it cards have
/// no assignee.
const REGISTRY: (&str, &str) = ("registry-peer:8096", "registry-peer:8096");
/// Orders a board considers, newest first.
const MAX_ORDERS: usize = 300;
const PARALLEL_LOOKUPS: usize = 8;

const RECEIVED: &str = "received";
const PROCUREMENT_STAGE: &str = "procurement";
const SHIPMENT: &str = "shipment";
const INVOICING: &str = "invoicing";
const PAYMENT: &str = "payment";
const DONE: &str = "done";

/// The customer order process of a company that buys its parts. A production stage joins
/// when Manufacturing reports runs per order.
fn stages() -> Vec<Stage> {
    [
        (RECEIVED, "Order received"),
        (PROCUREMENT_STAGE, "Procurement"),
        (SHIPMENT, "Shipment"),
        (INVOICING, "Invoicing"),
        (PAYMENT, "Payment"),
        (DONE, "Done"),
    ]
    .into_iter()
    .map(|(id, text)| Stage::new(ORDER, id, text))
    .collect()
}

pub(crate) fn router() -> Router<Sales> {
    Router::new()
        .route("/v1/sales/board/{kind}", get(board))
        .route("/v1/sales/stage/{kind}/{id}", get(one))
}

/// What Procurement knows about the supply of one order.
#[derive(Default)]
pub(crate) struct Supply {
    /// Parts whose need is reserved in full, of all parts; `None` without availability.
    parts: Option<(u32, u32)>,
    /// Parts nobody reserved or ordered.
    missing: u32,
    purchases: Vec<Purchase>,
}

pub(crate) struct Purchase {
    record: RecordRef,
    /// The supplier's confirmed date, else the expected date.
    due: String,
    overdue: bool,
}

fn reason(severity: Health, key: &str, text: String, params: &[(&str, &str)]) -> Reason {
    Reason {
        severity,
        title: Title {
            key: key.to_owned(),
            params: params
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            text,
        },
        record: None,
    }
}

/// The card of one order; `None` for a cancelled order. `supply` is `None` when Procurement
/// was not asked or could not be read.
pub(crate) fn derive(
    order: &SavedOrder,
    invoices: &[&SavedInvoice],
    supply: Option<&Supply>,
    today: Date,
) -> Option<RecordStage> {
    let current = order.current();
    let offer = current.offer();
    let due = current.delivery_date().map(str::to_owned);
    let mut card = RecordStage {
        record: order.record(),
        title: offer.customer().name().to_owned(),
        subtitle: Some(offer.total_amount().to_string()),
        stage: RECEIVED.to_owned(),
        severity: Health::Ok,
        reasons: Vec::new(),
        due: due.clone(),
        assignee: None,
        progress: None,
        file: format!("/v1/sales/orders/{}/file", current.id),
    };
    match current.status() {
        Status::Cancelled => return None,
        Status::Draft => return Some(card),
        Status::Confirmed => {}
    }
    let shipped = fulfillment(&current, &order.shipments, &order.services_done);
    let status = shipped
        .as_ref()
        .map_or(ShipmentStatus::NotShipped, |f| f.status);
    let late = due
        .as_deref()
        .and_then(parse_date)
        .is_some_and(|due| due < today);
    match status {
        ShipmentStatus::Shipped => {
            let billed = order.billed_shipments().len() >= order.shipments.len();
            let open: Vec<&&SavedInvoice> = invoices
                .iter()
                .filter(|saved| saved.item(today).remaining.minor_units() != 0)
                .collect();
            card.stage = if !billed {
                INVOICING
            } else if !open.is_empty() {
                PAYMENT
            } else {
                DONE
            }
            .to_owned();
            for saved in open {
                let item = saved.item(today);
                if item.due_date < today.to_string() {
                    let mut overdue = reason(
                        Health::AtRisk,
                        "sales-order.reason.invoice-overdue",
                        format!(
                            "Invoice {} was due on {}",
                            item.invoice_number, item.due_date
                        ),
                        &[
                            ("invoice", &item.invoice_number),
                            ("due_date", &item.due_date),
                        ],
                    );
                    overdue.record = Some(saved.record());
                    card.reason(overdue);
                }
            }
            return Some(card);
        }
        ShipmentStatus::PartlyShipped => card.stage = SHIPMENT.to_owned(),
        ShipmentStatus::NotShipped => {
            card.stage = match supply.and_then(|supply| supply.parts) {
                Some((ready, total)) if ready == total => SHIPMENT,
                _ => PROCUREMENT_STAGE,
            }
            .to_owned();
        }
    }
    if let Some(lines) = shipped.as_ref().map(|f| &f.lines)
        && status == ShipmentStatus::PartlyShipped
    {
        card.progress = Some(Progress {
            done: lines
                .iter()
                .filter(|line| line.open.value.is_zero())
                .count() as u32,
            total: lines.len() as u32,
        });
    }
    if late {
        let due = due.as_deref().unwrap_or_default();
        card.reason(reason(
            Health::AtRisk,
            "sales-order.reason.late",
            format!("Delivery date {due} has passed"),
            &[("due_date", due)],
        ));
    }
    if status == ShipmentStatus::NotShipped
        && let Some(supply) = supply
    {
        if let Some((ready, total)) = supply.parts {
            card.progress = Some(Progress { done: ready, total });
        }
        if supply.missing > 0 {
            let missing = supply.missing.to_string();
            card.reason(reason(
                Health::Blocked,
                "sales-order.reason.missing-parts",
                format!("{missing} parts are neither in stock nor ordered"),
                &[("parts", &missing)],
            ));
        }
        for purchase in &supply.purchases {
            let number = purchase.record.number.clone().unwrap_or_default();
            let mut found = if purchase.overdue {
                Some(reason(
                    Health::AtRisk,
                    "sales-order.reason.purchase-overdue",
                    format!("Purchase order {number} is overdue since {}", purchase.due),
                    &[("purchase_order", &number), ("supply_date", &purchase.due)],
                ))
            } else {
                None
            };
            if let Some(due) = due.as_deref().filter(|due| purchase.due.as_str() > *due) {
                found = Some(reason(
                    Health::AtRisk,
                    "sales-order.reason.supply-after-due",
                    format!(
                        "Purchase order {number} arrives {} after the delivery date {due}",
                        purchase.due
                    ),
                    &[
                        ("purchase_order", &number),
                        ("supply_date", &purchase.due),
                        ("due_date", due),
                    ],
                ));
            }
            if let Some(mut found) = found {
                found.record = Some(purchase.record.clone());
                card.reason(found);
            }
        }
    }
    Some(card)
}

// --- Procurement --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Pieces {
    value: String,
}

impl Pieces {
    fn count(&self) -> Option<i64> {
        self.value.parse().ok()
    }
}

#[derive(Deserialize)]
struct PartAvailability {
    needed: Pieces,
    reserved: Pieces,
    missing: Pieces,
}

#[derive(Deserialize)]
struct Availability {
    parts: Vec<PartAvailability>,
}

#[derive(Deserialize)]
struct SupplierConfirmation {
    delivery_date: String,
}

#[derive(Deserialize)]
struct PurchaseOrder {
    purchase_order_id: Uuid,
    purchase_order_number: Option<String>,
    state: String,
    expected_date: String,
    overdue: bool,
    confirmation: Option<SupplierConfirmation>,
}

#[derive(Deserialize)]
struct PurchasePage {
    items: Vec<PurchaseOrder>,
}

async fn fetch<T: serde::de::DeserializeOwned>(
    path: String,
    query: Option<serde_json::Value>,
    bearer: &HeaderValue,
    scope: OwnerScope,
) -> Option<T> {
    fetch_from(PROCUREMENT, path, query, bearer, scope).await
}

async fn fetch_from<T: serde::de::DeserializeOwned>(
    (address, host): (&str, &str),
    path: String,
    query: Option<serde_json::Value>,
    bearer: &HeaderValue,
    scope: OwnerScope,
) -> Option<T> {
    let peer = Peer::new(address, host, OWNER_TIMEOUT).ok()?;
    let request = Request {
        method: Method::Get,
        path,
        query,
        body: None,
    };
    let result = peer
        .send(bearer, scope, request, MAX_RESPONSE_BYTES, &[200])
        .await;
    check_no_store_json_response(result, MAX_RESPONSE_BYTES, &[200]).ok()
}

/// Procurement's view of one order's supply, or `None` when it cannot be read.
async fn supply(order: Uuid, bearer: &HeaderValue, scope: OwnerScope) -> Option<Supply> {
    let (availability, purchases) = tokio::join!(
        fetch::<Availability>(
            format!("/v1/procurement/sales-orders/{order}/availability"),
            None,
            bearer,
            scope,
        ),
        fetch::<PurchasePage>(
            "/v1/procurement/order-purchase-orders".to_owned(),
            Some(serde_json::json!({"sales_order_id": order.to_string(), "limit": 50})),
            bearer,
            scope,
        ),
    );
    let (availability, purchases) = (availability?, purchases?);
    let mut parts = (0, 0);
    let mut missing = 0;
    for part in &availability.parts {
        let (needed, reserved, short) = (
            part.needed.count()?,
            part.reserved.count()?,
            part.missing.count()?,
        );
        parts.1 += 1;
        if reserved >= needed {
            parts.0 += 1;
        }
        if short > 0 {
            missing += 1;
        }
    }
    let purchases = purchases
        .items
        .into_iter()
        .filter(|order| matches!(order.state.as_str(), "draft" | "issued" | "partly_received"))
        .map(|order| Purchase {
            record: RecordRef::new(
                crate::store::timeline::PURCHASE_ORDER,
                order.purchase_order_id,
                order.purchase_order_number.as_deref(),
            ),
            due: order
                .confirmation
                .map_or(order.expected_date, |confirmation| {
                    confirmation.delivery_date
                }),
            overdue: order.overdue,
        })
        .collect();
    Some(Supply {
        parts: Some(parts),
        missing,
        purchases,
    })
}

// --- Registry: who took a step over --------------------------------------------------------

#[derive(Deserialize)]
struct TakenBy {
    id: String,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Taken {
    kind: String,
    record_id: Uuid,
    taken_over_by: TakenBy,
}

#[derive(Deserialize)]
struct TakenPage {
    items: Vec<Taken>,
}

/// Take-overs of order steps, read with the caller's token; none when Registry is not there.
async fn takers(bearer: &HeaderValue, scope: OwnerScope) -> Vec<Taken> {
    fetch_from::<TakenPage>(
        REGISTRY,
        "/v1/workspace/tasks/taken-over".to_owned(),
        Some(serde_json::json!({"record_kind": ORDER})),
        bearer,
        scope,
    )
    .await
    .map_or_else(Vec::new, |page| page.items)
}

/// Whether the work item kind is the card's current step; a take-over of a step that is done
/// does not name the person any more.
fn current_step(kind: &str, card: &RecordStage) -> bool {
    match kind {
        "sales-order-confirm" => card.stage == RECEIVED,
        "sales-order-blocked" => card.stage != RECEIVED && card.severity == Health::Blocked,
        "sales-order-at-risk" => card.stage != RECEIVED && card.severity == Health::AtRisk,
        _ => false,
    }
}

pub(crate) fn assign(cards: &mut [RecordStage], taken: &[Taken]) {
    for card in cards {
        card.assignee = taken
            .iter()
            .find(|taken| taken.record_id == card.record.id && current_step(&taken.kind, card))
            .map(|taken| Actor {
                id: Some(taken.taken_over_by.id.clone()),
                name: taken.taken_over_by.name.clone(),
            });
    }
}

// --- HTTP ---------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BoardQuery {
    stage: Option<String>,
    severity: Option<Health>,
    customer_id: Option<Uuid>,
    /// `YYYY-MM-DD`, inclusive.
    due_from: Option<String>,
    due_to: Option<String>,
}

/// One order's stage, with the process it moves through.
#[derive(Serialize)]
struct OneStage {
    stages: Vec<Stage>,
    item: RecordStage,
    incomplete: Vec<String>,
}

struct Reader {
    scope: Scope,
    invoices: bool,
    bearer: HeaderValue,
}

fn reader(app: &Sales, headers: &HeaderMap, kind: &str) -> Result<Reader, StatusCode> {
    if kind != ORDER {
        return Err(StatusCode::NOT_FOUND);
    }
    let scope = scope(&app.auth, headers, READ)?;
    Ok(Reader {
        scope,
        invoices: scope_ok(app, headers, invoice::VIEW),
        bearer: headers
            .get(header::AUTHORIZATION)
            .cloned()
            .ok_or(StatusCode::UNAUTHORIZED)?,
    })
}

fn scope_ok(app: &Sales, headers: &HeaderMap, permission: &str) -> bool {
    scope(&app.auth, headers, permission).is_ok()
}

fn owner(scope: Scope) -> OwnerScope {
    OwnerScope {
        tenant_id: scope.tenant,
        organization_id: scope.organization,
    }
}

/// Whether Procurement is needed to place the order: confirmed and nothing shipped yet.
fn needs_supply(order: &SavedOrder) -> bool {
    let current = order.current();
    current.status() == Status::Confirmed && order.shipments.is_empty()
}

/// The cards of these orders, reading Procurement for those not shipped yet.
async fn cards(
    orders: &[SavedOrder],
    invoices: &[SavedInvoice],
    reader: &Reader,
    today: Date,
    incomplete: &mut Vec<String>,
) -> Vec<RecordStage> {
    let scope = owner(reader.scope);
    let wanted: Vec<Option<Uuid>> = orders
        .iter()
        .map(|order| needs_supply(order).then_some(order.draft.id))
        .collect();
    let lookups = wanted.into_iter().map(|id| {
        let bearer = reader.bearer.clone();
        async move {
            match id {
                Some(id) => supply(id, &bearer, scope).await,
                None => None,
            }
        }
    });
    let supplies: Vec<Option<Supply>> = stream::iter(lookups)
        .buffered(PARALLEL_LOOKUPS)
        .collect()
        .await;
    let mut cards = Vec::new();
    for (order, supply) in orders.iter().zip(&supplies) {
        if needs_supply(order) && supply.is_none() && !incomplete.iter().any(|o| o == "procurement")
        {
            incomplete.push("procurement".to_owned());
        }
        let mine: Vec<&SavedInvoice> = invoices
            .iter()
            .filter(|saved| saved.invoice.order_id == order.draft.id)
            .collect();
        if let Some(card) = derive(order, &mine, supply.as_ref(), today) {
            cards.push(card);
        }
    }
    if !cards.is_empty() {
        assign(&mut cards, &takers(&reader.bearer, scope).await);
    }
    cards
}

async fn board(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path(kind): Path<String>,
    query: Result<Query<BoardQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Board>, StatusCode> {
    let reader = reader(&app, &headers, &kind)?;
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let stages = stages();
    let bad_date = |date: &Option<String>| date.as_deref().is_some_and(|d| parse_date(d).is_none());
    if query
        .stage
        .as_deref()
        .is_some_and(|stage| !stages.iter().any(|known| known.id == stage))
        || bad_date(&query.due_from)
        || bad_date(&query.due_to)
        || query.customer_id.is_some_and(|id| id.is_nil())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (orders, truncated) = app
        .orders
        .board_orders(reader.scope, query.customer_id, MAX_ORDERS)
        .await
        .map_err(storage)?;
    // Due filters first, so Procurement is asked only about orders the board shows.
    let in_range = |order: &SavedOrder| {
        let current = order.current();
        let due = current.delivery_date();
        query
            .due_from
            .as_deref()
            .is_none_or(|from| due.is_some_and(|due| due >= from))
            && query
                .due_to
                .as_deref()
                .is_none_or(|to| due.is_some_and(|due| due <= to))
    };
    let orders: Vec<SavedOrder> = orders.into_iter().filter(in_range).collect();
    let ids: Vec<Uuid> = orders.iter().map(|order| order.draft.id).collect();
    let mut incomplete = Vec::new();
    let invoices = if reader.invoices {
        app.orders
            .invoices_of_orders(reader.scope, &ids)
            .await
            .map_err(storage)?
    } else {
        incomplete.push(INVOICE.to_owned());
        Vec::new()
    };
    let today = OffsetDateTime::now_utc().date();
    let mut all = cards(&orders, &invoices, &reader, today, &mut incomplete).await;
    all.sort_by(|a, b| {
        (a.due.is_none(), &a.due, &a.record.number).cmp(&(
            b.due.is_none(),
            &b.due,
            &b.record.number,
        ))
    });
    let mut board = Board::new(ORDER, stages, all, |item| {
        query
            .stage
            .as_deref()
            .is_none_or(|stage| item.stage == stage)
            && query
                .severity
                .is_none_or(|severity| item.severity == severity)
    });
    board.truncated = truncated;
    board.incomplete = incomplete;
    Ok(Json(board))
}

async fn one(
    State(app): State<Sales>,
    headers: HeaderMap,
    Path((kind, id)): Path<(String, Uuid)>,
) -> Result<Json<OneStage>, StatusCode> {
    let reader = reader(&app, &headers, &kind)?;
    if id.is_nil() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let order = app
        .orders
        .get(reader.scope, id)
        .await
        .map_err(storage)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let mut incomplete = Vec::new();
    let invoices = if reader.invoices {
        app.orders
            .saved_order_invoices(reader.scope, id)
            .await
            .map_err(storage)?
    } else {
        incomplete.push(INVOICE.to_owned());
        Vec::new()
    };
    let today = OffsetDateTime::now_utc().date();
    let item = cards(
        std::slice::from_ref(&order),
        &invoices,
        &reader,
        today,
        &mut incomplete,
    )
    .await
    .pop()
    // A cancelled order is in no stage of the process.
    .ok_or(StatusCode::CONFLICT)?;
    Ok(Json(OneStage {
        stages: stages(),
        item,
        incomplete,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::timeline::tests::{confirmed, order};

    fn today() -> Date {
        parse_date("2026-12-18").unwrap()
    }

    fn purchase(due: &str, overdue: bool) -> Purchase {
        Purchase {
            record: RecordRef::new(
                "order-purchase-order",
                Uuid::from_u128(40),
                Some("PO-00000007"),
            ),
            due: due.into(),
            overdue,
        }
    }

    #[test]
    fn the_person_who_took_over_the_current_step_is_the_assignee() {
        let mut cards = vec![derive(&order(), &[], None, today()).unwrap()];
        let id = cards[0].record.id;
        let taken = |kind: &str| Taken {
            kind: kind.into(),
            record_id: id,
            taken_over_by: TakenBy {
                id: "00000000-0000-4000-8000-000000000001".into(),
                name: Some("Synthetic Person".into()),
            },
        };
        assign(&mut cards, &[taken("sales-order-blocked")]);
        assert_eq!(cards[0].assignee, None);
        assign(&mut cards, &[taken("sales-order-confirm")]);
        assert_eq!(
            cards[0].assignee.as_ref().and_then(|a| a.name.as_deref()),
            Some("Synthetic Person")
        );
    }

    #[test]
    fn a_draft_is_received_and_an_order_without_supply_facts_stays_in_procurement() {
        let draft = derive(&order(), &[], None, today()).unwrap();
        assert_eq!(
            (draft.stage.as_str(), draft.severity),
            (RECEIVED, Health::Ok)
        );
        assert_eq!(
            draft.file,
            "/v1/sales/orders/00000000-0000-0000-0000-000000000005/file"
        );
        let card = derive(&confirmed("2027-01-05"), &[], None, today()).unwrap();
        assert_eq!(
            (card.stage.as_str(), card.severity),
            (PROCUREMENT_STAGE, Health::Ok)
        );
        assert_eq!(card.due.as_deref(), Some("2027-01-05"));
        assert_eq!(card.title, "Synthetic");
    }

    #[test]
    fn a_part_nobody_ordered_blocks_and_a_late_supplier_date_puts_the_order_at_risk() {
        let order = confirmed("2027-01-05");
        let supply = Supply {
            parts: Some((8, 12)),
            missing: 1,
            purchases: vec![purchase("2027-01-10", false)],
        };
        let card = derive(&order, &[], Some(&supply), today()).unwrap();
        assert_eq!(card.stage, PROCUREMENT_STAGE);
        assert_eq!(card.severity, Health::Blocked);
        assert_eq!(card.progress, Some(Progress { done: 8, total: 12 }));
        let keys: Vec<&str> = card.reasons.iter().map(|r| r.title.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "sales-order.reason.missing-parts",
                "sales-order.reason.supply-after-due"
            ]
        );
        assert_eq!(
            card.reasons[1].record.as_ref().unwrap().number.as_deref(),
            Some("PO-00000007")
        );

        let on_time = Supply {
            parts: Some((12, 12)),
            missing: 0,
            purchases: Vec::new(),
        };
        let ready = derive(&order, &[], Some(&on_time), today()).unwrap();
        assert_eq!(
            (ready.stage.as_str(), ready.severity),
            (SHIPMENT, Health::Ok)
        );
        let late = derive(&confirmed("2026-12-10"), &[], Some(&on_time), today()).unwrap();
        assert_eq!(late.severity, Health::AtRisk);
        assert_eq!(late.reasons[0].title.key, "sales-order.reason.late");
    }
}
