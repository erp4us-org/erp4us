//! The assistant's typed read tool over purchase orders: which ordered articles are still to
//! come and when. Registry discovers it at `GET /v1/assistant/tools`; it runs with the caller's
//! own credentials and permission.
use super::{
    Api, LOOKUP_TIMEOUT, READ_PURCHASE_PERMISSION, bounded, order_purchasing_http::today,
    purchase_identity,
};
use crate::order_purchasing::store::OpenLine;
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
use jiff::{ToSpan, civil::Date};
use procurement::values::count_unit;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

const WHEN: [&str; 5] = ["overdue", "today", "tomorrow", "this_week", "next_week"];

fn open_po_lines() -> Spec {
    Spec {
        name: "open_po_lines".into(),
        description: "Supplier purchase orders only (Bestellungen), never sales quotations. \
                      Ordered articles that have not arrived yet, by the date they are due \
                      (the supplier's confirmed date, else the expected date): what arrives \
                      when, and when a given article comes. Filter by words of the SKU or name, \
                      by SKUs and by a period."
            .into(),
        permission: READ_PURCHASE_PERMISSION.into(),
        kind: "purchase_line".into(),
        parameters: vec![
            Param::new("text", ParamType::Text, "Words or the SKU of the article"),
            Param::new("skus", ParamType::Texts, "Only these SKUs").maximum(50),
            Param::new(
                "when",
                ParamType::Choice,
                "Only lines due in this period; weeks run Monday to Sunday",
            )
            .choices(&WHEN),
            Param::new(
                "from",
                ParamType::Text,
                "Due on or after this date, YYYY-MM-DD",
            )
            .maximum(10),
            Param::new(
                "until",
                ParamType::Text,
                "Due on or before this date, YYYY-MM-DD",
            )
            .maximum(10),
            Param::new(
                "limit",
                ParamType::Integer,
                "At most this many rows (default 25)",
            )
            .maximum(100),
        ],
        columns: vec![
            Column::new("due_date", "Due", ColumnType::Date),
            Column::new("date_basis", "Date basis", ColumnType::Text),
            Column::new("sku", "SKU", ColumnType::Text),
            Column::new("name", "Name", ColumnType::Text),
            Column::new("open_quantity", "Still to come", ColumnType::Quantity),
            Column::new("supplier", "Supplier", ColumnType::Text),
            Column::new("purchase_order_number", "Purchase order", ColumnType::Text),
            Column::new("purchase_order_id", "Purchase order ID", ColumnType::Id),
        ],
    }
}

pub(super) fn routes() -> Router<Api> {
    Router::new()
        .route(CATALOG_PATH, get(catalog))
        .route("/v1/assistant/tools/{name}", post(run))
}

/// The tools the caller may run in the requested scope.
async fn catalog(State(api): State<Api>, headers: HeaderMap) -> Result<Json<Catalog>, StatusCode> {
    let tools = match api.auth.authorize(&headers, READ_PURCHASE_PERMISSION) {
        Ok(_) => vec![open_po_lines()],
        Err(Denial::Forbidden) => Vec::new(),
        Err(denial) => return Err(denial.scoped_http_status()),
    };
    Ok(Json(Catalog { tools }))
}

async fn run(
    State(api): State<Api>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Table>, StatusCode> {
    let spec = open_po_lines();
    if spec.name != name {
        return Err(StatusCode::NOT_FOUND);
    }
    let scope = purchase_identity(&api.auth, &headers, false)?.into();
    let arguments = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|arguments| spec.arguments(&arguments).ok())
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let filter = Filter::new(&arguments, today()).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let lines = bounded(
        &api.operations.clone(),
        Instant::now() + LOOKUP_TIMEOUT,
        async move { Ok(api.order_purchases.open_lines(scope).await?) },
    )
    .await?;
    let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
    let (rows, total) = filter.table(lines, limit);
    Ok(Json(Table::new(&spec, arguments, rows, total)))
}

/// Which open lines the caller asks for; dates are `YYYY-MM-DD` and compare as text.
#[derive(Debug, Default, PartialEq)]
struct Filter {
    words: Vec<String>,
    skus: Option<Vec<String>>,
    from: Option<String>,
    until: Option<String>,
}

/// A given date as text, `Err` when it is not a valid `YYYY-MM-DD` date.
fn date(text: Option<&str>) -> Result<Option<String>, ()> {
    text.map(|text| match text.parse::<Date>() {
        Ok(_) if text.len() == 10 => Ok(text.to_owned()),
        _ => Err(()),
    })
    .transpose()
}

impl Filter {
    fn new(arguments: &Map<String, Value>, today: Date) -> Option<Self> {
        let text = |key: &str| arguments.get(key).and_then(Value::as_str);
        let mut filter = Self {
            words: text("text")
                .map(|text| text.split_whitespace().map(str::to_lowercase).collect())
                .unwrap_or_default(),
            skus: arguments.get("skus").and_then(Value::as_array).map(|skus| {
                skus.iter()
                    .filter_map(|sku| sku.as_str().map(str::to_ascii_uppercase))
                    .collect()
            }),
            from: date(text("from")).ok()?,
            until: date(text("until")).ok()?,
        };
        if let Some(when) = text("when") {
            let monday = today
                .checked_sub((i64::from(today.weekday().to_monday_zero_offset())).days())
                .ok()?;
            let (from, until) = match when {
                "overdue" => (None, Some(today.yesterday().ok()?)),
                "today" => (Some(today), Some(today)),
                "tomorrow" => {
                    let tomorrow = today.tomorrow().ok()?;
                    (Some(tomorrow), Some(tomorrow))
                }
                "this_week" => (Some(monday), Some(monday.checked_add(6.days()).ok()?)),
                _ => (
                    Some(monday.checked_add(7.days()).ok()?),
                    Some(monday.checked_add(13.days()).ok()?),
                ),
            };
            // A period narrows explicit dates; it never widens them.
            if let Some(from) = from.map(|date| date.to_string()) {
                filter.from = Some(filter.from.map_or(from.clone(), |given| given.max(from)));
            }
            if let Some(until) = until.map(|date| date.to_string()) {
                filter.until = Some(filter.until.map_or(until.clone(), |given| given.min(until)));
            }
        }
        Some(filter)
    }

    /// A word matches when the SKU or name contains it, or its singular ("motors").
    fn matches(&self, line: &OpenLine) -> bool {
        let haystack = format!("{} {}", line.sku, line.name).to_lowercase();
        self.words.iter().all(|word| {
            haystack.contains(word.as_str())
                || word
                    .strip_suffix('s')
                    .is_some_and(|stem| stem.chars().count() >= 3 && haystack.contains(stem))
        }) && self
            .skus
            .as_ref()
            .is_none_or(|skus| skus.contains(&line.sku))
            && self
                .from
                .as_ref()
                .is_none_or(|from| line.due_date.as_str() >= from.as_str())
            && self
                .until
                .as_ref()
                .is_none_or(|until| line.due_date.as_str() <= until.as_str())
    }

    /// The matching lines by due date, at most `limit` of them, and how many match.
    fn table(&self, mut lines: Vec<OpenLine>, limit: usize) -> (Vec<Map<String, Value>>, u64) {
        lines.retain(|line| self.matches(line));
        lines.sort_by(|l, r| {
            (&l.due_date, &l.purchase_order_number, &l.sku).cmp(&(
                &r.due_date,
                &r.purchase_order_number,
                &r.sku,
            ))
        });
        let total = lines.len() as u64;
        let rows = lines
            .into_iter()
            .take(limit)
            .map(|line| {
                let row = json!({
                    "due_date": line.due_date,
                    "date_basis": if line.confirmed { "confirmed" } else { "expected" },
                    "sku": line.sku,
                    "name": line.name,
                    "open_quantity": quantity(&line.outstanding.to_string(), count_unit()),
                    "supplier": line.supplier,
                    "purchase_order_number": line.purchase_order_number,
                    "purchase_order_id": line.purchase_order_id,
                });
                match row {
                    Value::Object(cells) => cells,
                    _ => Map::new(),
                }
            })
            .collect();
        (rows, total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn line(sku: &str, name: &str, due: &str) -> OpenLine {
        OpenLine {
            purchase_order_id: Uuid::from_u128(1),
            purchase_order_number: "PO-00000001".into(),
            supplier: "Synthetic Supplies".into(),
            sku: sku.into(),
            name: name.into(),
            outstanding: 4,
            due_date: due.into(),
            confirmed: false,
        }
    }

    fn filter(arguments: Value) -> Option<Filter> {
        let spec = open_po_lines();
        let arguments = spec.arguments(&arguments).ok()?;
        // A Wednesday.
        Filter::new(&arguments, Date::constant(2026, 12, 16))
    }

    #[test]
    fn the_catalog_is_valid() {
        assert!(open_po_lines().valid());
    }

    #[test]
    fn periods_resolve_against_today() {
        let range = |when: &str| {
            let filter = filter(json!({"when": when})).unwrap();
            (filter.from, filter.until)
        };
        let day = |text: &str| Some(text.to_owned());
        assert_eq!(range("tomorrow"), (day("2026-12-17"), day("2026-12-17")));
        assert_eq!(range("overdue"), (None, day("2026-12-15")));
        assert_eq!(range("this_week"), (day("2026-12-14"), day("2026-12-20")));
        assert_eq!(range("next_week"), (day("2026-12-21"), day("2026-12-27")));
        assert!(filter(json!({"from": "2026-02-30"})).is_none());
        assert!(filter(json!({"until": "tomorrow"})).is_none());
    }

    #[test]
    fn lines_match_words_and_dates_and_sort_by_due_date() {
        let lines = vec![
            line("NM-MOTOR-48", "Synthetic motor 48 V", "2026-12-20"),
            line("NM-FRAME-1", "Synthetic frame", "2026-12-17"),
            line("NM-MOTOR-24", "Synthetic motor 24 V", "2026-12-17"),
        ];
        let motors = filter(json!({"text": "Motors"})).unwrap();
        let (rows, total) = motors.table(lines.clone(), 25);
        assert_eq!(total, 2);
        assert_eq!(rows[0]["sku"], "NM-MOTOR-24");
        assert_eq!(
            rows[0]["open_quantity"],
            json!({"value": "4", "unit": "EA"})
        );
        assert_eq!(rows[0]["date_basis"], "expected");
        let tomorrow = filter(json!({"when": "tomorrow"})).unwrap();
        let (rows, total) = tomorrow.table(lines, 1);
        assert_eq!((rows.len(), total), (1, 2));
        assert_eq!(rows[0]["sku"], "NM-FRAME-1");
    }
}
