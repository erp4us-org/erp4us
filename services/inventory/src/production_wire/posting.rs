//! Test-only posting decision. A future Inventory adapter must read all this
//! evidence and apply the result inside one scoped owner transaction.

use super::{CompletionRecorded, Envelope, parse_id};
use crate::{
    material_plan::execution_basis,
    netting::{Item, positive, readiness::Destination},
};
use erp4us_identity::Scope;
use mongodb::bson::Document;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
enum Reject {
    InvalidPlan,
    DifferentActuals,
    UnknownStock,
    MissingHold,
    InvalidStock,
}

#[derive(Debug, PartialEq, Eq)]
struct BoundRun {
    warehouse: Uuid,
    output: Item,
    output_pieces: i32,
    original_output_hold: i32,
    destination: Destination,
    inputs: BTreeMap<Item, i32>,
}

fn bind(event: &Envelope<CompletionRecorded>, stored_plan: &Document) -> Result<BoundRun, Reject> {
    event.validate().map_err(|_| Reject::DifferentActuals)?;
    let scope = Scope {
        tenant: event.tenant_id.ok_or(Reject::InvalidPlan)?,
        organization: event.organization_id.ok_or(Reject::InvalidPlan)?,
        actor: event
            .actor
            .as_ref()
            .and_then(|actor| parse_id(&actor.id))
            .ok_or(Reject::InvalidPlan)?,
    };
    let fact = &event.payload;
    let output = Item {
        sku: fact.sku.clone(),
        revision: Some(fact.revision.clone()),
    };
    let basis = execution_basis::decode(stored_plan, scope, fact.order_id, fact.line_id, &output)
        .map_err(|_| Reject::InvalidPlan)?;
    if basis.plan != fact.plan_id {
        return Err(Reject::InvalidPlan);
    }
    let requirements = basis.requirements;
    if positive(&fact.output_pieces) != Some(requirements.output_pieces)
        || fact.inputs.len() != requirements.inputs.len()
        || fact.inputs.iter().any(|input| {
            let item = Item {
                sku: input.sku.clone(),
                revision: input.revision.clone(),
            };
            requirements.inputs.get(&item).copied() != positive(&input.pieces)
        })
    {
        return Err(Reject::DifferentActuals);
    }
    let original_output_hold = match &requirements.destination {
        Destination::SalesLine => 0,
        Destination::ParentRun { required, .. } => required - requirements.output_pieces,
    };
    Ok(BoundRun {
        warehouse: basis.warehouse,
        output,
        output_pieces: requirements.output_pieces,
        original_output_hold,
        destination: requirements.destination,
        inputs: requirements.inputs,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stock {
    on_hand: i32,
    available: i32,
    /// Current hold for this input's run or this output's destination.
    held: i32,
}

impl Stock {
    fn consistent(self) -> bool {
        self.held >= 0
            && self.available >= 0
            && self
                .available
                .checked_add(self.held)
                .is_some_and(|accounted| accounted <= self.on_hand)
    }
}

impl BoundRun {
    fn effect(&self, current: &BTreeMap<Item, Stock>) -> Result<BTreeMap<Item, Stock>, Reject> {
        if current.len() != self.inputs.len() + 1 {
            return Err(Reject::UnknownStock);
        }
        let mut next = BTreeMap::new();
        for (item, required) in &self.inputs {
            let stock = current.get(item).copied().ok_or(Reject::UnknownStock)?;
            if !stock.consistent() || stock.held > *required {
                return Err(Reject::InvalidStock);
            }
            if stock.held < *required {
                return Err(Reject::MissingHold);
            }
            next.insert(
                item.clone(),
                Stock {
                    on_hand: stock.on_hand - required,
                    held: 0,
                    ..stock
                },
            );
        }
        let output = current
            .get(&self.output)
            .copied()
            .ok_or(Reject::UnknownStock)?;
        if !output.consistent() || output.held != self.original_output_hold {
            return Err(Reject::InvalidStock);
        }
        let on_hand = output
            .on_hand
            .checked_add(self.output_pieces)
            .ok_or(Reject::InvalidStock)?;
        let held = self
            .original_output_hold
            .checked_add(self.output_pieces)
            .ok_or(Reject::InvalidStock)?;
        next.insert(
            self.output.clone(),
            Stock {
                on_hand,
                held,
                ..output
            },
        );
        Ok(next)
    }
}

#[cfg(test)]
mod tests;
