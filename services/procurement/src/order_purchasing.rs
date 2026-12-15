//! Buying what a Sales order is missing.
//!
//! The machine builder buys finished parts: the SKU of an order line is what gets bought, with
//! no bill of materials. A machine line is bought in as a whole from the machine's preferred
//! supplier. Inventory says what each line needs and what is reserved for it; Procurement adds
//! what is already on its own purchase orders for the order, so `missing` never counts a part
//! twice. The proposal groups the missing parts by each article's preferred supplier (Master
//! Data) into one purchase order per supplier and currency. Computing it writes nothing; drafts
//! are created only by an explicit command.
pub(super) mod delivery;
pub(super) mod events;
pub(super) mod owners;
pub(super) mod store;

use crate::{material_plan::canonical_id, terms::Supplier};
use erp4us_values::{Currency, Money, Quantity, Rounding, UnitPrice, line_net};
use jiff::{ToSpan, civil::Date};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

/// Whole pieces in the configured count unit. On the wire an `erp4us-values` Quantity.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Pieces(pub i64);

/// Bound on any single quantity handled here; far above any real order.
const MAX_PIECES: i64 = 1_000_000_000;

impl Pieces {
    fn quantity(self) -> Result<Quantity, erp4us_values::ValueError> {
        Quantity::parse(&self.0.to_string(), procurement::values::count_unit())
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        self.0
            .checked_add(other.0)
            .filter(|n| *n <= MAX_PIECES)
            .map(Self)
    }

    /// `self - other`, but never below zero.
    fn less(self, other: Self) -> Self {
        Self((self.0 - other.0).max(0))
    }
}

impl Serialize for Pieces {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            value: String,
            unit: &'a str,
        }
        Wire {
            value: self.0.to_string(),
            unit: procurement::values::count_unit(),
        }
        .serialize(output)
    }
}

impl<'de> Deserialize<'de> for Pieces {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let quantity = Quantity::deserialize(input)?;
        if quantity.unit.as_str() != procurement::values::count_unit()
            || quantity.value.scale() != 0
            || quantity.value.is_negative()
        {
            return Err(de::Error::custom("expected whole pieces in the count unit"));
        }
        i64::try_from(quantity.value.units())
            .ok()
            .filter(|n| *n <= MAX_PIECES)
            .map(Self)
            .ok_or_else(|| de::Error::custom("quantity out of range"))
    }
}

/// A part of an order: what is bought, identified as Sales and Inventory identify it.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) struct Part {
    pub sku: String,
    pub product_revision: Option<String>,
}

/// One line of Inventory's stock coverage of a Sales order.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(super) struct CoverageLine {
    #[serde(with = "canonical_id")]
    pub line_id: Uuid,
    pub sku: String,
    pub product_revision: Option<String>,
    pub needed: Pieces,
    pub reserved: Pieces,
    pub outstanding: Pieces,
    pub in_stock: Option<Pieces>,
    pub available: Pieces,
}

/// Inventory's stock coverage of a Sales order.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(super) struct Coverage {
    #[serde(with = "canonical_id")]
    pub order_id: Uuid,
    pub state: OrderState,
    pub sales_revision: Option<i64>,
    pub blocked: bool,
    pub lines: Vec<CoverageLine>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OrderState {
    Active,
    Cancelled,
}

/// What this order's own purchase orders already cover, per part.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct OnOrder {
    /// On draft purchase orders that are not sent yet.
    pub drafted: Pieces,
    /// On issued purchase orders and not received yet.
    pub ordered: Pieces,
}

#[derive(Debug, Serialize, PartialEq)]
pub(super) struct Availability {
    pub sales_order_id: Uuid,
    pub order_state: OrderState,
    pub sales_revision: Option<i64>,
    /// Inventory has a later order change it could not apply yet; the numbers are from before it.
    pub blocked: bool,
    pub parts: Vec<PartAvailability>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub(super) struct PartAvailability {
    #[serde(flatten)]
    pub part: Part,
    pub line_ids: Vec<Uuid>,
    pub needed: Pieces,
    /// Physical stock in the warehouse; `null` where Inventory does not track it.
    pub in_stock: Option<Pieces>,
    /// Stock nobody has reserved yet.
    pub available: Pieces,
    /// Reserved for this order.
    pub reserved: Pieces,
    pub drafted: Pieces,
    pub ordered: Pieces,
    /// Needed, minus reserved, minus drafted and ordered for this order; never negative.
    pub missing: Pieces,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Inconsistent;

/// Joins Inventory's coverage with this order's open purchase quantities, one row per part.
pub(super) fn availability(
    coverage: &Coverage,
    on_order: &HashMap<Part, OnOrder>,
) -> Result<Availability, Inconsistent> {
    let mut parts: BTreeMap<Part, (usize, PartAvailability)> = BTreeMap::new();
    for (index, line) in coverage.lines.iter().enumerate() {
        if line.reserved.checked_add(line.outstanding) != Some(line.needed) {
            return Err(Inconsistent);
        }
        let part = Part {
            sku: line.sku.clone(),
            product_revision: line.product_revision.clone(),
        };
        let entry = parts.entry(part.clone()).or_insert_with(|| {
            (
                index,
                PartAvailability {
                    part,
                    line_ids: Vec::new(),
                    needed: Pieces(0),
                    in_stock: line.in_stock,
                    available: line.available,
                    reserved: Pieces(0),
                    drafted: Pieces(0),
                    ordered: Pieces(0),
                    missing: Pieces(0),
                },
            )
        });
        let row = &mut entry.1;
        row.line_ids.push(line.line_id);
        row.needed = row.needed.checked_add(line.needed).ok_or(Inconsistent)?;
        row.reserved = row
            .reserved
            .checked_add(line.reserved)
            .ok_or(Inconsistent)?;
    }
    let mut rows: Vec<_> = parts.into_values().collect();
    // Keep the order of the Sales lines.
    rows.sort_by_key(|(index, _)| *index);
    let parts = rows
        .into_iter()
        .map(|(_, mut row)| {
            let open = on_order.get(&row.part).copied().unwrap_or_default();
            row.drafted = open.drafted;
            row.ordered = open.ordered;
            row.missing = row
                .needed
                .less(row.reserved)
                .less(open.drafted)
                .less(open.ordered);
            row
        })
        .collect();
    Ok(Availability {
        sales_order_id: coverage.order_id,
        order_state: coverage.state,
        sales_revision: coverage.sales_revision,
        blocked: coverage.blocked,
        parts,
    })
}

/// The commercial facts of an article as Master Data publishes them.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ArticleFacts {
    pub name: String,
    pub purchase_price: Option<UnitPrice>,
    pub preferred_supplier: Option<PreferredSupplier>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub(super) struct PreferredSupplier {
    #[serde(with = "canonical_id")]
    pub partner_id: Uuid,
    pub lead_time_days: u16,
}

/// Why a missing part is not on a proposed purchase order.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Unresolved {
    UnknownArticle,
    NoPreferredSupplier,
    SupplierUnavailable,
    NoPurchasePrice,
    PriceUnitMismatch,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct UnresolvedPart {
    #[serde(flatten)]
    pub part: Part,
    pub name: Option<String>,
    pub missing: Pieces,
    pub reason: Unresolved,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct ProposedLine {
    #[serde(flatten)]
    pub part: Part,
    pub name: String,
    pub quantity: Pieces,
    pub unit_price: UnitPrice,
    pub net: Money,
    pub lead_time_days: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct ProposedOrder {
    pub supplier: Supplier,
    pub currency: Currency,
    /// When the goods are expected if the order is sent today: today plus the longest lead time.
    pub expected_date: String,
    pub total: Money,
    pub lines: Vec<ProposedLine>,
}

#[derive(Debug, PartialEq, Serialize)]
pub(super) struct Proposal {
    pub sales_order_id: Uuid,
    pub sales_revision: Option<i64>,
    pub purchase_orders: Vec<ProposedOrder>,
    /// Missing parts that cannot be proposed yet, with the reason. Never dropped silently.
    pub unresolved: Vec<UnresolvedPart>,
}

/// The day goods ordered on `today` with this lead time arrive.
pub(super) fn expected_date(today: Date, lead_time_days: u16) -> Option<Date> {
    today.checked_add(i64::from(lead_time_days).days()).ok()
}

pub(super) fn order_total(currency: Currency, lines: &[ProposedLine]) -> Option<Money> {
    Money::sum(currency, lines.iter().map(|line| &line.net)).ok()
}

/// Groups the missing parts into one purchase order per preferred supplier and currency.
/// `facts` has an entry for every missing part's SKU (`None` = no such article); `suppliers`
/// has the suppliers that Master Data still confirms as suppliers of this company.
pub(super) fn propose(
    availability: &Availability,
    facts: &HashMap<String, Option<ArticleFacts>>,
    suppliers: &HashMap<Uuid, Supplier>,
    today: Date,
) -> Result<Proposal, Inconsistent> {
    let mut groups: BTreeMap<(String, Uuid, Currency), Vec<ProposedLine>> = BTreeMap::new();
    let mut unresolved = Vec::new();
    for row in &availability.parts {
        if row.missing.0 == 0 {
            continue;
        }
        let article = facts.get(&row.part.sku).ok_or(Inconsistent)?.as_ref();
        let mut skip = |reason| {
            unresolved.push(UnresolvedPart {
                part: row.part.clone(),
                name: article.map(|facts| facts.name.clone()),
                missing: row.missing,
                reason,
            })
        };
        let Some(article) = article else {
            skip(Unresolved::UnknownArticle);
            continue;
        };
        let Some(preferred) = article.preferred_supplier else {
            skip(Unresolved::NoPreferredSupplier);
            continue;
        };
        let Some(supplier) = suppliers.get(&preferred.partner_id) else {
            skip(Unresolved::SupplierUnavailable);
            continue;
        };
        let Some(price) = article.purchase_price.clone() else {
            skip(Unresolved::NoPurchasePrice);
            continue;
        };
        let quantity = row.missing.quantity().map_err(|_| Inconsistent)?;
        let Ok(net) = line_net(&quantity, &price, Rounding::HalfEven) else {
            skip(Unresolved::PriceUnitMismatch);
            continue;
        };
        groups
            .entry((supplier.code.clone(), supplier.id, price.currency))
            .or_default()
            .push(ProposedLine {
                part: row.part.clone(),
                name: article.name.clone(),
                quantity: row.missing,
                unit_price: price,
                net,
                lead_time_days: preferred.lead_time_days,
            });
    }
    let mut purchase_orders = Vec::with_capacity(groups.len());
    for ((_, supplier_id, currency), lines) in groups {
        let supplier = suppliers.get(&supplier_id).ok_or(Inconsistent)?.clone();
        let lead = lines.iter().map(|line| line.lead_time_days).max();
        purchase_orders.push(ProposedOrder {
            supplier,
            currency,
            expected_date: expected_date(today, lead.unwrap_or(0))
                .ok_or(Inconsistent)?
                .to_string(),
            total: order_total(currency, &lines).ok_or(Inconsistent)?,
            lines,
        });
    }
    Ok(Proposal {
        sales_order_id: availability.sales_order_id,
        sales_revision: availability.sales_revision,
        purchase_orders,
        unresolved,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn supplier(n: u128, code: &str) -> Supplier {
        Supplier {
            id: Uuid::from_u128(n),
            code: code.into(),
            name: format!("Synthetic {code}"),
        }
    }

    fn line(n: u128, sku: &str, needed: i64, reserved: i64) -> CoverageLine {
        CoverageLine {
            line_id: Uuid::from_u128(n),
            sku: sku.into(),
            product_revision: Some("A".into()),
            needed: Pieces(needed),
            reserved: Pieces(reserved),
            outstanding: Pieces(needed - reserved),
            in_stock: Some(Pieces(reserved + 1)),
            available: Pieces(1),
        }
    }

    pub(crate) fn coverage() -> Coverage {
        Coverage {
            order_id: Uuid::from_u128(7),
            state: OrderState::Active,
            sales_revision: Some(3),
            blocked: false,
            lines: vec![
                line(10, "MB-GUIDE", 4, 1),
                line(11, "MB-MOTOR", 2, 0),
                line(12, "MB-GUIDE", 2, 0),
                line(13, "MB-SEAL", 5, 0),
                line(14, "MB-CELL", 1, 1),
                line(15, "MB-BOLT", 9, 0),
            ],
        }
    }

    fn part(sku: &str) -> Part {
        Part {
            sku: sku.into(),
            product_revision: Some("A".into()),
        }
    }

    fn price(amount: &str, per: &str) -> UnitPrice {
        serde_json::from_value(
            json!({"amount": amount, "currency": "EUR", "per": {"value": per, "unit": "EA"}}),
        )
        .unwrap()
    }

    fn facts(price: Option<UnitPrice>, supplier: Option<(u128, u16)>) -> Option<ArticleFacts> {
        Some(ArticleFacts {
            name: "Synthetic part".into(),
            purchase_price: price,
            preferred_supplier: supplier.map(|(n, days)| PreferredSupplier {
                partner_id: Uuid::from_u128(n),
                lead_time_days: days,
            }),
        })
    }

    #[test]
    fn missing_subtracts_reserved_and_open_purchases_per_part() {
        let on_order = HashMap::from([(
            part("MB-GUIDE"),
            OnOrder {
                drafted: Pieces(1),
                ordered: Pieces(1),
            },
        )]);
        let view = availability(&coverage(), &on_order).unwrap();
        let rows: Vec<_> = view
            .parts
            .iter()
            .map(|row| {
                (
                    row.part.sku.as_str(),
                    row.needed.0,
                    row.reserved.0,
                    row.drafted.0 + row.ordered.0,
                    row.missing.0,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("MB-GUIDE", 6, 1, 2, 3),
                ("MB-MOTOR", 2, 0, 0, 2),
                ("MB-SEAL", 5, 0, 0, 5),
                ("MB-CELL", 1, 1, 0, 0),
                ("MB-BOLT", 9, 0, 0, 9),
            ]
        );
        assert_eq!(
            view.parts[0].line_ids,
            [Uuid::from_u128(10), Uuid::from_u128(12)]
        );
        // More on order than missing never goes negative.
        let covered = HashMap::from([(
            part("MB-MOTOR"),
            OnOrder {
                drafted: Pieces(0),
                ordered: Pieces(5),
            },
        )]);
        assert_eq!(
            availability(&coverage(), &covered).unwrap().parts[1].missing,
            Pieces(0)
        );
        let json = serde_json::to_value(&view.parts[0]).unwrap();
        assert_eq!(json["needed"], json!({"value": "6", "unit": "EA"}));
        assert_eq!(json["sku"], "MB-GUIDE");
        let mut broken = coverage();
        broken.lines[0].outstanding = Pieces(9);
        assert_eq!(availability(&broken, &HashMap::new()), Err(Inconsistent));
    }

    #[test]
    fn proposal_groups_by_preferred_supplier_and_lists_what_it_cannot_buy() {
        let view = availability(&coverage(), &HashMap::new()).unwrap();
        let known = HashMap::from([
            (
                "MB-GUIDE".to_owned(),
                facts(Some(price("7.25", "1")), Some((1, 14))),
            ),
            (
                "MB-MOTOR".to_owned(),
                facts(Some(price("725", "100")), Some((1, 3))),
            ),
            ("MB-SEAL".to_owned(), facts(Some(price("1", "1")), None)),
            ("MB-BOLT".to_owned(), None),
        ]);
        let suppliers = HashMap::from([(Uuid::from_u128(1), supplier(1, "SUP-A"))]);
        let today = Date::constant(2026, 12, 20);
        let proposal = propose(&view, &known, &suppliers, today).unwrap();
        assert_eq!(proposal.purchase_orders.len(), 1);
        let order = &proposal.purchase_orders[0];
        assert_eq!(order.expected_date, "2027-01-03");
        assert_eq!(order.total, Money::parse("50.75", "EUR").unwrap());
        assert_eq!(
            order
                .lines
                .iter()
                .map(|line| (line.part.sku.as_str(), line.quantity.0, line.net.amount()))
                .collect::<Vec<_>>(),
            [
                ("MB-GUIDE", 5, "36.25".into()),
                ("MB-MOTOR", 2, "14.50".into())
            ]
        );
        let reasons: Vec<_> = proposal
            .unresolved
            .iter()
            .map(|row| (row.part.sku.as_str(), row.missing.0, row.reason))
            .collect();
        assert_eq!(
            reasons,
            [
                ("MB-SEAL", 5, Unresolved::NoPreferredSupplier),
                ("MB-BOLT", 9, Unresolved::UnknownArticle)
            ]
        );
        // A supplier Master Data no longer confirms, a missing price and a price per kilogram.
        let mut other = known.clone();
        other.insert("MB-MOTOR".into(), facts(None, Some((1, 3))));
        other.insert(
            "MB-GUIDE".into(),
            facts(Some(price("1", "1")), Some((2, 3))),
        );
        let mut per_kg = price("1", "1");
        per_kg.per = Quantity::parse("1", "KG").unwrap();
        other.insert("MB-SEAL".into(), facts(Some(per_kg), Some((1, 3))));
        let proposal = propose(&view, &other, &suppliers, today).unwrap();
        assert!(proposal.purchase_orders.is_empty());
        let reasons: Vec<_> = proposal.unresolved.iter().map(|row| row.reason).collect();
        assert_eq!(
            reasons,
            [
                Unresolved::SupplierUnavailable,
                Unresolved::NoPurchasePrice,
                Unresolved::PriceUnitMismatch,
                Unresolved::UnknownArticle
            ]
        );
        // Every missing part needs facts; a gap is an owner failure, not an empty proposal.
        assert_eq!(
            propose(&view, &HashMap::new(), &suppliers, today),
            Err(Inconsistent)
        );
    }

    #[test]
    fn pieces_are_whole_count_quantities_on_the_wire() {
        assert_eq!(
            serde_json::from_value::<Pieces>(json!({"value": "3", "unit": "EA"})).unwrap(),
            Pieces(3)
        );
        for invalid in [
            json!({"value": "1.5", "unit": "EA"}),
            json!({"value": "-1", "unit": "EA"}),
            json!({"value": "1", "unit": "KG"}),
            json!("3"),
        ] {
            assert!(serde_json::from_value::<Pieces>(invalid).is_err());
        }
    }
}
