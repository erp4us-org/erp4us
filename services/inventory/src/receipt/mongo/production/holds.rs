use super::*;
use erp4us_identity::Scope;

pub(in crate::receipt::mongo) struct LeafHold {
    pub(in crate::receipt::mongo) pool: i32,
    lots: Vec<LocatedLot>,
}

struct LocatedLot {
    receipt: Uuid,
    location: Uuid,
    pieces: i32,
}

impl LeafHold {
    pub(super) fn located(&self) -> i32 {
        self.lots.iter().map(|lot| lot.pieces).sum()
    }

    fn by_bin(&self) -> BTreeMap<Uuid, i32> {
        // Every lot is positive and the sum was checked against the line head.
        let mut quantities = BTreeMap::new();
        for lot in &self.lots {
            *quantities.entry(lot.location).or_default() += lot.pieces;
        }
        quantities
    }
}

#[derive(Clone, Copy)]
pub(in crate::receipt::mongo) struct Execution {
    pub(in crate::receipt::mongo) sales: SalesLine,
    pub(in crate::receipt::mongo) plan: Uuid,
    pub(in crate::receipt::mongo) warehouse: Uuid,
}

impl Execution {
    fn stock_identity(self, item: &Item) -> StockKey {
        StockKey {
            scope: self.sales.scope,
            warehouse: self.warehouse,
            item: item.clone(),
        }
    }

    pub(in crate::receipt::mongo) fn stock(self, item: &Item) -> Document {
        stock_key(&self.stock_identity(item))
    }
}

pub(in crate::receipt::mongo) fn posting_key(
    sales: SalesLine,
    plan: Uuid,
    sku: &str,
    revision: &str,
) -> Document {
    doc! {
        "tenantId": sales.scope.tenant.to_string(), "organizationId": sales.scope.organization.to_string(),
        "planId": plan.to_string(), "sku": sku, "revision": revision,
    }
}

impl Store {
    pub(in crate::receipt::mongo) async fn leaf_hold(
        &self,
        session: &mut ClientSession,
        record: &Document,
        scope: Execution,
        item: &Item,
        required: i32,
    ) -> Result<LeafHold, Step> {
        let (expected, _) = records::original(record, scope.sales, scope.plan, item)?;
        if expected.original.requested != required
            || expected.key.stock.warehouse != scope.warehouse
        {
            return Err(Reject::InvalidState.into());
        }
        let current = self
            .db
            .collection::<Document>(LINES)
            .find_one(doc! {"_id": row_key(&expected.key)})
            .session(&mut *session)
            .await?;
        let Some(row) = current else {
            return Ok(LeafHold {
                pool: expected.original.held,
                lots: Vec::new(),
            });
        };
        let (line, allocation) = records::read_line(&row)?;
        if line.binding.row != expected {
            return Err(Reject::InvalidState.into());
        }
        if row.contains_key(LOCATED_CONSUMPTION) {
            return Err(Reject::PlanIneligible.into());
        }
        let pool =
            crate::receipt::subtract(allocation.held, line.located).ok_or(Reject::InvalidState)?;
        if line.located == 0 {
            return Ok(LeafHold {
                pool,
                lots: Vec::new(),
            });
        }
        if scope.sales.scope.organization == crate::preview::AUTOMATION_WAREHOUSE.organization {
            return Err(Reject::PlanIneligible.into());
        }
        let ReceiptHistory::Complete(receipts) = self
            .receipt_history(session, &line.binding, line.sequence)
            .await?
        else {
            return Err(Reject::PlanIneligible.into());
        };
        if receipts.last().map(|saved| &saved.effect.line) != Some(&line) {
            return Err(Reject::InvalidState.into());
        }
        let lots = receipts
            .into_iter()
            .filter_map(|saved| {
                let command = saved.effect.command;
                command.bin.map(|bin| LocatedLot {
                    receipt: command.receipt_id,
                    location: bin.location_id,
                    pieces: command.pieces,
                })
            })
            .collect();
        Ok(LeafHold { pool, lots })
    }

    pub(in crate::receipt::mongo) async fn observe_leaf_hold(
        &self,
        session: &mut ClientSession,
        scope: Scope,
        execution: Execution,
        item: &Item,
        hold: &LeafHold,
    ) -> Result<i32, Step> {
        bins::observe_held(
            &self.db,
            session,
            scope,
            execution.warehouse,
            item,
            &hold.by_bin(),
        )
        .await
        .map_err(located_failure)?;
        Ok(hold.pool + hold.located())
    }

    pub(super) async fn consume_leaf_bins(
        &self,
        session: &mut ClientSession,
        scope: Scope,
        execution: Execution,
        item: &Item,
        hold: LeafHold,
        stamp: fact::Stamp,
    ) -> Result<(), Step> {
        bins::consume_held(
            &self.db,
            session,
            scope,
            execution.warehouse,
            item,
            &hold.by_bin(),
        )
        .await
        .map_err(located_failure)?;
        let row = row_key(&PlanRowKey {
            sales: execution.sales,
            plan: execution.plan,
            stock: execution.stock_identity(item),
        });
        guard(
            &self.db.collection::<Document>(LINES),
            doc! {"_id": row, LOCATED_CONSUMPTION: {"$exists": false}},
            doc! {LOCATED_CONSUMPTION: stamp.posting.to_string()},
            session,
        )
        .await?;
        let ledger = self.db.collection::<Document>(LEDGER);
        let stock = execution.stock(item);
        // The receipt key can fund only one located production debit. The
        // immutable debit is also the consumption claim for that exact lot.
        for lot in hold.lots {
            ledger.insert_one(doc! {
                "_id": {"stock": &stock, "kind": "production-posting", "receiptId": lot.receipt.to_string()},
                "schemaVersion": SCHEMA, "postingId": stamp.posting.to_string(),
                "planId": execution.plan.to_string(), "sourceLocationId": lot.location.to_string(),
                "quantity": -lot.pieces, "createdAt": stamp.at, "actor": scope.actor.to_string(),
            }).session(&mut *session).await?;
        }
        Ok(())
    }

    pub(in crate::receipt::mongo) async fn child_hold(
        &self,
        session: &mut ClientSession,
        scope: Execution,
        child: &Item,
        parent: &Item,
        required: i32,
    ) -> Result<Option<Document>, Step> {
        let (Some(child_revision), Some(parent_revision)) = (&child.revision, &parent.revision)
        else {
            return Err(Reject::InvalidState.into());
        };
        let key = posting_key(scope.sales, scope.plan, &child.sku, child_revision);
        let Some(posting) = self
            .db
            .collection::<Document>(POSTINGS)
            .find_one(doc! {"_id": &key})
            .session(&mut *session)
            .await?
        else {
            return Ok(None);
        };
        let hold = doc! {"sku": &parent.sku, "revision": parent_revision, "pieces": required};
        if posting.get_i32("schemaVersion") != Ok(SCHEMA)
            || posting.get_document("_id") != Ok(&key)
            || posting.get_document("reservationKey") != Ok(&sales_key(scope.sales))
            || records::id(&posting, "warehouseId")? != scope.warehouse
            || posting.get_document("parentHold") != Ok(&hold)
        {
            return Err(Reject::InvalidState.into());
        }
        if self
            .db
            .collection::<Document>(CONSUMPTIONS)
            .find_one(doc! {"_id": &key})
            .session(&mut *session)
            .await?
            .is_some()
        {
            return Err(Reject::PlanIneligible.into());
        }
        // The separate unique child claim will commit with the parent. The
        // child posting/result stay immutable and replayable after consumption.
        Ok(Some(doc! {"_id": key, "schemaVersion": SCHEMA,
        "childPostingId": records::id(&posting, "postingId")?.to_string(), "pieces": required}))
    }
}

fn located_failure(error: MongoError) -> Step {
    match bins::denial(&error) {
        Some(_) => Reject::InvalidState.into(),
        None => error.into(),
    }
}
