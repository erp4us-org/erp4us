use super::*;

#[derive(Clone, Copy)]
pub(in crate::receipt::mongo) struct Execution {
    pub(in crate::receipt::mongo) sales: SalesLine,
    pub(in crate::receipt::mongo) plan: Uuid,
    pub(in crate::receipt::mongo) warehouse: Uuid,
}

impl Execution {
    pub(in crate::receipt::mongo) fn stock(self, item: &Item) -> Document {
        stock_key(&StockKey {
            scope: self.sales.scope,
            warehouse: self.warehouse,
            item: item.clone(),
        })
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
    ) -> Result<i32, Step> {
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
            .session(session)
            .await?;
        match current {
            None => Ok(expected.original.held),
            Some(row) => {
                let (line, allocation) = records::read_line(&row)?;
                if line.binding.row != expected {
                    return Err(Reject::InvalidState.into());
                }
                // This execution path consumes only unlocated stock.
                crate::receipt::subtract(allocation.held, line.located)
                    .ok_or_else(|| Reject::InvalidState.into())
            }
        }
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
