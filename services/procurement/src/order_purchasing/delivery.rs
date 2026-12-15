//! When a quotation or an order can be delivered, from material only (no capacity).
//!
//! One fixed rule per line: the earliest day the whole quantity is there, either from what is
//! reserved and free in stock (today) and the open purchase orders (the supplier's confirmed
//! date, else the expected date), or by buying the rest new today (today plus the preferred
//! supplier's lead time). Received goods go to the orders already waiting for the article
//! first, so a new line queues behind them; an order line keeps its place in Inventory's queue.
//! Without a lead time the new purchase has no date, and the line date is unknown rather than
//! guessed. The order date is the latest line date. Computing it reads and reserves nothing.
use super::Pieces;
use crate::terms::Supplier;
use jiff::{ToSpan, civil::Date};
use serde::Serialize;
use uuid::Uuid;

/// Where existing supply of an article comes from.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Origin {
    /// Free stock in the warehouse, there today.
    Stock,
    /// The open quantity of an issued purchase order line.
    PurchaseOrder {
        purchase_order_id: Uuid,
        purchase_order_number: Option<String>,
        confirmed: bool,
    },
}

/// Existing supply of an article: free stock first, then open purchase order lines by date.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Supply {
    pub date: Date,
    pub quantity: i64,
    pub origin: Origin,
}

/// Which date of a purchase order a figure uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DateBasis {
    /// The supplier's confirmed delivery date.
    Confirmed,
    /// Issue date plus lead time; the supplier has not confirmed yet.
    Expected,
}

/// Where the pieces of a line come from, each with its date.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub(crate) enum Source {
    /// Already reserved for this order line.
    Reserved { quantity: Pieces, date: String },
    /// Free stock nobody has reserved.
    Stock { quantity: Pieces, date: String },
    /// An issued purchase order not yet received.
    PurchaseOrder {
        quantity: Pieces,
        date: String,
        date_basis: DateBasis,
        purchase_order_id: Uuid,
        purchase_order_number: Option<String>,
    },
    /// A purchase not placed yet, if it were sent today.
    NewPurchase {
        quantity: Pieces,
        date: String,
        supplier: Supplier,
        lead_time_days: u16,
    },
}

/// Why a line has no date.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Undated {
    /// No article with this SKU in Master Data.
    UnknownArticle,
    /// The article has no preferred supplier, so no lead time.
    NoLeadTime,
    /// The preferred supplier is no longer a supplier of this company.
    SupplierUnavailable,
}

/// What one line needs and what can serve it.
pub(crate) struct Demand<'a> {
    /// Already reserved for the line.
    pub reserved: i64,
    /// Still to be covered.
    pub need: i64,
    /// Pieces of the existing supply that earlier waiting demand takes first.
    pub ahead: i64,
    pub supply: &'a [Supply],
    /// The preferred supplier and its lead time, for buying new.
    pub purchase: Result<(&'a Supplier, u16), Undated>,
}

/// The date of one line and the figures it is made of.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LineDate {
    pub date: Option<Date>,
    pub unknown: Option<Undated>,
    pub sources: Vec<Source>,
}

fn pieces(quantity: i64) -> Pieces {
    Pieces(quantity)
}

fn used(today: Date, supply: &Supply, quantity: i64) -> Source {
    let date = supply.date.max(today).to_string();
    match &supply.origin {
        Origin::Stock => Source::Stock {
            quantity: pieces(quantity),
            date,
        },
        Origin::PurchaseOrder {
            purchase_order_id,
            purchase_order_number,
            confirmed,
        } => Source::PurchaseOrder {
            quantity: pieces(quantity),
            date,
            date_basis: if *confirmed {
                DateBasis::Confirmed
            } else {
                DateBasis::Expected
            },
            purchase_order_id: *purchase_order_id,
            purchase_order_number: purchase_order_number.clone(),
        },
    }
}

/// The earliest day the whole line is there.
pub(crate) fn line_date(today: Date, demand: Demand<'_>) -> LineDate {
    let mut sources = Vec::new();
    if demand.reserved > 0 {
        sources.push(Source::Reserved {
            quantity: pieces(demand.reserved),
            date: today.to_string(),
        });
    }
    if demand.need <= 0 {
        return LineDate {
            date: Some(today),
            unknown: None,
            sources,
        };
    }
    // Existing supply, after the demand ahead has taken its share.
    let (mut skip, mut left) = (demand.ahead.max(0), demand.need);
    let mut taken: Vec<(&Supply, i64)> = Vec::new();
    for supply in demand.supply {
        let skipped = skip.min(supply.quantity);
        skip -= skipped;
        let take = (supply.quantity - skipped).min(left);
        if take > 0 {
            taken.push((supply, take));
            left -= take;
        }
        if left == 0 {
            break;
        }
    }
    let existing = (left == 0).then(|| {
        taken
            .iter()
            .map(|(supply, _)| supply.date.max(today))
            .max()
            .unwrap_or(today)
    });
    let from_stock: Vec<(&Supply, i64)> = taken
        .iter()
        .filter(|(supply, _)| supply.origin == Origin::Stock)
        .copied()
        .collect();
    let in_stock: i64 = from_stock.iter().map(|(_, quantity)| quantity).sum();
    let bought = demand.purchase.map(|(supplier, days)| {
        let date = today.checked_add(i64::from(days).days()).ok();
        (supplier, days, date)
    });
    match (existing, &bought) {
        (Some(date), Ok((_, _, Some(new)))) if date > *new => {}
        (Some(date), _) => {
            sources.extend(taken.iter().map(|(supply, n)| used(today, supply, *n)));
            return LineDate {
                date: Some(date),
                unknown: None,
                sources,
            };
        }
        _ => {}
    }
    sources.extend(from_stock.iter().map(|(supply, n)| used(today, supply, *n)));
    match bought {
        Ok((supplier, lead_time_days, Some(date))) => {
            sources.push(Source::NewPurchase {
                quantity: pieces(demand.need - in_stock),
                date: date.to_string(),
                supplier: supplier.clone(),
                lead_time_days,
            });
            LineDate {
                date: Some(date),
                unknown: None,
                sources,
            }
        }
        Ok((_, _, None)) => LineDate {
            date: None,
            unknown: Some(Undated::NoLeadTime),
            sources,
        },
        Err(reason) => LineDate {
            date: None,
            unknown: Some(reason),
            sources,
        },
    }
}

/// The date of the whole order: the latest line date, unknown if any line is unknown.
pub(crate) fn order_date(lines: &[LineDate]) -> Option<Date> {
    lines
        .iter()
        .map(|line| line.date)
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: Date = Date::constant(2026, 12, 15);

    fn supplier() -> Supplier {
        Supplier {
            id: Uuid::from_u128(1),
            code: "SUP-A".into(),
            name: "Synthetic Supplier A".into(),
        }
    }

    fn stock(quantity: i64) -> Supply {
        Supply {
            date: TODAY,
            quantity,
            origin: Origin::Stock,
        }
    }

    fn order(n: u128, date: Date, quantity: i64, confirmed: bool) -> Supply {
        Supply {
            date,
            quantity,
            origin: Origin::PurchaseOrder {
                purchase_order_id: Uuid::from_u128(n),
                purchase_order_number: Some(format!("PO-{n:08}")),
                confirmed,
            },
        }
    }

    fn date(
        need: i64,
        ahead: i64,
        supply: &[Supply],
        purchase: Result<(&Supplier, u16), Undated>,
    ) -> LineDate {
        line_date(
            TODAY,
            Demand {
                reserved: 0,
                need,
                ahead,
                supply,
                purchase,
            },
        )
    }

    #[test]
    fn free_stock_delivers_today() {
        let supplier = supplier();
        let line = date(2, 0, &[stock(5)], Ok((&supplier, 14)));
        assert_eq!(line.date, Some(TODAY));
        assert_eq!(
            line.sources,
            [Source::Stock {
                quantity: Pieces(2),
                date: "2026-12-15".into()
            }]
        );
    }

    #[test]
    fn an_open_purchase_order_beats_a_new_purchase_and_names_its_date_basis() {
        let supplier = supplier();
        let supply = [
            stock(1),
            order(7, Date::constant(2026, 12, 22), 3, true),
            order(8, Date::constant(2027, 1, 20), 5, false),
        ];
        // 1 from stock and 1 from the confirmed order on 22 December.
        let line = date(2, 0, &supply, Ok((&supplier, 14)));
        assert_eq!(line.date, Some(Date::constant(2026, 12, 22)));
        assert!(matches!(
            &line.sources[1],
            Source::PurchaseOrder { quantity: Pieces(1), date_basis: DateBasis::Confirmed, purchase_order_number: Some(number), .. }
                if number == "PO-00000007"
        ));
        // Waiting orders take the first 4 pieces; buying new (29 December) is then earlier
        // than the unconfirmed order of 20 January, and stock is all spoken for.
        let line = date(2, 4, &supply, Ok((&supplier, 14)));
        assert_eq!(line.date, Some(Date::constant(2026, 12, 29)));
        assert_eq!(
            line.sources,
            [Source::NewPurchase {
                quantity: Pieces(2),
                date: "2026-12-29".into(),
                supplier: supplier.clone(),
                lead_time_days: 14
            }]
        );
    }

    #[test]
    fn the_rest_is_bought_new_with_the_lead_time() {
        let supplier = supplier();
        let line = date(5, 0, &[stock(2)], Ok((&supplier, 10)));
        assert_eq!(line.date, Some(Date::constant(2026, 12, 25)));
        assert_eq!(line.sources.len(), 2);
        assert!(matches!(
            line.sources[1],
            Source::NewPurchase {
                quantity: Pieces(3),
                ..
            }
        ));
    }

    #[test]
    fn without_a_lead_time_the_date_is_unknown_never_guessed() {
        let line = date(5, 0, &[stock(2)], Err(Undated::NoLeadTime));
        assert_eq!((line.date, line.unknown), (None, Some(Undated::NoLeadTime)));
        // Enough existing supply needs no lead time.
        let line = date(2, 0, &[stock(2)], Err(Undated::NoLeadTime));
        assert_eq!(line.date, Some(TODAY));
        let lines = [line, date(1, 0, &[], Err(Undated::UnknownArticle))];
        assert_eq!(order_date(&lines), None);
    }

    #[test]
    fn an_overdue_order_counts_from_today_and_the_order_date_is_the_latest_line() {
        let supplier = supplier();
        let late = [order(7, Date::constant(2026, 12, 1), 2, false)];
        let first = date(2, 0, &late, Ok((&supplier, 30)));
        assert_eq!(first.date, Some(TODAY));
        let reserved = line_date(
            TODAY,
            Demand {
                reserved: 3,
                need: 0,
                ahead: 0,
                supply: &[],
                purchase: Err(Undated::NoLeadTime),
            },
        );
        assert_eq!(reserved.date, Some(TODAY));
        let second = date(1, 0, &[], Ok((&supplier, 3)));
        assert_eq!(
            order_date(&[first, reserved, second]),
            Some(Date::constant(2026, 12, 18))
        );
    }
}
