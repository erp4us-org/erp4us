//! Read-only production readiness from a scoped Inventory snapshot.

use super::{
    Failure, Organization, Reject, SalesLine, Store,
    production::{Execution, POSTINGS, posting_key, read_stock},
    records,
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
pub(in crate::receipt) struct Observation {
    pub(in crate::receipt) plan: Uuid,
    pub(in crate::receipt) output_pieces: i32,
    pub(in crate::receipt) inputs: BTreeMap<Item, InputEvidence>,
}

fn reject(error: Unavailable) -> Reject {
    match error {
        Unavailable::MakeRowNotFound => Reject::NotFound,
        Unavailable::Ineligible => Reject::PlanIneligible,
        Unavailable::InvalidEvidence => Reject::InvalidState,
    }
}

impl Store {
    /// `scope` is the already verified actor/scope, not selectors from a body.
    pub(in crate::receipt) async fn observe_before_production(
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
            self.check_execution_warehouse(warehouse)?;
            let revision = output.revision.as_deref().ok_or(Reject::InvalidState)?;
            let key = posting_key(sales, id, &output.sku, revision);
            if let Some(posted) = self
                .db
                .collection::<Document>(POSTINGS)
                .find_one(doc! {"_id": &key})
                .session(&mut *session)
                .await?
            {
                if posted.get_i32("schemaVersion") != Ok(records::SCHEMA)
                    || posted.get_document("_id") != Ok(&key)
                    || posted.get_document("reservationKey") != Ok(&records::sales_key(sales))
                    || records::id(&posted, "warehouseId")? != warehouse
                {
                    return Err(Reject::InvalidState.into());
                }
                return Err(Reject::PlanIneligible.into());
            }
            let mut guard = records::waiting_guard(plan, sales, id, warehouse)?;
            guard.insert("reserved", 0);
            if !self
                .db
                .collection::<Document>("reservations")
                .find_one(guard.clone())
                .session(&mut *session)
                .await?
                .is_some_and(|row| {
                    records::is_waiting(&row, &guard) && row.get_i32("reserved") == Ok(0)
                })
            {
                return Err(Reject::InvalidState.into());
            }

            let balances = self.db.collection::<Document>("balances");
            let execution = Execution {
                sales,
                plan: id,
                warehouse,
            };
            let mut holds = BTreeMap::new();
            for (item, &required) in &basis.requirements.inputs {
                let (pool, held) = match &item.revision {
                    None => {
                        let hold = self
                            .leaf_hold(session, &saved, execution, item, required)
                            .await?;
                        let held = self
                            .observe_leaf_hold(session, scope, execution, item, &hold)
                            .await?;
                        (hold.pool, held)
                    }
                    Some(_) => {
                        if basis.original_holds.get(item) != Some(&0) {
                            return Err(Reject::PlanIneligible.into());
                        }
                        let held = if self
                            .child_hold(session, execution, item, output, required)
                            .await?
                            .is_some()
                        {
                            required
                        } else {
                            0
                        };
                        (held, held)
                    }
                };
                if !read_stock(&balances, session, &execution.stock(item), pool)
                    .await?
                    .consistent()
                {
                    return Err(Reject::InvalidState.into());
                }
                holds.insert(item.clone(), held);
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
