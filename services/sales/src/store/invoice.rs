use super::{Sequence, Store, after_timestamp, duplicate_key, order_filter, scoped};
use crate::domain::{
    Status,
    invoice::{Billing, Invoice, Issue},
};
use erp4us_identity::Scope;
use mongodb::{
    ClientSession, Collection, Database, IndexModel,
    bson::{Document, doc},
    error::Error,
    options::{CollectionOptions, IndexOptions, ReadConcern, ReturnDocument, WriteConcern},
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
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
}

pub(crate) enum ResultOfIssue {
    Created(Box<Invoice>),
    Replay(Box<Invoice>),
    Conflict,
    Invalid,
    Missing,
}

impl SavedInvoice {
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
    Ok(())
}

fn filter(scope: Scope, id: Uuid) -> Document {
    let mut filter = scoped(scope);
    filter.insert("invoice.id", id.to_string());
    filter
}

impl Store {
    fn invoices(&self) -> Collection<SavedInvoice> {
        self.db.collection_with_options(
            "invoices",
            CollectionOptions::builder()
                .read_concern(ReadConcern::majority())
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
        };
        invoices.insert_one(&saved).session(session).await?;
        Ok(ResultOfIssue::Created(Box::new(saved.invoice)))
    }
}
