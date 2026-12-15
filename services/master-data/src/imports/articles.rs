//! Article rows of a spreadsheet import, matched by SKU. A new SKU is registered (active) like
//! `POST /v1/articles:register`; a different name renames it; a row with a kind sets the
//! commercial facts like `set-commercial`, so its empty price or supplier cells clear them.
use super::{Report, Row, Status, decimal, repeated, whole};
use crate::{
    article_commercial::{self, Commercial, Facts, Kind, PreferredSupplier},
    domain::{Article, RegisterArticle, Scope, validate_article_name, validate_sku},
    store::{InsertError, Store},
};
use axum::http::StatusCode;
use erp4us_values::{Currency, Quantity, UnitPrice};
use mongodb::bson::doc;
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) const COLUMNS: &[&str] = &[
    "sku",
    "name",
    "kind",
    "unit",
    "currency",
    "sales_price",
    "purchase_price",
    "price_per",
    "supplier_code",
    "lead_time_days",
];
const COMMERCIAL: &[&str] = &[
    "sales_price",
    "purchase_price",
    "price_per",
    "currency",
    "unit",
    "supplier_code",
    "lead_time_days",
];

#[derive(Debug)]
struct Wanted {
    sku: String,
    name: String,
    facts: Option<Facts>,
}

fn key(row: &Row) -> String {
    row.get("sku").unwrap_or_default().to_uppercase()
}

fn kind(text: &str) -> Option<Kind> {
    match text.to_lowercase().replace([' ', '-'], "_").as_str() {
        "machine" => Some(Kind::Machine),
        "spare_part" => Some(Kind::SparePart),
        "bought_in_part" => Some(Kind::BoughtInPart),
        _ => None,
    }
}

/// The row as wanted, with the preferred supplier resolved by its partner code.
fn wanted(row: &Row, suppliers: &BTreeMap<String, Uuid>) -> Result<Wanted, Vec<String>> {
    let mut errors = Vec::new();
    let sku = key(row);
    if let Err(rule) = validate_sku(&sku) {
        errors.push(format!("sku: {rule}"));
    }
    let name = row.get("name").unwrap_or_default().to_owned();
    if let Err(rule) = validate_article_name(&name) {
        errors.push(format!("name: {rule}"));
    }
    let facts = match row.get("kind") {
        None => {
            if COMMERCIAL.iter().any(|column| row.get(column).is_some()) {
                errors.push("Set the kind to import prices or a supplier".to_owned());
            }
            None
        }
        Some(text) => {
            let kind = kind(text).unwrap_or_else(|| {
                errors.push("kind: machine, spare_part or bought_in_part".to_owned());
                Kind::Machine
            });
            let unit = row.get("unit").unwrap_or("EA").to_uppercase();
            let per = decimal(row.get("price_per").unwrap_or("1"))
                .and_then(|per| Quantity::parse(&per, &unit).ok())
                .filter(|per| per.value.is_positive());
            if per.is_none() {
                errors.push(
                    "price_per and unit: a positive number per unit code such as EA".to_owned(),
                );
            }
            let currency = row.get("currency").map(str::to_uppercase);
            let mut price = |column: &str| {
                let amount = row.get(column)?;
                let price = (|| {
                    let currency: Currency = currency.as_deref()?.parse().ok()?;
                    let amount = decimal(amount)?.parse().ok()?;
                    UnitPrice::new(amount, currency, per.clone()?).ok()
                })();
                if price.is_none() {
                    errors.push(format!(
                        "{column}: a number with currency (EUR) and up to 6 decimals"
                    ));
                }
                price
            };
            let sales_price = price("sales_price");
            let purchase_price = price("purchase_price");
            let preferred_supplier = match (row.get("supplier_code"), row.get("lead_time_days")) {
                (None, None) => None,
                (Some(code), Some(days)) => {
                    let partner_id = suppliers.get(&code.to_uppercase()).copied();
                    if partner_id.is_none() {
                        errors.push(format!(
                            "supplier_code: {} is not a supplier of this company",
                            code.to_uppercase()
                        ));
                    }
                    let lead_time_days = whole(days, 0..=365);
                    if lead_time_days.is_none() {
                        errors.push("lead_time_days: whole days 0-365".to_owned());
                    }
                    partner_id
                        .zip(lead_time_days)
                        .map(|(partner_id, lead_time_days)| PreferredSupplier {
                            partner_id,
                            lead_time_days,
                        })
                }
                _ => {
                    errors.push("Give supplier_code and lead_time_days together".to_owned());
                    None
                }
            };
            let facts = Facts {
                kind,
                sales_price,
                purchase_price,
                preferred_supplier,
            };
            if let Err(rule) = facts.validate() {
                errors.push(rule.to_owned());
            }
            Some(facts)
        }
    };
    if errors.is_empty() {
        Ok(Wanted { sku, name, facts })
    } else {
        Err(errors)
    }
}

fn changes(current: &Article, wanted: &Wanted) -> Vec<String> {
    let mut changes = Vec::new();
    if current.name != wanted.name {
        changes.push("name".to_owned());
    }
    if let Some(facts) = &wanted.facts {
        let stored = current
            .commercial
            .as_ref()
            .map(|commercial| &commercial.facts);
        if stored.map(|stored| stored.kind) != Some(facts.kind) {
            changes.push("kind".to_owned());
        }
        let price = |stored: Option<&Facts>, read: fn(&Facts) -> &Option<UnitPrice>| {
            stored.and_then(|stored| read(stored).as_ref()).cloned()
        };
        if price(stored, |f| &f.sales_price) != facts.sales_price {
            changes.push("sales_price".to_owned());
        }
        if price(stored, |f| &f.purchase_price) != facts.purchase_price {
            changes.push("purchase_price".to_owned());
        }
        if stored.and_then(|stored| stored.preferred_supplier.as_ref())
            != facts.preferred_supplier.as_ref()
        {
            changes.push("preferred_supplier".to_owned());
        }
    }
    changes
}

const MEANWHILE: &str = "The Article changed meanwhile; import the file again";
const UNAVAILABLE: &str = "Master Data could not save this row";

async fn set_commercial(
    store: &Store,
    scope: Scope,
    id: Uuid,
    revision: u32,
    facts: Facts,
) -> Result<(), String> {
    let commercial = Commercial {
        facts,
        updated_at: crate::article_management::now(),
        updated_by: scope.actor,
    };
    match article_commercial::apply(store, scope, id, revision, commercial)
        .await
        .status()
    {
        StatusCode::OK => Ok(()),
        StatusCode::CONFLICT => Err(MEANWHILE.to_owned()),
        StatusCode::UNPROCESSABLE_ENTITY => {
            Err("The preferred supplier is no longer a supplier".to_owned())
        }
        _ => Err(UNAVAILABLE.to_owned()),
    }
}

async fn register(store: &Store, scope: Scope, wanted: Wanted) -> Result<(), String> {
    let article = Article::register(
        scope,
        RegisterArticle {
            sku: wanted.sku,
            name: wanted.name,
        },
    )
    .map_err(str::to_owned)?;
    let span_id = Uuid::new_v4().simple().to_string();
    let traceparent = format!("00-{}-{}-00", Uuid::new_v4().simple(), &span_id[..16]);
    match store.insert(&article, &traceparent).await {
        Ok(()) => {}
        Err(InsertError::Conflict) => {
            return Err("The SKU was registered meanwhile; import the file again".to_owned());
        }
        Err(InsertError::Database(_)) => return Err(UNAVAILABLE.to_owned()),
    }
    match wanted.facts {
        Some(facts) => set_commercial(store, scope, article.id, article.revision, facts).await,
        None => Ok(()),
    }
}

async fn update(
    store: &Store,
    scope: Scope,
    current: &Article,
    wanted: Wanted,
    changes: &[String],
) -> Result<(), String> {
    let mut revision = current.revision;
    if changes.iter().any(|change| change == "name") {
        match store
            .rename(scope, current.id, revision, &wanted.name)
            .await
        {
            Ok(Some(_)) => revision += 1,
            Ok(None) => return Err(MEANWHILE.to_owned()),
            Err(_) => return Err(UNAVAILABLE.to_owned()),
        }
    }
    match wanted.facts {
        Some(facts) if changes.iter().any(|change| change != "name") => {
            set_commercial(store, scope, current.id, revision, facts).await
        }
        _ => Ok(()),
    }
}

/// Check (and with `write`, apply) every row against the Articles of the scope.
pub(crate) async fn run(
    store: &Store,
    scope: Scope,
    rows: &[Row],
    write: bool,
) -> mongodb::error::Result<Vec<Report>> {
    let keys: Vec<(u32, String)> = rows.iter().map(|row| (row.row, key(row))).collect();
    let repeats = repeated(&keys);
    let skus: Vec<&String> = keys.iter().map(|(_, sku)| sku).collect();
    let mut filter = Store::scope_selector(scope);
    filter.insert("sku", doc! {"$in": skus});
    let mut existing = BTreeMap::new();
    let mut cursor = store.articles().find(filter).await?;
    while cursor.advance().await? {
        let article = cursor.deserialize_current()?;
        existing.insert(article.sku.clone(), article);
    }
    let codes: Vec<String> = rows
        .iter()
        .filter_map(|row| row.get("supplier_code"))
        .map(str::to_uppercase)
        .collect();
    let suppliers = crate::partners::import::suppliers(store, scope, &codes).await?;
    let mut reports = Vec::with_capacity(rows.len());
    for (row, (number, sku)) in rows.iter().zip(keys) {
        if let Some(repeat) = repeats.get(&number) {
            reports.push(Report::error(number, &sku, vec![repeat.clone()]));
            continue;
        }
        let wanted = match wanted(row, &suppliers) {
            Ok(wanted) => wanted,
            Err(errors) => {
                reports.push(Report::error(number, &sku, errors));
                continue;
            }
        };
        let (status, changes, outcome) = match existing.get(&sku) {
            None if write => (
                Status::Created,
                Vec::new(),
                register(store, scope, wanted).await,
            ),
            None => (Status::New, Vec::new(), Ok(())),
            Some(current) => {
                let changes = changes(current, &wanted);
                if changes.is_empty() {
                    (Status::Unchanged, changes, Ok(()))
                } else if write {
                    let outcome = update(store, scope, current, wanted, &changes).await;
                    (Status::Updated, changes, outcome)
                } else {
                    (Status::Changed, changes, Ok(()))
                }
            }
        };
        reports.push(match outcome {
            Ok(()) => Report {
                row: number,
                key: sku,
                status,
                changes,
                errors: Vec::new(),
            },
            Err(error) => Report::error(number, &sku, vec![error]),
        });
    }
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cells: &[(&str, &str)]) -> Row {
        Row {
            row: 7,
            cells: cells
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    fn suppliers() -> BTreeMap<String, Uuid> {
        BTreeMap::from([("L-20001".to_owned(), Uuid::from_u128(9))])
    }

    #[test]
    fn a_bought_in_part_row_becomes_exact_prices_and_a_supplier() {
        let wanted = wanted(
            &row(&[
                ("sku", "prt-3001"),
                ("name", "Linear guide 20 mm"),
                ("kind", "Bought-in part"),
                ("currency", "eur"),
                ("sales_price", "18,90"),
                ("purchase_price", "725"),
                ("price_per", "100"),
                ("supplier_code", "l-20001"),
                ("lead_time_days", "14.0"),
            ]),
            &suppliers(),
        )
        .unwrap();
        assert_eq!(wanted.sku, "PRT-3001");
        let facts = wanted.facts.unwrap();
        assert_eq!(facts.kind, Kind::BoughtInPart);
        let sales = serde_json::to_value(facts.sales_price.unwrap()).unwrap();
        assert_eq!(
            sales,
            serde_json::json!({"amount": "18.9", "currency": "EUR", "per": {"value": "100", "unit": "EA"}})
        );
        let supplier = facts.preferred_supplier.unwrap();
        assert_eq!(
            (supplier.partner_id, supplier.lead_time_days),
            (Uuid::from_u128(9), 14)
        );
        let plain = wanted_of(&[("sku", "MCH-1"), ("name", "Press")]).unwrap();
        assert!(plain.facts.is_none());
    }

    fn wanted_of(cells: &[(&str, &str)]) -> Result<Wanted, Vec<String>> {
        wanted(&row(cells), &suppliers())
    }

    #[test]
    fn bad_cells_are_all_named() {
        let errors = wanted_of(&[
            ("sku", "bad sku"),
            ("name", "Gear"),
            ("kind", "tool"),
            ("sales_price", "12"),
            ("supplier_code", "L-99999"),
            ("lead_time_days", "400"),
        ])
        .unwrap_err();
        // SKU, kind, price without currency, unknown supplier, lead time.
        assert_eq!(errors.len(), 5, "{errors:?}");
        let errors =
            wanted_of(&[("sku", "P-1"), ("name", "Gear"), ("sales_price", "1")]).unwrap_err();
        assert_eq!(errors, ["Set the kind to import prices or a supplier"]);
        let errors = wanted_of(&[
            ("sku", "P-1"),
            ("name", "Gear"),
            ("kind", "machine"),
            ("currency", "EUR"),
            ("sales_price", "-1"),
        ])
        .unwrap_err();
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn changes_name_only_what_differs() {
        let scope = Scope {
            tenant: Uuid::from_u128(1),
            organization: Uuid::from_u128(2),
            actor: Uuid::from_u128(3),
        };
        let wanted = wanted_of(&[
            ("sku", "SPR-2001"),
            ("name", "Belt"),
            ("kind", "spare_part"),
            ("currency", "EUR"),
            ("sales_price", "12.5"),
        ])
        .unwrap();
        let mut current = Article::register(
            scope,
            RegisterArticle {
                sku: "SPR-2001".into(),
                name: "Belt".into(),
            },
        )
        .unwrap();
        assert_eq!(changes(&current, &wanted), ["kind", "sales_price"]);
        current.commercial = Some(Commercial {
            facts: wanted.facts.clone().unwrap(),
            updated_at: "2026-12-15T00:00:00Z".into(),
            updated_by: scope.actor,
        });
        assert!(changes(&current, &wanted).is_empty());
        current.name = "Old belt".into();
        assert_eq!(changes(&current, &wanted), ["name"]);
    }
}
