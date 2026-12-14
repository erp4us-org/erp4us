//! Complete frozen evidence for the internal Inventory owner rehearsal.

use super::{Bom, Quantity, id, object, required_revision};
use crate::exact_stock::{MICRO, STOCK_LIMIT};
use crate::material_plan::{Item, UNAVAILABLE};
use crate::values::StockQuantity;
use axum::http::StatusCode;
use mongodb::bson::{self, Document};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[cfg(test)]
mod owner;
#[cfg(test)]
mod receiving;
pub(crate) mod relay;

const MAX_LEAVES: usize = 32;
const MAX_ALLOCATIONS: usize = 128;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Basis {
    Material {
        #[serde(deserialize_with = "object")]
        bom: Bom,
        #[serde(rename = "warehouseId", with = "id")]
        warehouse_id: Uuid,
        pieces: i32,
    },
    ServiceOnly,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Leaf {
    sku: String,
    #[serde(deserialize_with = "required_revision")]
    revision: Option<String>,
    #[serde(with = "id")]
    article_id: Uuid,
    unit_roles_revision: i32,
    #[serde(deserialize_with = "object")]
    stock_increment: Quantity,
    #[serde(deserialize_with = "object")]
    gross_stock: Quantity,
    #[serde(deserialize_with = "object")]
    covered_stock: Quantity,
    #[serde(deserialize_with = "object")]
    net_shortage_stock: Quantity,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "optional_id")]
    demand_id: Option<Uuid>,
}

mod optional_id {
    use super::*;
    use serde::Deserializer;

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Option<Uuid>, D::Error> {
        // This field is omitted for covered leaves. Present IDs must be canonical.
        id::deserialize(input).map(Some)
    }

    pub(super) fn serialize<S: serde::Serializer>(
        value: &Option<Uuid>,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => id::serialize(value, output),
            None => output.serialize_none(),
        }
    }
}

impl Leaf {
    fn item(&self) -> Item {
        Item {
            sku: self.sku.clone(),
            revision: self.revision.clone(),
        }
    }

    fn checked_shortage(&self) -> Option<u128> {
        let gross = self.gross_stock.on_increment(&self.stock_increment)?;
        let covered = self.covered_stock.on_increment(&self.stock_increment)?;
        let shortage = self
            .net_shortage_stock
            .on_increment(&self.stock_increment)?;
        (gross > 0
            && covered.checked_add(shortage) == Some(gross)
            && self.demand_id.is_some() == (shortage > 0)
            && self.demand_id.is_none_or(|id| !id.is_nil())
            && !self.article_id.is_nil()
            && self.unit_roles_revision > 0)
            .then_some(shortage)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Evidence {
    #[serde(with = "id")]
    source_event_id: Uuid,
    #[serde(deserialize_with = "object")]
    basis: Basis,
    #[serde(deserialize_with = "rows")]
    leaves: Vec<Leaf>,
}

impl Evidence {
    fn checked(&self) -> Option<BTreeMap<Uuid, (&Leaf, u128)>> {
        if self.source_event_id.is_nil() {
            return None;
        }
        match &self.basis {
            Basis::Material {
                bom,
                warehouse_id,
                pieces,
            } => {
                let root = Item {
                    sku: bom.sku.clone(),
                    revision: Some(bom.revision.clone()),
                };
                if !root.valid()
                    || warehouse_id.is_nil()
                    || !(1..=1000).contains(pieces)
                    || !(1..=MAX_LEAVES).contains(&self.leaves.len())
                {
                    return None;
                }
            }
            Basis::ServiceOnly if !self.leaves.is_empty() => return None,
            Basis::ServiceOnly => {}
        }
        let mut previous = None;
        let mut demands = BTreeMap::new();
        for leaf in &self.leaves {
            let item = leaf.item();
            if !item.valid() || previous.is_some_and(|prior| prior >= item) {
                return None;
            }
            let shortage = leaf.checked_shortage()?;
            if let Some(demand) = leaf.demand_id
                && demands.insert(demand, (leaf, shortage)).is_some()
            {
                return None;
            }
            previous = Some(item);
        }
        Some(demands)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pack {
    #[serde(with = "id")]
    rule_id: Uuid,
    rule_revision: i32,
    #[serde(deserialize_with = "object")]
    stock_per_pack: Quantity,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
#[expect(
    clippy::large_enum_variant,
    reason = "a short-lived wire tag; `make` carries no data"
)]
enum Sourcing {
    Make,
    Buy {
        #[serde(rename = "supplierId", with = "id")]
        supplier_id: Uuid,
        #[serde(deserialize_with = "object")]
        purchase: Quantity,
        #[serde(rename = "purchaseIncrement", deserialize_with = "object")]
        purchase_increment: Quantity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pack: Option<Pack>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Intent {
    #[serde(with = "id")]
    demand_id: Uuid,
    #[serde(deserialize_with = "object")]
    allocated_stock: Quantity,
    #[serde(deserialize_with = "object")]
    sourcing: Sourcing,
}

impl Intent {
    fn checked(&self, leaf: &Leaf) -> Option<u128> {
        let stock = self.allocated_stock.on_increment(&leaf.stock_increment)?;
        if stock == 0 {
            return None;
        }
        let Sourcing::Buy {
            supplier_id,
            purchase,
            purchase_increment,
            pack,
        } = &self.sourcing
        else {
            return Some(stock);
        };
        if supplier_id.is_nil() {
            return None;
        }
        let converted = frozen_stock(
            purchase,
            purchase_increment,
            pack.as_ref(),
            &leaf.stock_increment,
        )?;
        (converted == stock).then_some(stock)
    }
}

/// Convert an individual quantity using only the captured rule and increments.
/// The caller owns the ordered and cumulative limits.
fn frozen_stock(
    accepted: &Quantity,
    purchase_increment: &Quantity,
    pack: Option<&Pack>,
    stock_increment: &Quantity,
) -> Option<u128> {
    let purchase = accepted.on_increment(purchase_increment)?;
    let increment = stock_increment.positive_microunits()?;
    let stock = match pack {
        None if purchase_increment == stock_increment => purchase,
        Some(pack)
            if !pack.rule_id.is_nil()
                && pack.rule_revision > 0
                && accepted.unit != stock_increment.unit =>
        {
            let per_pack = pack.stock_per_pack.on_increment(stock_increment)?;
            // A representable stock result multiplied by MICRO fits in u128.
            let scaled = purchase.checked_mul(per_pack)?;
            if !scaled.is_multiple_of(MICRO) {
                return None;
            }
            scaled / MICRO
        }
        _ => return None,
    };
    ((1..STOCK_LIMIT).contains(&stock) && stock.is_multiple_of(increment)).then_some(stock)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Allocation {
    #[serde(with = "id")]
    allocation_id: Uuid,
    #[serde(with = "id")]
    command_id: Uuid,
    #[serde(with = "id")]
    actor_id: Uuid,
    #[serde(deserialize_with = "object")]
    intent: Intent,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct View {
    #[serde(with = "id")]
    plan_id: Uuid,
    #[serde(with = "id")]
    order_id: Uuid,
    #[serde(with = "id")]
    line_id: Uuid,
    #[serde(deserialize_with = "object")]
    evidence: Evidence,
    #[serde(deserialize_with = "rows")]
    allocations: Vec<Allocation>,
}

fn rows<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(
    input: D,
) -> Result<Vec<T>, D::Error> {
    Vec::<Document>::deserialize(input)?
        .into_iter()
        .map(|row| bson::from_document(row).map_err(serde::de::Error::custom))
        .collect()
}

impl View {
    fn remaining(&self) -> Option<BTreeMap<Uuid, (&Leaf, u128)>> {
        let mut demands = self.evidence.checked()?;
        if self.allocations.len() > MAX_ALLOCATIONS {
            return None;
        }
        let mut allocation_ids = BTreeSet::new();
        let mut commands = BTreeSet::new();
        for allocation in &self.allocations {
            if !allocation_ids.insert(allocation.allocation_id)
                || !commands.insert(allocation.command_id)
            {
                return None;
            }
            let (leaf, remaining) = demands.get_mut(&allocation.intent.demand_id)?;
            *remaining = remaining.checked_sub(allocation.intent.checked(leaf)?)?;
        }
        Some(demands)
    }
}

pub(in crate::material_plan) fn read(
    record: &Document,
    order: Uuid,
    line: Uuid,
) -> Result<View, StatusCode> {
    if ["plan", "structure", "handoff", "exactPlan"]
        .iter()
        .any(|field| record.contains_key(field))
    {
        return Err(UNAVAILABLE);
    }
    let payload = record
        .get_document("exactSavedPlan")
        .map_err(|_| UNAVAILABLE)?;
    let plan: View = bson::from_document(payload.clone()).map_err(|_| UNAVAILABLE)?;
    if plan.order_id != order || plan.line_id != line || plan.remaining().is_none() {
        return Err(UNAVAILABLE);
    }
    Ok(plan)
}
