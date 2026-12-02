//! Delivery from committed Inventory dispatch postings.

use super::{DISPATCHES, domain, *};
use erp4us_messaging::{Envelope, JetStream};
use mongodb::options::Hint;

const PENDING_INDEX: &str = "scoped_pending_dispatch_results";

#[derive(Debug, PartialEq, Eq)]
pub(in crate::receipt) enum Failure {
    Storage,
    InvalidPosting,
    NotAcknowledged,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::receipt) struct Published {
    pub(in crate::receipt::mongo) sequence: u64,
    pub(in crate::receipt::mongo) duplicate: bool,
    pub(in crate::receipt::mongo) marked: bool,
}

pub(super) fn pending_index() -> IndexModel {
    IndexModel::builder()
        .keys(doc! {
            "_id.tenantId": 1, "_id.organizationId": 1, "postedAt": 1, "messageId": 1,
        })
        .options(
            IndexOptions::builder()
                .name(PENDING_INDEX.to_owned())
                .partial_filter_expression(doc! {"outbox.pending": true})
                .build(),
        )
        .build()
}

pub(in crate::receipt::mongo) struct Pending {
    key: Document,
    pub(in crate::receipt::mongo) event: Envelope<domain::fact::StockPosted>,
    body: String,
}

impl Pending {
    fn read(allowed: Organization, row: &Document) -> Option<Self> {
        if row.get_i32("schemaVersion") != Ok(SCHEMA) {
            return None;
        }
        let domain_scope = domain::Organization {
            tenant: allowed.tenant,
            organization: allowed.organization,
        };
        let command = domain::recover_command(domain_scope, row.get_str("origin").ok()?).ok()?;
        let key = sales_key(SalesLine {
            scope: allowed,
            order: command.sales.order,
            line: command.sales.line,
        });
        if row.get_document("_id") != Ok(&key)
            || records::id(row, "messageId") != Ok(command.message_id)
            || records::id(row, "dispatchId") != Ok(command.dispatch_id)
        {
            return None;
        }
        let outbox = row.get_document("outbox").ok()?;
        if outbox.get_bool("pending") != Ok(true) {
            return None;
        }
        let stamp = domain::fact::Stamp {
            message: records::id(outbox, "messageId").ok()?,
            posting: records::id(row, "postingId").ok()?,
            at: *row.get_datetime("postedAt").ok()?,
        };
        let body = outbox.get_str("envelope").ok()?;
        let event = domain::fact::recover(&command, stamp, body).ok()?;
        Some(Self {
            key,
            event,
            body: body.into(),
        })
    }
}

impl Store {
    pub(in crate::receipt::mongo) async fn next_dispatch_result(
        &self,
        allowed: Organization,
    ) -> Result<Option<Pending>, Failure> {
        let postings = self.majority_read(DISPATCHES);
        let row = timeout(DB_LIMIT, async {
            postings.find_one(doc! {
                "_id.tenantId": allowed.tenant.to_string(), "_id.organizationId": allowed.organization.to_string(),
                "outbox.pending": true,
            })
            .sort(doc! {"postedAt": 1, "messageId": 1})
            .hint(Hint::Name(PENDING_INDEX.to_owned()))
            .max_time(DB_LIMIT)
            .await
        }).await.map_err(|_| Failure::Storage)?.map_err(|_| Failure::Storage)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let stock = row
            .get_document("stock")
            .map_err(|_| Failure::InvalidPosting)?;
        let warehouse = records::id(stock, "warehouseId").map_err(|_| Failure::InvalidPosting)?;
        self.check_execution_warehouse(warehouse)
            .map_err(|_| Failure::InvalidPosting)?;
        Pending::read(allowed, &row)
            .map(Some)
            .ok_or(Failure::InvalidPosting)
    }

    pub(in crate::receipt) async fn publish_dispatch_result(
        &self,
        allowed: Organization,
        broker: &JetStream,
    ) -> Result<Option<Published>, Failure> {
        let Some(pending) = self.next_dispatch_result(allowed).await? else {
            return Ok(None);
        };
        let ack = timeout(COMMIT_LIMIT, broker.publish(&pending.event))
            .await
            .map_err(|_| Failure::NotAcknowledged)?
            .map_err(|_| Failure::NotAcknowledged)?;
        let update =
            timeout(DB_LIMIT, async {
                self.db.collection::<Document>(DISPATCHES)
                .update_one(doc! {
                    "_id": pending.key, "outbox.pending": true,
                    "outbox.messageId": pending.event.message_id.to_string(),
                    "outbox.envelope": pending.body,
                }, doc! {"$set": {"outbox.pending": false, "outbox.publishedAt": DateTime::now()}})
                .write_concern(majority_write())
                .await
            })
            .await
            .map_err(|_| Failure::Storage)?
            .map_err(|_| Failure::Storage)?;
        Ok(Some(Published {
            sequence: ack.sequence,
            duplicate: ack.duplicate,
            marked: update.modified_count == 1,
        }))
    }
}
