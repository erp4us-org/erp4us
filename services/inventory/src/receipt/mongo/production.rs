//! Scoped production against the exact frozen plan.

use super::receive::PostingAccess;
use super::*;
use crate::{
    netting::{Item, readiness::Destination},
    production_wire::{
        CompletionRecorded, owner_context,
        posting::{self, Stock, fact},
    },
};
use erp4us_messaging::{Envelope, HeaderMap};
use std::collections::BTreeMap;

pub(super) const POSTINGS: &str = "production_stock_postings";
pub(super) const CONSUMPTIONS: &str = "production_hold_consumptions";

mod holds;
pub(super) use holds::{Execution, posting_key};

#[derive(Debug, PartialEq)]
pub(super) enum ResultOfPosting {
    Created(Document),
    Replay(Document),
}

impl Store {
    /// The subscription must already be bound to the reviewed publisher
    /// subject by the broker. This validates each delivery's wire contract
    /// against the selected Inventory scope before any lookup or write.
    pub(super) async fn post_production_delivery(
        &self,
        allowed: Organization,
        subject: &str,
        headers: &HeaderMap,
        body: &[u8],
        posting_access: PostingAccess,
    ) -> Result<ResultOfPosting, Failure> {
        let completion = crate::production_wire::decode(
            allowed.tenant,
            allowed.organization,
            subject,
            headers,
            body,
        )
        .ok_or(Failure::Rejected(Reject::InvalidSource))?;
        self.post_production(completion, posting_access).await
    }

    pub(in crate::receipt) async fn initialize_production_proof(&self) -> Result<(), Failure> {
        let records = self.db.collection::<Document>(POSTINGS);
        let indexes = ["messageId", "completionId", "runId"]
            .into_iter()
            .map(|id| {
                let mut keys = doc! {"_id.tenantId": 1, "_id.organizationId": 1};
                keys.insert(id, 1);
                IndexModel::builder()
                    .keys(keys)
                    .options(IndexOptions::builder().unique(true).build())
                    .build()
            });
        records
            .create_indexes(indexes)
            .write_concern(majority_write())
            .await
            .map_err(|_| Failure::Unavailable)?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn post_production_proof(
        &self,
        completion: Envelope<CompletionRecorded>,
    ) -> Result<ResultOfPosting, Failure> {
        self.post_production(completion, PostingAccess::NewOrReplay)
            .await
    }

    async fn post_production(
        &self,
        completion: Envelope<CompletionRecorded>,
        posting_access: PostingAccess,
    ) -> Result<ResultOfPosting, Failure> {
        // The caller must verify the reviewed publisher principal and transport.
        let store = self.clone();
        let deadline = Instant::now() + DB_LIMIT;
        bounded_post(&self.posting_slots, deadline, async move {
            let mut session = store.session().await?;
            for attempt in 0..MAX_ATTEMPTS {
                if Instant::now() >= deadline {
                    break;
                }
                begin_snapshot(&mut session).await?;
                match store
                    .apply_production(&mut session, &completion, posting_access)
                    .await
                {
                    Ok(result) => {
                        if confirm_commit(&mut session).await? {
                            return Ok(result);
                        }
                    }
                    Err(step) => {
                        session
                            .abort_transaction()
                            .await
                            .map_err(|_| Failure::Unavailable)?;
                        match step {
                            Step::Rejected(reject) => return Err(Failure::Rejected(reject)),
                            Step::Database(error) if retry_stock_transaction(&error) => {}
                            Step::Database(_) => return Err(Failure::Unavailable),
                        }
                    }
                }
                retry_pause(attempt).await;
            }
            Err(Failure::Unavailable)
        })
        .await
    }

    async fn apply_production(
        &self,
        session: &mut ClientSession,
        event: &Envelope<CompletionRecorded>,
        posting_access: PostingAccess,
    ) -> Result<ResultOfPosting, Step> {
        event.validate().map_err(|_| Reject::InvalidSource)?;
        let scope = owner_context(event).ok_or(Reject::InvalidSource)?;
        let fact = &event.payload;
        let sales = SalesLine {
            scope: Organization {
                tenant: scope.tenant,
                organization: scope.organization,
            },
            order: fact.order_id,
            line: fact.line_id,
        };
        let key = posting_key(sales, fact.plan_id, &fact.sku, &fact.revision);
        let original = serde_json::to_string(event).map_err(|_| Reject::InvalidSource)?;
        if original.len() > crate::production_wire::MAX_BODY_BYTES {
            return Err(Reject::InvalidSource.into());
        }
        let postings = self.db.collection::<Document>(POSTINGS);
        if let Some(saved) = postings
            .find_one(doc! {
                "_id.tenantId": scope.tenant.to_string(), "_id.organizationId": scope.organization.to_string(),
                "$or": [
                    {"_id": &key}, {"messageId": event.message_id.to_string()},
                    {"completionId": fact.completion_id.to_string()}, {"runId": fact.run_id.to_string()},
                ],
            })
            .session(&mut *session)
            .await?
        {
            if saved.get_i32("schemaVersion") != Ok(SCHEMA)
                || saved.get_document("_id") != Ok(&key)
                || saved.get_str("origin") != Ok(original.as_str())
                || saved.get_str("messageId") != Ok(event.message_id.to_string().as_str())
                || saved.get_str("completionId") != Ok(fact.completion_id.to_string().as_str())
                || saved.get_str("runId") != Ok(fact.run_id.to_string().as_str())
            {
                return Err(Reject::IntentChanged.into());
            }
            self.check_execution_warehouse(records::id(&saved, "warehouseId")?)?;
            return Ok(ResultOfPosting::Replay(saved));
        }
        if posting_access == PostingAccess::ReplayOnly {
            return Err(Reject::NotFound.into());
        }

        let record = self
            .db
            .collection::<Document>("material_plans")
            .find_one(doc! {"_id": sales_key(sales)})
            .session(&mut *session)
            .await?
            .ok_or(Reject::NotFound)?;
        let run = posting::bind(event, &record).map_err(|_| Reject::InvalidSource)?;
        let (plan, plan_id, warehouse) = records::plan_header(&record, sales)?;
        self.check_execution_warehouse(warehouse)?;
        let mut waiting = records::waiting_guard(plan, sales, plan_id, warehouse)?;
        waiting.insert("reserved", 0);
        let reservations = self.db.collection::<Document>("reservations");
        if !reservations
            .find_one(waiting.clone())
            .session(&mut *session)
            .await?
            .is_some_and(|row| {
                records::is_waiting(&row, &waiting) && row.get_i32("reserved") == Ok(0)
            })
        {
            return Err(Reject::PlanIneligible.into());
        }

        let balances = self.db.collection::<Document>("balances");
        let execution = Execution {
            sales,
            plan: plan_id,
            warehouse,
        };
        let mut current = BTreeMap::new();
        let mut stock_keys = BTreeMap::new();
        let mut child_claims = Vec::new();
        let mut located = BTreeMap::new();
        let mut leaf_bins = BTreeMap::new();
        for (item, &required) in &run.inputs {
            let hold = match &item.revision {
                None => {
                    let hold = self
                        .leaf_hold(session, &record, execution, item, required)
                        .await?;
                    let pool = hold.pool;
                    let pieces = hold.located();
                    if pieces > 0 {
                        located.insert(item.clone(), pieces);
                        leaf_bins.insert(item, hold);
                    }
                    pool
                }
                Some(_) => {
                    // The synthetic proof makes all ten pieces of each child.
                    // Combining original and new assembly holds is out of scope.
                    if run.original_holds.get(item) != Some(&0) {
                        return Err(Reject::PlanIneligible.into());
                    }
                    let claim = self
                        .child_hold(session, execution, item, &run.output, required)
                        .await?
                        .ok_or(Reject::PlanIneligible)?;
                    child_claims.push(claim);
                    required
                }
            };
            let key = execution.stock(item);
            current.insert(
                item.clone(),
                read_stock(&balances, session, &key, hold).await?,
            );
            stock_keys.insert(item.clone(), key);
        }
        let output_key = execution.stock(&run.output);
        // This first proof does not make a partially stocked child. A later
        // slice can bind both the original child hold and produced remainder.
        current.insert(
            run.output.clone(),
            read_stock(&balances, session, &output_key, 0).await?,
        );
        stock_keys.insert(run.output.clone(), output_key);
        let posting = run
            .effect(&current, &located)
            .map_err(|error| match error {
                posting::Reject::MissingHold => Reject::PlanIneligible,
                _ => Reject::InvalidState,
            })?;
        let stamp = fact::Stamp {
            at: DateTime::now(),
            posting: Uuid::new_v4(),
            message: Uuid::new_v4(),
        };
        let envelope = fact::encode(&posting, stamp).map_err(|_| Reject::InvalidState)?;
        let produced = posting
            .balances
            .get(&run.output)
            .ok_or(Reject::InvalidState)?;
        let mut saved = doc! {
            "_id": &key, "schemaVersion": SCHEMA, "reservationKey": sales_key(sales),
            "warehouseId": run.warehouse.to_string(), "origin": original,
            "messageId": event.message_id.to_string(), "completionId": fact.completion_id.to_string(), "runId": fact.run_id.to_string(),
            "postingId": stamp.posting.to_string(), "postedAt": stamp.at,
            "outbox": {"pending": true, "messageId": stamp.message.to_string(), "envelope": envelope},
        };
        let mut reservation_change = doc! {"productionGuard": stamp.posting.to_string()};
        match &run.destination {
            Destination::ParentRun { item: parent, .. } => {
                saved.insert("parentHold", doc! {"sku": &parent.sku, "revision": &parent.revision, "pieces": produced.held});
            }
            Destination::SalesLine => {
                if waiting.get_i32("outstanding") != Ok(produced.held)
                    || waiting.get_document("stock") != Ok(&execution.stock(&run.output))
                {
                    return Err(Reject::InvalidState.into());
                }
                reservation_change.insert("reserved", produced.held);
                reservation_change.insert("outstanding", 0);
                saved.insert("salesHold", doc! {"pieces": produced.held});
            }
        }
        for (item, hold) in leaf_bins {
            self.consume_leaf_bins(session, scope, execution, item, hold, stamp)
                .await?;
        }
        // Real writes on the reservation and every touched physical balance
        // serialize with the receiving boundary and any competing stock write.
        guard(&reservations, waiting, reservation_change, session).await?;
        let consumed = self.db.collection::<Document>(CONSUMPTIONS);
        for mut claim in child_claims {
            claim.insert("consumerKey", key.clone());
            claim.insert("consumerPostingId", stamp.posting.to_string());
            consumed.insert_one(claim).session(&mut *session).await?;
        }
        let ledger = self.db.collection::<Document>(LEDGER);
        for (item, after) in &posting.balances {
            let before = current.get(item).ok_or(Reject::InvalidState)?;
            let stock = stock_keys.get(item).ok_or(Reject::InvalidState)?;
            let quantity = after
                .on_hand
                .checked_sub(before.on_hand)
                .ok_or(Reject::InvalidState)?;
            self.guard_legacy_stock(session, stock).await?;
            if quantity == 0 {
                continue; // This input is fully funded by its located lots.
            }
            guard(&balances,
                doc! {"_id": stock, "schemaVersion": SCHEMA, "available": before.available, "onHand": before.on_hand},
                doc! {"onHand": after.on_hand}, session,
            ).await?;
            ledger.insert_one(doc! {
                "_id": {"stock": stock, "kind": "production-posting", "planId": plan_id.to_string(),
                    "sku": &run.output.sku, "revision": &run.output.revision},
                "schemaVersion": SCHEMA, "postingId": stamp.posting.to_string(),
                "quantity": quantity, "createdAt": stamp.at, "actor": scope.actor.to_string(),
            }).session(&mut *session).await?;
        }
        postings.insert_one(saved.clone()).session(session).await?;
        Ok(ResultOfPosting::Created(saved))
    }
}

pub(super) async fn read_stock(
    balances: &Collection<Document>,
    session: &mut ClientSession,
    key: &Document,
    held: i32,
) -> Result<Stock, Step> {
    let row = balances
        .find_one(doc! {"_id": key})
        .session(session)
        .await?
        .ok_or(Reject::InvalidState)?;
    if row.get_document("_id") != Ok(key) || row.get_i32("schemaVersion") != Ok(SCHEMA) {
        return Err(Reject::InvalidState.into());
    }
    Ok(Stock {
        available: row.get_i32("available").map_err(|_| Reject::InvalidState)?,
        on_hand: row.get_i32("onHand").map_err(|_| Reject::InvalidState)?,
        held,
    })
}
