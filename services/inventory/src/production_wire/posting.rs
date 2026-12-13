//! Pool effects of a production posting. The Inventory adapter verifies and
//! consumes the exact located portion separately in the same transaction.

use super::{CompletionRecorded, Envelope, owner_context};
use crate::{
    material_plan::execution_basis,
    netting::{Item, positive, readiness::Destination},
};
use mongodb::bson::Document;
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) mod fact;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reject {
    InvalidPlan,
    DifferentActuals,
    UnknownStock,
    MissingHold,
    InvalidStock,
}

#[derive(Debug)]
pub(crate) struct BoundRun<'a> {
    completion: &'a Envelope<CompletionRecorded>,
    pub(crate) warehouse: Uuid,
    pub(crate) output: Item,
    output_pieces: i32,
    original_output_hold: i32,
    pub(crate) destination: Destination,
    pub(crate) inputs: BTreeMap<Item, i32>,
    pub(crate) original_holds: BTreeMap<Item, i32>,
}

pub(crate) fn bind<'a>(
    event: &'a Envelope<CompletionRecorded>,
    stored_plan: &Document,
) -> Result<BoundRun<'a>, Reject> {
    event.validate().map_err(|_| Reject::DifferentActuals)?;
    let scope = owner_context(event).ok_or(Reject::InvalidPlan)?;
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
        completion: event,
        warehouse: basis.warehouse,
        output,
        output_pieces: requirements.output_pieces,
        original_output_hold,
        destination: requirements.destination,
        inputs: requirements.inputs,
        original_holds: basis.original_holds,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stock {
    pub(crate) on_hand: i32,
    pub(crate) available: i32,
    /// Current hold for this input's run or this output's destination.
    pub(crate) held: i32,
}

impl Stock {
    pub(crate) fn consistent(self) -> bool {
        self.held >= 0
            && self.available >= 0
            && self
                .available
                .checked_add(self.held)
                .is_some_and(|accounted| accounted <= self.on_hand)
    }
}

#[derive(Debug)]
pub(crate) struct Posting<'a, 'event> {
    run: &'a BoundRun<'event>,
    pub(crate) balances: BTreeMap<Item, Stock>,
}

impl<'event> BoundRun<'event> {
    pub(crate) fn effect(
        &self,
        current: &BTreeMap<Item, Stock>,
        located: &BTreeMap<Item, i32>,
    ) -> Result<Posting<'_, 'event>, Reject> {
        if current.len() != self.inputs.len() + 1 {
            return Err(Reject::UnknownStock);
        }
        let mut next = BTreeMap::new();
        for (item, required) in &self.inputs {
            let stock = current.get(item).copied().ok_or(Reject::UnknownStock)?;
            let bin_pieces = located.get(item).copied().unwrap_or_default();
            if !(0..=*required).contains(&bin_pieces) {
                return Err(Reject::InvalidStock);
            }
            let pool_required = required - bin_pieces;
            if !stock.consistent() || stock.held > pool_required {
                return Err(Reject::InvalidStock);
            }
            if stock.held < pool_required {
                return Err(Reject::MissingHold);
            }
            next.insert(
                item.clone(),
                Stock {
                    on_hand: stock.on_hand - pool_required,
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
        Ok(Posting {
            run: self,
            balances: next,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
