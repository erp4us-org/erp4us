use crate::{
    Currency, EurAmount, IssuedState, Pieces, Unit, code, id, pin, sku,
    values::{timestamp, unit_price},
};
use serde::Deserialize;
use std::{collections::HashSet, num::NonZeroU32};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
pub struct IssuedPurchaseBatch {
    #[serde(deserialize_with = "id")]
    pub batch_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub plan_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub proposal_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub order_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub line_id: Uuid,
    pub terms_revision: NonZeroU32,
    #[serde(deserialize_with = "id")]
    pub policy_id: Uuid,
    pub policy_revision: NonZeroU32,
    pub state: IssuedState,
    pub currency: Currency,
    pub total: EurAmount,
    #[serde(deserialize_with = "timestamp")]
    pub issued_at: String,
    pub purchase_orders: Vec<IssuedPurchaseOrder>,
}

impl IssuedPurchaseBatch {
    pub(crate) fn valid(&self, plan_id: Uuid) -> bool {
        let mut orders = HashSet::new();
        let mut suppliers = HashSet::new();
        self.plan_id == plan_id
            && self.terms_revision.get() <= i32::MAX as u32
            && self.policy_revision.get() <= i32::MAX as u32
            && !self.purchase_orders.is_empty()
            && self
                .purchase_orders
                .iter()
                .map(|order| order.lines.len())
                .sum::<usize>()
                <= 32
            && self.purchase_orders.iter().all(|order| {
                order.valid()
                    && orders.insert(order.purchase_order_id)
                    && suppliers.insert(order.supplier.id)
            })
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct IssuedPurchaseOrder {
    #[serde(deserialize_with = "id")]
    pub purchase_order_id: Uuid,
    pub supplier: SupplierSnapshot,
    pub total: EurAmount,
    pub lines: Vec<IssuedPurchaseLine>,
}

impl IssuedPurchaseOrder {
    pub(crate) fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        (1..=32).contains(&self.lines.len())
            && self.supplier.valid()
            && self.lines.iter().all(|line| {
                ids.insert(line.purchase_line_id)
                    && sku(&line.sku)
                    && line.revision.as_deref().is_none_or(pin)
            })
    }
}

/// Historical commercial snapshot; this is not a Master Data Partner record.
#[derive(Clone, Debug, Deserialize)]
pub struct SupplierSnapshot {
    #[serde(deserialize_with = "id")]
    pub id: Uuid,
    pub code: String,
    pub name: String,
}

impl SupplierSnapshot {
    pub(crate) fn valid(&self) -> bool {
        code(&self.code, 32) && (1..=120).contains(&self.name.chars().count())
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct IssuedPurchaseLine {
    #[serde(deserialize_with = "id")]
    pub purchase_line_id: Uuid,
    pub sku: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub revision: Option<String>,
    pub unit: Unit,
    pub pieces: Pieces,
    #[serde(deserialize_with = "unit_price")]
    pub unit_price: EurAmount,
    pub line_total: EurAmount,
}
