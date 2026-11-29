//! Read-only replica-set proof before production posting exists. This is not
//! a routed API; once production posts, its dedicated hold records must also
//! participate in the same scoped snapshot.

use super::{
    Failure, LINES, Organization, PlanRowKey, Reject, SalesLine, StockKey, Store, records,
};
use crate::{
    material_plan::execution_basis,
    netting::{
        Item,
        readiness::{InputEvidence, Unavailable},
    },
};
use erp4us_identity::Scope;
use mongodb::bson::{Document, doc};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Observation {
    pub(super) plan: Uuid,
    pub(super) output_pieces: i32,
    pub(super) inputs: BTreeMap<Item, InputEvidence>,
}

fn reject(error: Unavailable) -> Reject {
    match error {
        Unavailable::Ineligible => Reject::PlanIneligible,
        Unavailable::InvalidEvidence => Reject::InvalidState,
    }
}

impl Store {
    /// `scope` is the already verified actor/scope, not selectors from a body.
    pub(super) async fn observe_before_production(
        &self,
        scope: Scope,
        order: Uuid,
        line: Uuid,
        output: &Item,
    ) -> Result<Observation, Failure> {
        let sales = SalesLine {
            scope: Organization {
                tenant: scope.tenant,
                organization: scope.organization,
            },
            order,
            line,
        };
        self.read_snapshot(async |session| {
            let saved = self
                .db
                .collection::<Document>("material_plans")
                .find_one(doc! {"_id": records::sales_key(sales)})
                .session(&mut *session)
                .await?
                .ok_or(Reject::NotFound)?;
            let basis =
                execution_basis::decode(&saved, scope, order, line, output).map_err(reject)?;
            let (plan, id, warehouse) = records::plan_header(&saved, sales)?;
            let guard = records::waiting_guard(plan, sales, id, warehouse)?;
            if !self
                .db
                .collection::<Document>("reservations")
                .find_one(guard.clone())
                .session(&mut *session)
                .await?
                .is_some_and(|row| records::is_waiting(&row, &guard))
            {
                return Err(Reject::InvalidState.into());
            }

            let balances = self.db.collection::<Document>("balances");
            let lines = self.db.collection::<Document>(LINES);
            let mut holds = basis.original_holds;
            for (item, held) in &mut holds {
                let row = PlanRowKey {
                    sales,
                    plan: basis.plan,
                    stock: StockKey {
                        scope: sales.scope,
                        warehouse: basis.warehouse,
                        item: item.clone(),
                    },
                };
                let stock = records::stock_key(&row.stock);
                let balance = balances
                    .find_one(doc! {"_id": &stock})
                    .session(&mut *session)
                    .await?
                    .filter(|balance| {
                        balance.get_document("_id") == Ok(&stock)
                            && balance.get_i32("schemaVersion") == Ok(records::SCHEMA)
                    })
                    .ok_or(Reject::InvalidState)?;
                // Absence uses the explicit original hold before any posted
                // receipt, not expected deliveries or the free-stock balance.
                if let Some(current) = lines
                    .find_one(doc! {"_id": records::row_key(&row)})
                    .session(&mut *session)
                    .await?
                {
                    let (binding, allocation) = records::read_line(&current)?;
                    let original = binding.binding.row.original;
                    let required = basis
                        .requirements
                        .inputs
                        .get(item)
                        .ok_or(Reject::InvalidState)?;
                    if binding.binding.row.key != row
                        || item.revision.is_some()
                        || original.requested != *required
                        || original.held != *held
                    {
                        return Err(Reject::InvalidState.into());
                    }
                    *held = allocation.held;
                }
                let free = balance
                    .get_i32("available")
                    .map_err(|_| Reject::InvalidState)?;
                let on_hand = balance
                    .get_i32("onHand")
                    .map_err(|_| Reject::InvalidState)?;
                if free < 0
                    || *held < 0
                    || free
                        .checked_add(*held)
                        .is_none_or(|accounted| accounted > on_hand)
                {
                    return Err(Reject::InvalidState.into());
                }
            }
            Ok(Observation {
                plan: basis.plan,
                output_pieces: basis.requirements.output_pieces,
                inputs: basis.requirements.observe(&holds).map_err(reject)?,
            })
        })
        .await
    }
}
