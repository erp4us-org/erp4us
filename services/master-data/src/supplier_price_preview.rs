use crate::{domain::Scope, http::problem, store::Store, supplier_catalog};
use axum::{
    Extension, Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};
use time::{Date, Month};
use tokio::time::timeout;
use uuid::Uuid;

const HEADER: &str = "supplier_item_id,price,currency,unit,effective_date";
const MAX_ROWS: usize = 20;
const LOOKUP_DEADLINE: Duration = Duration::from_secs(2);
const MAPPING_SOURCE: &str = "master-data.supplier-catalog";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    supplier_id: Uuid,
    csv: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preview<'a> {
    supplier_id: Uuid,
    rows: Vec<Row<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row<'a> {
    source_line: usize,
    source: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposed: Option<Proposal<'a>>,
    outcome: Outcome,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Proposal<'a> {
    supplier_item_id: &'a str,
    // Both price and date are validated canonical strings. No arithmetic or rounding is needed.
    price: &'a str,
    currency: &'a str,
    unit: &'a str,
    effective_date: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Invalid {
    Columns,
    SupplierItemId,
    Price,
    Currency,
    Unit,
    EffectiveDate,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Outcome {
    InvalidRow {
        reason: Invalid,
    },
    DuplicateRow,
    ConflictingRows,
    MappingNotFound,
    MappingUnavailable,
    CurrentPriceUnknown {
        article_id: Uuid,
        mapping_source: &'static str,
    },
}

struct ParsedRow<'a> {
    line: usize,
    source: &'a str,
    proposal: Result<Proposal<'a>, Invalid>,
}

struct ItemRows<'a> {
    first_line: usize,
    first_proposal: Proposal<'a>,
    conflict: bool,
}

fn parse_csv(csv: &str) -> Result<Vec<ParsedRow<'_>>, &'static str> {
    let mut lines = csv.lines();
    if lines.next() != Some(HEADER) {
        return Err("Invalid supplier price CSV header");
    }
    let rows: Vec<_> = lines
        .take(MAX_ROWS + 1)
        .enumerate()
        .map(|(index, source)| ParsedRow {
            line: index + 2,
            source,
            proposal: parse_row(source),
        })
        .collect();
    if !(1..=MAX_ROWS).contains(&rows.len()) {
        return Err("Expected 1 to 20 supplier price rows");
    }
    Ok(rows)
}

fn parse_row(source: &str) -> Result<Proposal<'_>, Invalid> {
    let mut fields = source.split(',');
    let (
        Some(supplier_item_id),
        Some(price),
        Some(currency),
        Some(unit),
        Some(effective_date),
        None,
    ) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    )
    else {
        return Err(Invalid::Columns);
    };
    if !supplier_item_id.starts_with(|c: char| c.is_ascii_alphanumeric())
        || supplier_item_id.len() > 64
        || !supplier_item_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(Invalid::SupplierItemId);
    }
    if !price.split_once('.').is_some_and(|(whole, fraction)| {
        (1..=7).contains(&whole.len())
            && (whole == "0" || !whole.starts_with('0'))
            && fraction.len() == 2
            && whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
    }) {
        return Err(Invalid::Price);
    }
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(Invalid::Currency);
    }
    if unit.len() > 12
        || !unit.starts_with(|c: char| c.is_ascii_uppercase())
        || !unit
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err(Invalid::Unit);
    }
    if calendar_date(effective_date).is_none() {
        return Err(Invalid::EffectiveDate);
    }
    Ok(Proposal {
        supplier_item_id,
        price,
        currency,
        unit,
        effective_date,
    })
}

fn calendar_date(value: &str) -> Option<Date> {
    let (year, remainder) = value.split_once('-')?;
    let (month, day) = remainder.split_once('-')?;
    if year == "0000"
        || [(year, 4), (month, 2), (day, 2)]
            .into_iter()
            .any(|(part, width)| part.len() != width || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Date::from_calendar_date(
        year.parse().ok()?,
        Month::try_from(month.parse::<u8>().ok()?).ok()?,
        day.parse().ok()?,
    )
    .ok()
}

fn group_items<'a>(rows: &[ParsedRow<'a>]) -> BTreeMap<&'a str, ItemRows<'a>> {
    let mut items = BTreeMap::new();
    for row in rows {
        if let Ok(proposal) = row.proposal {
            let item = items.entry(proposal.supplier_item_id).or_insert(ItemRows {
                first_line: row.line,
                first_proposal: proposal,
                conflict: false,
            });
            item.conflict |= item.first_proposal != proposal;
        }
    }
    items
}

impl<'a> ParsedRow<'a> {
    fn resolve(
        self,
        items: &BTreeMap<&str, ItemRows<'_>>,
        mappings: &BTreeMap<&str, Option<Uuid>>,
    ) -> Row<'a> {
        let outcome = match self.proposal {
            Err(reason) => Outcome::InvalidRow { reason },
            Ok(proposal) => match items.get(proposal.supplier_item_id) {
                Some(item) if item.conflict => Outcome::ConflictingRows,
                Some(item) if item.first_line != self.line => Outcome::DuplicateRow,
                _ => match mappings.get(proposal.supplier_item_id) {
                    Some(Some(article_id)) => Outcome::CurrentPriceUnknown {
                        article_id: *article_id,
                        mapping_source: MAPPING_SOURCE,
                    },
                    Some(None) => Outcome::MappingNotFound,
                    None => Outcome::MappingUnavailable,
                },
            },
        };
        Row {
            source_line: self.line,
            source: self.source,
            proposed: self.proposal.ok(),
            outcome,
        }
    }
}

pub(crate) async fn preview(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    body: Result<Json<Request>, JsonRejection>,
) -> Response {
    let Json(Request { supplier_id, csv }) = match body {
        Ok(body) => body,
        Err(rejection) => return problem(rejection.status(), "Invalid JSON request"),
    };
    if supplier_id.is_nil() {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "Invalid supplier ID");
    }
    let rows = match parse_csv(&csv) {
        Ok(rows) => rows,
        Err(detail) => return problem(StatusCode::UNPROCESSABLE_ENTITY, detail),
    };

    let items = group_items(&rows);
    let lookups = timeout(LOOKUP_DEADLINE, async {
        let mut mappings = BTreeMap::new();
        for (&value, item) in &items {
            if !item.conflict {
                let article = supplier_catalog::lookup(&store, scope, supplier_id, value).await?;
                mappings.insert(value, article);
            }
        }
        Ok::<_, mongodb::error::Error>(mappings)
    })
    .await;
    let mappings = match lookups {
        Ok(Ok(mappings)) => mappings,
        _ => {
            tracing::warn!(
                operation = "preview_supplier_catalog_prices",
                "Supplier catalogue lookup unavailable"
            );
            BTreeMap::new()
        }
    };
    Json(Preview {
        supplier_id,
        rows: rows
            .into_iter()
            .map(|row| row.resolve(&items, &mappings))
            .collect(),
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "M-48,12.50,EUR,EA,2027-03-17";

    #[test]
    fn accepts_canonical_decimal_and_calendar_date_without_conversion() {
        let proposed = parse_row(VALID).unwrap();
        assert_eq!(proposed.price, "12.50");
        assert_eq!(proposed.effective_date, "2027-03-17");
        for price in ["0.00", "0.01", "9999999.99"] {
            assert_eq!(
                parse_row(&VALID.replace("12.50", price)).unwrap().price,
                price
            );
        }
        for price in [
            "12",
            "012.50",
            "12.500",
            "1e2",
            "=1+2",
            "-1.00",
            "10000000.00",
        ] {
            assert_eq!(
                parse_row(&VALID.replace("12.50", price)),
                Err(Invalid::Price)
            );
        }
        assert!(calendar_date("2028-02-29").is_some());
        for date in [
            "0000-01-01",
            "2027-02-29",
            "1900-02-29",
            "2027-04-31",
            "2027-3-17",
            "2027-03-17Z",
        ] {
            assert_eq!(
                parse_row(&VALID.replace("2027-03-17", date)),
                Err(Invalid::EffectiveDate)
            );
        }
    }

    #[test]
    fn parses_bounded_lines_without_trimming_or_skipping_evidence() {
        let csv = format!("{HEADER}\r\n{VALID}\r\n\r\n");
        let rows = parse_csv(&csv).unwrap();
        assert_eq!((rows[0].line, rows[0].source), (2, VALID));
        assert_eq!(
            (rows[1].line, rows[1].source, rows[1].proposal),
            (3, "", Err(Invalid::Columns))
        );
        assert!(parse_csv(&format!("{HEADER}\n")).is_err());
        assert!(parse_csv(&format!("wrong header\n{VALID}")).is_err());
        let rows = format!("{VALID}\n");
        assert!(parse_csv(&format!("{HEADER}\n{}", rows.repeat(MAX_ROWS))).is_ok());
        assert!(parse_csv(&format!("{HEADER}\n{}", rows.repeat(MAX_ROWS + 1))).is_err());
    }

    #[test]
    fn classifies_duplicates_without_hiding_conflicts_or_unavailable_data() {
        let other = VALID.replace("12.50", "12.51");
        let invalid = VALID.replace("EUR", "eur");
        for (last, expected) in [
            (
                &invalid,
                [
                    Outcome::MappingUnavailable,
                    Outcome::DuplicateRow,
                    Outcome::InvalidRow {
                        reason: Invalid::Currency,
                    },
                ],
            ),
            (
                &other,
                [
                    Outcome::ConflictingRows,
                    Outcome::ConflictingRows,
                    Outcome::ConflictingRows,
                ],
            ),
        ] {
            let csv = format!("{HEADER}\n{VALID}\n{VALID}\n{last}\n");
            let rows = parse_csv(&csv).unwrap();
            let items = group_items(&rows);
            let outcomes: Vec<_> = rows
                .into_iter()
                .map(|row| row.resolve(&items, &BTreeMap::new()).outcome)
                .collect();
            assert_eq!(outcomes, expected);
        }
    }
}
