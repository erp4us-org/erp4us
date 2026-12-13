//! Current leaf allocations are provable only before execution posts.

use super::{
    Failure, Organization, Reject, SalesLine, Step, Store, primary,
    production::{CONSUMPTIONS, Execution, POSTINGS, posting_key, read_stock},
    records,
};
use crate::{
    material_plan::shortages::{self, Frozen, FrozenError},
    netting::readiness::InputEvidence,
};
use erp4us_identity::Scope;
use mongodb::{
    ClientSession,
    bson::{Document, doc},
};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug)]
pub(in crate::receipt) struct LeafSnapshot {
    pub(in crate::receipt) observed_at: OffsetDateTime,
    pub(in crate::receipt) sku: String,
    pub(in crate::receipt) product_revision: String,
    pub(in crate::receipt) allocation: LeafAllocation,
}

#[derive(Debug)]
pub(in crate::receipt) enum LeafAllocation {
    Observed(Vec<(String, InputEvidence)>),
    Unavailable(Unresolved),
}

#[derive(Debug)]
pub(in crate::receipt) enum Unresolved {
    MissingStructure,
    NotWaiting,
    ExecutionStarted,
}

impl Store {
    pub(in crate::receipt) async fn observe_leaf_allocation(
        &self,
        scope: Scope,
        order: Uuid,
        line: Uuid,
        selected: Uuid,
    ) -> Result<LeafSnapshot, Failure> {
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
                .selection_criteria(primary())
                .session(&mut *session)
                .await?
                .ok_or(Reject::NotFound)?;
            let (plan, id, warehouse) = records::plan_header(&saved, sales)?;
            self.check_execution_warehouse(warehouse)?;
            let frozen =
                shortages::decode(&saved, order, line, selected).map_err(|error| match error {
                    FrozenError::Changed => Reject::PlanIneligible,
                    FrozenError::Unsupported => Reject::NotFound,
                    FrozenError::Invalid => Reject::InvalidState,
                })?;
            let snapshot_time = session.snapshot_time().ok_or(Reject::InvalidState)?;
            let observed_at = OffsetDateTime::from_unix_timestamp(i64::from(snapshot_time.time))
                .map_err(|_| Reject::InvalidState)?;
            let execution = Execution {
                sales,
                plan: id,
                warehouse,
            };
            let allocation = self
                .read_leaf_allocation(session, scope, execution, &saved, plan, &frozen)
                .await?;
            Ok(LeafSnapshot {
                observed_at,
                sku: frozen.plan.sku,
                product_revision: frozen.plan.product_revision,
                allocation,
            })
        })
        .await
    }

    async fn read_leaf_allocation(
        &self,
        session: &mut ClientSession,
        scope: Scope,
        execution: Execution,
        saved: &Document,
        plan: &Document,
        frozen: &Frozen,
    ) -> Result<LeafAllocation, Step> {
        if frozen.paths.is_none() {
            return Ok(LeafAllocation::Unavailable(Unresolved::MissingStructure));
        }
        let sales = execution.sales;
        // Only exact keys for the validated frozen make rows, including the root.
        let mut postings = vec![posting_key(
            sales,
            execution.plan,
            &frozen.plan.sku,
            &frozen.plan.product_revision,
        )];
        postings.extend(frozen.rows.keys().filter_map(|item| {
            item.revision
                .as_deref()
                .map(|revision| posting_key(sales, execution.plan, &item.sku, revision))
        }));
        let filter = doc! {"_id": {"$in": postings}};
        for collection in [POSTINGS, CONSUMPTIONS] {
            if self
                .db
                .collection::<Document>(collection)
                .find_one(filter.clone())
                .projection(doc! {"_id": 1})
                .session(&mut *session)
                .await?
                .is_some()
            {
                return Ok(LeafAllocation::Unavailable(Unresolved::ExecutionStarted));
            }
        }

        let guard = records::waiting_guard(plan, sales, execution.plan, execution.warehouse)?;
        let reservation = self
            .db
            .collection::<Document>("reservations")
            .find_one(doc! {"_id": records::sales_key(sales)})
            .session(&mut *session)
            .await?;
        let Some(reservation) = reservation else {
            return Ok(LeafAllocation::Unavailable(Unresolved::NotWaiting));
        };
        if reservation.contains_key("productionGuard") {
            // Posting and guard are written together. Never fall back to the
            // original holds if the guard refers to evidence we cannot find.
            return Err(Reject::InvalidState.into());
        }
        if !records::is_waiting(&reservation, &guard) || reservation.get_i32("reserved") != Ok(0) {
            return Ok(LeafAllocation::Unavailable(Unresolved::NotWaiting));
        }

        let balances = self.db.collection::<Document>("balances");
        let mut leaves = Vec::new();
        for (item, net) in &frozen.rows {
            if item.revision.is_some() {
                continue;
            }
            let hold = self
                .leaf_hold(session, saved, execution, item, net.requested)
                .await?;
            let stock = read_stock(&balances, session, &execution.stock(item), hold.pool).await?;
            let held = self
                .observe_leaf_hold(session, scope, execution, item, &hold)
                .await?;
            if !stock.consistent() || held > net.requested {
                return Err(Reject::InvalidState.into());
            }
            leaves.push((
                item.sku.clone(),
                InputEvidence {
                    required: net.requested,
                    held,
                    missing: net.requested - held,
                },
            ));
        }
        Ok(LeafAllocation::Observed(leaves))
    }
}
