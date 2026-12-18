use super::{Sequence, Store, after_timestamp, duplicate_key, order_filter, scoped};
mod outbox;
use crate::domain::{
    Status,
    invoice::{Billing, Invoice, Issue},
    payment::{Item, Payment, RecordPayment},
};
use erp4us_identity::Scope;
use erp4us_values::{Currency, Money};
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{Document, doc},
    error::Error,
    options::{CollectionOptions, IndexOptions, ReadConcern, ReturnDocument, WriteConcern},
};
use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
pub(crate) struct SavedInvoice {
    tenant_id: String,
    organization_id: String,
    input: Issue,
    pub invoice: Invoice,
    // The immutable invoice doubles as the durable source of the issuance event.
    #[serde(with = "uuid::serde::hyphenated")]
    message_id: Uuid,
    pending: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub payments: Vec<SavedPayment>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SavedPayment {
    pub entry: Payment,
    #[serde(with = "uuid::serde::hyphenated")]
    message_id: Uuid,
    pending: bool,
}

pub(crate) enum PaymentResult {
    Saved(Payment),
    Missing,
    Conflict,
}

pub(crate) enum ResultOfIssue {
    Created(Box<Invoice>),
    Replay(Box<Invoice>),
    Conflict,
    Invalid,
    Missing,
}

impl SavedInvoice {
    pub fn item(&self, today: Date) -> Item {
        let remaining = self
            .payments
            .last()
            .map_or(self.invoice.total, |p| p.entry.remaining);
        self.invoice.item(remaining, today)
    }

    fn replay_payment(self, scope: Scope, input: &RecordPayment) -> PaymentResult {
        self.payments
            .into_iter()
            .find(|p| p.entry.recorded_by == scope.actor && p.entry.payment == *input)
            .map_or(PaymentResult::Conflict, |p| PaymentResult::Saved(p.entry))
    }

    pub fn replay(self, scope: Scope, order: Uuid, input: &Issue) -> ResultOfIssue {
        if self.invoice.issued_by == scope.actor
            && self.invoice.order_id == order
            && self.input == *input
        {
            ResultOfIssue::Replay(Box::new(self.invoice))
        } else {
            ResultOfIssue::Conflict
        }
    }
}

pub(super) async fn indexes(db: &Database) -> Result<(), Error> {
    db.collection::<SavedInvoice>("invoices")
        .create_index(
            IndexModel::builder()
                .keys(doc! {"tenant_id":1,"organization_id":1,"invoice.issued_at":1})
                .build(),
        )
        .await?;
    db.collection::<SavedInvoice>("invoices")
        .create_indexes(
            ["pending", "payments.pending"]
                .map(|field| IndexModel::builder().keys(doc! {(field):1}).build()),
        )
        .await?;
    let indexes = [
        "invoice.id",
        "invoice.invoice_number",
        "invoice.delivery_notes.shipment_id",
    ]
    .map(|field| {
        let mut keys = doc! {"tenant_id": 1, "organization_id": 1};
        keys.insert(field, 1);
        IndexModel::builder()
            .keys(keys)
            .options(IndexOptions::builder().unique(true).build())
            .build()
    });
    db.collection::<SavedInvoice>("invoices")
        .create_indexes(indexes)
        .await?;
    db.collection::<SavedInvoice>("invoices")
        .create_index(
            IndexModel::builder()
                .keys(
                    doc! {"tenant_id":1,"organization_id":1,"payments.entry.payment.command_id":1},
                )
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(
                            doc! {"payments.entry.payment.command_id":{"$exists":true}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

fn filter(scope: Scope, id: Uuid) -> Document {
    let mut filter = scoped(scope);
    filter.insert("invoice.id", id.to_string());
    filter
}

fn balances(scope: Scope, today: Date, unpaid: bool, overdue: bool) -> Document {
    let mut query = scoped(scope);
    if unpaid || overdue {
        query.insert("invoice.total.amount", doc! {"$ne":"0.00"});
        query.insert("payments.entry.remaining.amount", doc! {"$ne":"0.00"});
    }
    if overdue {
        query.insert("invoice.due_date", doc! {"$lt":today.to_string()});
    }
    query
}

impl Store {
    fn invoices(&self) -> Collection<SavedInvoice> {
        self.db.collection_with_options(
            "invoices",
            CollectionOptions::builder()
                .read_concern(ReadConcern::majority())
                .write_concern(WriteConcern::majority())
                .build(),
        )
    }

    pub(crate) async fn invoice(
        &self,
        scope: Scope,
        id: Uuid,
    ) -> Result<Option<SavedInvoice>, Error> {
        self.invoices().find_one(filter(scope, id)).await
    }

    pub(crate) async fn invoice_by_number(
        &self,
        scope: Scope,
        number: &str,
    ) -> Result<Option<Invoice>, Error> {
        let mut query = scoped(scope);
        query.insert("invoice.invoice_number", number);
        Ok(self
            .invoices()
            .find_one(query)
            .await?
            .map(|saved| saved.invoice))
    }

    pub(crate) async fn items(
        &self,
        scope: Scope,
        after: Option<Uuid>,
        limit: usize,
        today: Date,
        unpaid: bool,
        overdue: bool,
    ) -> Result<(Vec<Item>, Option<Uuid>), Error> {
        let mut query = balances(scope, today, unpaid, overdue);
        if let Some(after) = after {
            query.insert("invoice.id", doc! {"$gt":after.to_string()});
        }
        let mut cursor = self
            .invoices()
            .find(query)
            .sort(doc! {"invoice.id":1})
            .limit((limit + 1) as i64)
            .await?;
        let mut items: Vec<Item> = Vec::new();
        while cursor.advance().await? {
            if items.len() == limit {
                let next = items.last().map(|item| item.invoice_id);
                return Ok((items, next));
            }
            items.push(cursor.deserialize_current()?.item(today));
        }
        Ok((items, None))
    }

    pub(crate) async fn outstanding(
        &self,
        scope: Scope,
        today: Date,
        overdue: bool,
    ) -> Result<(Vec<Item>, u64), Error> {
        let query = balances(scope, today, true, overdue);
        let invoices = self.invoices();
        let mut cursor = invoices
            .find(query.clone())
            .sort(doc! {"invoice.due_date":1,"invoice.id":1})
            .limit(50)
            .await?;
        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(cursor.deserialize_current()?.item(today));
        }
        let count = if items.len() == 50 {
            invoices.count_documents(query).await?
        } else {
            items.len() as u64
        };
        Ok((items, count))
    }

    pub(crate) async fn monthly_revenue(&self, scope: Scope, today: Date) -> Result<Money, Error> {
        #[derive(Deserialize)]
        struct Amount {
            invoice: Net,
        }
        #[derive(Deserialize)]
        struct Net {
            net: Money,
        }
        let first = today.replace_day(1).map_err(Error::custom)?;
        let mut query = scoped(scope);
        query.insert(
            "invoice.issued_at",
            doc! {"$gte":first.to_string(),"$lt":format!("{today}~")},
        );
        let mut cursor = self
            .invoices()
            .clone_with_type::<Amount>()
            .find(query)
            .projection(doc! {"invoice.net":1,"_id":0})
            .await?;
        // Sales currently issues in EUR only. Mixed currencies must never be added.
        let mut total = Money::zero(Currency::EUR).map_err(Error::custom)?;
        while cursor.advance().await? {
            total = total
                .checked_add(&cursor.deserialize_current()?.invoice.net)
                .map_err(Error::custom)?;
        }
        Ok(total)
    }

    pub(crate) async fn record_payment(
        &self,
        scope: Scope,
        id: Uuid,
        input: RecordPayment,
    ) -> Result<PaymentResult, Error> {
        let Some(saved) = self.invoice(scope, id).await? else {
            return Ok(PaymentResult::Missing);
        };
        if saved
            .payments
            .iter()
            .any(|p| p.entry.payment.command_id == input.command_id)
        {
            return Ok(saved.replay_payment(scope, &input));
        }
        let now = OffsetDateTime::now_utc();
        let Some(remaining) = input.apply(saved.item(now.date()).remaining) else {
            return Ok(PaymentResult::Conflict);
        };
        let payment = SavedPayment {
            entry: Payment {
                payment: input,
                recorded_by: scope.actor,
                recorded_at: after_timestamp(now)?,
                remaining,
            },
            message_id: Uuid::new_v4(),
            pending: true,
        };
        // Only append to the exact ledger prefix we priced. A concurrent append requires a
        // fresh balance check, while a repeated command returns its original receipt.
        let mut guard = filter(scope, id);
        guard.insert(
            format!("payments.{}", saved.payments.len()),
            doc! {"$exists":false},
        );
        let update = doc! {"$push":{"payments":mongodb::bson::to_document(&payment).map_err(Error::custom)?}};
        match self.invoices().update_one(guard, update).await {
            Ok(result) if result.modified_count == 1 => Ok(PaymentResult::Saved(payment.entry)),
            Err(error) if !duplicate_key(&error) => Err(error),
            _ => Ok(self
                .invoice(scope, id)
                .await?
                .map_or(PaymentResult::Conflict, |saved| {
                    saved.replay_payment(scope, &payment.entry.payment)
                })),
        }
    }

    pub(crate) async fn issue(
        &self,
        scope: Scope,
        order: Uuid,
        input: &Issue,
        profile: Option<u32>,
    ) -> Result<ResultOfIssue, Error> {
        let numbers = self.db.collection::<Sequence>("invoice_sequences");
        numbers
            .update_one(
                doc! {"_id": scoped(scope)},
                doc! {"$setOnInsert":{"last":0_i64}},
            )
            .upsert(true)
            .await?;
        let result = self
            .db
            .client()
            .start_session()
            .await?
            .start_transaction()
            .read_concern(ReadConcern::snapshot())
            .write_concern(WriteConcern::majority())
            .and_run((self, input, &numbers), |session, context| {
                let (store, input, numbers) = *context;
                Box::pin(store.issue_once(session, scope, order, input, profile, numbers))
            })
            .await;
        match result {
            Err(error) if duplicate_key(&error) => Ok(self
                .invoice(scope, input.command_id)
                .await?
                .map_or(ResultOfIssue::Conflict, |old| {
                    old.replay(scope, order, input)
                })),
            other => other,
        }
    }

    async fn issue_once(
        &self,
        session: &mut ClientSession,
        scope: Scope,
        id: Uuid,
        input: &Issue,
        profile: Option<u32>,
        numbers: &Collection<Sequence>,
    ) -> Result<ResultOfIssue, Error> {
        let invoices = self.invoices();
        if let Some(old) = invoices
            .find_one(filter(scope, input.command_id))
            .session(&mut *session)
            .await?
        {
            return Ok(old.replay(scope, id, input));
        }
        let key = order_filter(scope, id);
        let Some(order) = self
            .orders
            .find_one(key.clone())
            .session(&mut *session)
            .await?
        else {
            return Ok(ResultOfIssue::Missing);
        };
        let draft = order.current();
        let Some(order_number) = order.document_number() else {
            return Ok(ResultOfIssue::Conflict);
        };
        let notes: Vec<_> = input.shipment_ids.iter().map(Uuid::to_string).collect();
        if draft.status() != Status::Confirmed
            || draft.revision() != input.expected_revision
            || notes.iter().any(|id| order.billed_shipments.contains(id))
        {
            return Ok(ResultOfIssue::Conflict);
        }
        let now = OffsetDateTime::now_utc();
        let billing = Billing {
            order_id: id,
            order_number,
            offer: draft.offer(),
            shipments: &order.shipments,
            billed: &order.billed_shipments,
        };
        let Some(mut invoice) = billing.issue(
            input,
            now.date(),
            scope.actor,
            after_timestamp(now)?,
            profile,
        ) else {
            return Ok(ResultOfIssue::Invalid);
        };
        // Concurrent issues and reductions contend on the same order. A transaction retry
        // re-reads both the billed set and the current order before allocating a number.
        self.orders
            .update_one(key, doc! {"$push":{"billed_shipments":{"$each":notes}}})
            .session(&mut *session)
            .await?;
        let number = numbers
            .find_one_and_update(
                doc! {"_id": scoped(scope), "last":{"$gte":0_i64,"$lt":i64::MAX}},
                doc! {"$inc":{"last":1_i64}},
            )
            .return_document(ReturnDocument::After)
            .session(&mut *session)
            .await?
            .ok_or_else(|| Error::custom("Invoice sequence unavailable"))?;
        invoice.invoice_number = format!("INV-{:08}", number.last);
        let saved = SavedInvoice {
            tenant_id: scope.tenant.to_string(),
            organization_id: scope.organization.to_string(),
            input: input.clone(),
            invoice,
            message_id: Uuid::new_v4(),
            pending: true,
            payments: Vec::new(),
        };
        invoices.insert_one(&saved).session(session).await?;
        Ok(ResultOfIssue::Created(Box::new(saved.invoice)))
    }
}
