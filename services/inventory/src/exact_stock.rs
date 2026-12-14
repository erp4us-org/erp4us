//! The exact pool representation shared by held receipts and free-stock postings.

use crate::stock_identity::CatalogStock;
use mongodb::bson::{self, Document, doc};
use serde::{Deserialize, Serialize};

pub(crate) const VERSION: i32 = 2;
pub(crate) const MICRO: u128 = 1_000_000;
pub(crate) const STOCK_LIMIT: u128 = 10_u128.pow(24);

/// Bulk EA readers omit exact pools without hiding unknown or mixed legacy rows.
pub(crate) fn pool_shape() -> Document {
    doc! {
        "schemaVersion": VERSION,
        "exactBalance": {"$type": "object"},
        "onHand": {"$exists": false},
        "available": {"$exists": false},
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Quantity {
    pub(crate) value: String,
    pub(crate) unit: String,
}

impl Quantity {
    pub(crate) fn from_micros(micros: u128, unit: &str) -> Option<Self> {
        if micros >= STOCK_LIMIT {
            return None;
        }
        let whole = micros / MICRO;
        let fraction = micros % MICRO;
        let value = if fraction == 0 {
            whole.to_string()
        } else {
            format!("{whole}.{fraction:06}")
                .trim_end_matches('0')
                .to_owned()
        };
        Some(Self {
            value,
            unit: unit.to_owned(),
        })
    }

    pub(crate) fn microunits(&self) -> Option<u128> {
        let (whole, fraction) = match self.value.split_once('.') {
            Some((whole, fraction)) if !fraction.is_empty() && !fraction.ends_with('0') => {
                (whole, fraction)
            }
            Some(_) => return None,
            None => (self.value.as_str(), ""),
        };
        if !(1..=16).contains(&self.unit.len())
            || !self.unit.starts_with(|c: char| c.is_ascii_uppercase())
            || !self
                .unit
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b"_-".contains(&b))
            || !(1..=18).contains(&whole.len())
            || (whole != "0" && whole.starts_with('0'))
            || fraction.len() > 6
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        format!("{whole}{fraction:0<6}").parse().ok()
    }

    pub(crate) fn positive_microunits(&self) -> Option<u128> {
        self.microunits().filter(|value| *value != 0)
    }

    pub(crate) fn on_increment(&self, increment: &Self) -> Option<u128> {
        if self.unit != increment.unit {
            return None;
        }
        let value = self.microunits()?;
        value
            .is_multiple_of(increment.positive_microunits()?)
            .then_some(value)
    }

    pub(crate) fn uses_increment(&self, increment: &Self) -> bool {
        self.on_increment(increment).is_some_and(|value| value > 0)
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Balance {
    pub(crate) on_hand: Quantity,
    pub(crate) available: Quantity,
    pub(crate) increment: Quantity,
}

impl Balance {
    pub(crate) fn read(row: &Document, stock: &CatalogStock<'_>) -> Option<Self> {
        if row.get_i32("schemaVersion") != Ok(VERSION)
            || row.get_document("_id") != Ok(&stock.balance_id())
            || row.contains_key("available")
            || row.contains_key("onHand")
        {
            return None;
        }
        let balance: Self =
            bson::from_document(row.get_document("exactBalance").ok()?.clone()).ok()?;
        (balance.available.on_increment(&balance.increment)?
            <= balance.on_hand.on_increment(&balance.increment)?)
        .then_some(balance)
    }

    pub(crate) fn document(&self, id: &Document) -> mongodb::error::Result<Document> {
        Ok(doc! {
            "_id": id, "schemaVersion": VERSION,
            "exactBalance": bson::to_document(self).map_err(mongodb::error::Error::custom)?,
        })
    }
}
