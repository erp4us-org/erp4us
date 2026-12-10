//! Isolated ship-complete transaction for a freshly produced NovaMotion line.
//! Reuses the receiving transaction guards.

use super::{
    production::{self, POSTINGS, posting_key},
    receive::PostingAccess,
    *,
};
use crate::{
    dispatch as domain,
    preview::{AUTOMATION_PRODUCT, AUTOMATION_REVISION, AUTOMATION_WAREHOUSE, Warehouse},
};
use erp4us_messaging::HeaderMap;

pub(super) const DISPATCHES: &str = "dispatch_stock_postings";

pub(super) mod outbox;

#[derive(Debug, PartialEq)]
pub(super) enum Outcome {
    Posted(Document),
    Replay(Document),
}

impl Store {
    pub(in crate::receipt) async fn initialize_dispatch_proof(&self) -> Result<(), Failure> {
        let dispatches = self.db.collection::<Document>(DISPATCHES);
        let indexes = ["messageId", "dispatchId"].into_iter().map(|field| {
            let mut key = doc! {"_id.tenantId": 1, "_id.organizationId": 1};
            key.insert(field, 1);
            IndexModel::builder()
                .keys(key)
                .options(IndexOptions::builder().unique(true).build())
                .build()
        });
        dispatches
            .create_indexes(indexes.chain([outbox::pending_index()]))
            .write_concern(majority_write())
            .await
            .map_err(|_| Failure::Unavailable)?;
        self.db
            .collection::<Document>("reservations")
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"stock": 1, "reserved": 1})
                    .build(),
            )
            .write_concern(majority_write())
            .await
            .map_err(|_| Failure::Unavailable)?;
        Ok(())
    }

    pub(super) async fn post_dispatch_delivery(
        &self,
        allowed: domain::Organization,
        subject: &str,
        headers: &HeaderMap,
        body: &[u8],
        posting_access: PostingAccess,
    ) -> Result<Outcome, Failure> {
        let command = domain::decode(allowed, subject, headers, body)
            .map_err(|_| Failure::Rejected(Reject::InvalidSource))?;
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
                    .apply_dispatch(&mut session, &command, posting_access)
                    .await
                {
                    Ok(outcome) => {
                        if confirm_commit(&mut session).await? {
                            return Ok(outcome);
                        }
                    }
                    Err(step) => {
                        session
                            .abort_transaction()
                            .await
                            .map_err(|_| Failure::Unavailable)?;
                        match step {
                            Step::Rejected(reason) => return Err(Failure::Rejected(reason)),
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

    async fn apply_dispatch(
        &self,
        session: &mut ClientSession,
        command: &domain::Command,
        posting_access: PostingAccess,
    ) -> Result<Outcome, Step> {
        let source = command.sales;
        let sales = SalesLine {
            scope: Organization {
                tenant: source.scope.tenant,
                organization: source.scope.organization,
            },
            order: source.order,
            line: source.line,
        };
        let line = sales_key(sales);
        let message = command.message_id.to_string();
        let dispatch = command.dispatch_id.to_string();
        let records = self.db.collection::<Document>(DISPATCHES);
        if let Some(saved) = records
            .find_one(doc! {
                "_id.tenantId": sales.scope.tenant.to_string(),
                "_id.organizationId": sales.scope.organization.to_string(),
                "$or": [{"_id": &line}, {"messageId": &message}, {"dispatchId": &dispatch}],
            })
            .session(&mut *session)
            .await?
        {
            let original: serde_json::Value =
                serde_json::from_str(saved.get_str("origin").map_err(|_| Reject::InvalidState)?)
                    .map_err(|_| Reject::InvalidState)?;
            if saved.get_document("_id") != Ok(&line)
                || saved.get_str("messageId") != Ok(&message)
                || saved.get_str("dispatchId") != Ok(&dispatch)
                || original != command.origin
            {
                return Err(Reject::IntentChanged.into());
            }
            if saved.get_i32("schemaVersion") != Ok(SCHEMA) || saved.get_document("outbox").is_err()
            {
                return Err(Reject::InvalidState.into());
            }
            self.check_execution_warehouse(records::id(
                saved
                    .get_document("stock")
                    .map_err(|_| Reject::InvalidState)?,
                "warehouseId",
            )?)?;
            return Ok(Outcome::Replay(saved));
        }
        if posting_access == PostingAccess::ReplayOnly {
            return Err(Reject::NotFound.into());
        }

        let reservations = self.db.collection::<Document>("reservations");
        let reservation = reservations
            .find_one(doc! {"_id": &line})
            .session(&mut *session)
            .await?
            .ok_or(Reject::NotFound)?;
        let plan = records::id(&reservation, "materialPlanId")?;
        let production_id = records::id(&reservation, "productionGuard")?;
        let stock = reservation
            .get_document("stock")
            .map_err(|_| Reject::InvalidState)?;
        let warehouse = records::id(stock, "warehouseId")?;
        self.check_execution_warehouse(warehouse)?;
        let warehouse = Warehouse {
            tenant: sales.scope.tenant,
            organization: sales.scope.organization,
            id: warehouse,
        };
        // Keep both isolated fixtures pinned to their own produced line.
        let (sku, revision, pieces) = if warehouse == AUTOMATION_WAREHOUSE {
            (AUTOMATION_PRODUCT, AUTOMATION_REVISION, 3)
        } else {
            ("NM-1000", "A", 10)
        };
        if command.item.sku != sku
            || command.item.revision.as_deref() != Some(revision)
            || command.pieces != pieces
        {
            return Err(Reject::PlanIneligible.into());
        }
        if *stock != warehouse.stock_key(&command.item.sku, command.item.revision.as_deref()) {
            return Err(Reject::InvalidState.into());
        }
        let production_key = posting_key(sales, plan, sku, revision);
        if !self
            .db
            .collection::<Document>(POSTINGS)
            .find_one(doc! {"_id": &production_key})
            .session(&mut *session)
            .await?
            .is_some_and(|row| {
                row.get_document("_id") == Ok(&production_key)
                    && row.get_i32("schemaVersion") == Ok(SCHEMA)
                    && row.get_document("reservationKey") == Ok(&line)
                    && records::id(&row, "warehouseId") == Ok(warehouse.id)
                    && records::id(&row, "postingId") == Ok(production_id)
                    && records::id(&row, "runId").is_ok()
                    && row
                        .get_document("salesHold")
                        .ok()
                        .and_then(|hold| hold.get_i32("pieces").ok())
                        == Some(command.pieces)
            })
        {
            return Err(Reject::InvalidState.into());
        }
        if reservations
            .find_one(doc! {"stock": stock, "_id": {"$ne": &line}, "reserved": {"$ne": 0}})
            .session(&mut *session)
            .await?
            .is_some()
        {
            return Err(Reject::PlanIneligible.into());
        }
        let requested = reservation
            .get_i32("requested")
            .map_err(|_| Reject::InvalidState)?;
        let held = reservation
            .get_i32("reserved")
            .map_err(|_| Reject::InvalidState)?;
        let outstanding = reservation
            .get_i32("outstanding")
            .map_err(|_| Reject::InvalidState)?;
        let evidence = domain::Reservation {
            sales: source,
            confirmation: records::id(&reservation, "sourceEventId")?,
            stock: domain::StockKey {
                scope: source.scope,
                warehouse: warehouse.id,
                item: command.item.clone(),
            },
            active: reservation.get_document("_id") == Ok(&line)
                && reservation.get_i32("schemaVersion") == Ok(SCHEMA)
                && !reservation.contains_key("cancellation")
                && !reservation.contains_key("dispatchPostingId"),
            requested,
            held,
            outstanding,
        };
        let balances = self.db.collection::<Document>("balances");
        self.guard_legacy_stock(session, stock).await?;
        let current = production::read_stock(&balances, session, stock, held).await?;
        // A known fresh warehouse and fully pegged root have no additional
        // stock partition in this proof. Refuse data outside that boundary.
        if current.available != 0 || current.on_hand != held {
            return Err(Reject::InvalidState.into());
        }
        let balance = domain::Balance {
            stock: evidence.stock.clone(),
            quantities: Some(domain::Quantities {
                on_hand: current.on_hand,
                available: current.available,
                other_holds: 0,
            }),
        };
        let posting = command
            .decide(&evidence, &balance)
            .map_err(|_| Reject::PlanIneligible)?;
        let stamp = domain::fact::Stamp {
            message: Uuid::new_v4(),
            posting: Uuid::new_v4(),
            at: DateTime::now(),
        };
        let envelope = domain::fact::encode(&posting, stamp).map_err(|_| Reject::InvalidState)?;
        let origin = serde_json::to_string(&command.origin).map_err(|_| Reject::InvalidSource)?;
        let saved = doc! {
            "_id": &line, "schemaVersion": SCHEMA, "messageId": &message, "dispatchId": &dispatch,
            "origin": origin, "stock": stock, "postingId": stamp.posting.to_string(), "postedAt": stamp.at,
            "outbox": {"pending": true, "messageId": stamp.message.to_string(), "envelope": envelope},
        };
        guard(&reservations, doc! {
            "_id": &line, "schemaVersion": SCHEMA, "sourceEventId": command.confirmation.to_string(),
            "stock": stock, "materialPlanId": plan.to_string(), "productionGuard": production_id.to_string(),
            "requested": requested, "reserved": held, "outstanding": outstanding,
            "cancellation": {"$exists": false}, "dispatchPostingId": {"$exists": false},
        }, doc! {"reserved": posting.held_after, "dispatchPostingId": stamp.posting.to_string()}, session).await?;
        guard(&balances, doc! {
            "_id": stock, "schemaVersion": SCHEMA, "available": current.available, "onHand": current.on_hand,
        }, doc! {"onHand": posting.balance_after.on_hand}, session).await?;
        self.db.collection::<Document>(LEDGER).insert_one(doc! {
            "_id": {"stock": stock, "kind": "dispatch-posting", "dispatchId": &dispatch},
            "schemaVersion": SCHEMA, "postingId": stamp.posting.to_string(), "quantity": posting.ledger_delta,
            "createdAt": stamp.at, "actor": command.actor.id.to_string(),
        }).session(&mut *session).await?;
        records.insert_one(saved.clone()).session(session).await?;
        Ok(Outcome::Posted(saved))
    }
}
