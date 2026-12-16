use super::{Store, legacy_record};
use crate::{
    Scope,
    purchase_batch::{IssueFailure, IssuedBatch, IssuedOrder, IssuedState},
    terms::Currency,
    terms_store::DB_TIMEOUT,
};
use mongodb::{
    Collection, IndexModel,
    bson::{Document, doc},
    error::Error,
    options::IndexOptions,
};
use serde::Serialize;
use uuid::Uuid;

const PLAN: &str = "_id.planId";
const ORDERS: &str = "batch.orders";
const ORDER_ID: &str = "order_id";
const NUMBER: &str = "purchase_order_number";
const SUPPLIER_ID: &str = "supplier.id";
const SUPPLIER_CODE: &str = "supplier.code";
const SKU: &str = "lines.sku";

fn scope_index() -> Document {
    doc! {"_id.tenantId": 1, "_id.organizationId": 1, "schemaVersion": 1}
}

pub(super) async fn create_indexes(batches: &Collection<Document>) -> Result<(), Error> {
    let numbered = format!("{ORDERS}.{NUMBER}");
    let number = IndexModel::builder()
        .keys(doc! {"_id.tenantId": 1, "_id.organizationId": 1, numbered.as_str(): 1})
        .options(
            IndexOptions::builder()
                .unique(true)
                .partial_filter_expression(doc! {"schemaVersion": 1, numbered: {"$exists": true}})
                .build(),
        )
        .build();
    let pages = [
        None,
        Some(ORDER_ID),
        Some(SUPPLIER_ID),
        Some(SUPPLIER_CODE),
        Some(SKU),
    ]
    .map(|field| {
        let mut keys = scope_index();
        if let Some(field) = field {
            keys.insert(format!("{ORDERS}.{field}"), 1);
        }
        keys.insert(PLAN, 1);
        IndexModel::builder().keys(keys).build()
    });
    batches
        .create_indexes([number].into_iter().chain(pages))
        .max_time(DB_TIMEOUT)
        .await?;
    Ok(())
}

pub(crate) struct Search {
    pub number: Option<String>,
    pub order_id: Option<Uuid>,
    pub supplier_id: Option<Uuid>,
    pub supplier_code: Option<String>,
    pub sku: Option<String>,
}

impl Search {
    fn order_filter(&self) -> Document {
        let mut filter = doc! {};
        if let Some(number) = &self.number {
            filter.insert(NUMBER, number);
        }
        if let Some(id) = self.order_id {
            filter.insert(ORDER_ID, id.to_string());
        }
        if let Some(id) = self.supplier_id {
            filter.insert(SUPPLIER_ID, id.to_string());
        }
        if let Some(code) = &self.supplier_code {
            filter.insert(SUPPLIER_CODE, code);
        }
        if let Some(sku) = &self.sku {
            filter.insert(SKU, sku);
        }
        filter
    }

    fn matches(&self, order: &IssuedOrder) -> bool {
        self.number
            .as_ref()
            .is_none_or(|number| order.purchase_order_number.as_ref() == Some(number))
            && self.order_id.is_none_or(|id| order.purchase_order_id == id)
            && self.supplier_id.is_none_or(|id| order.supplier.id == id)
            && self
                .supplier_code
                .as_ref()
                .is_none_or(|code| &order.supplier.code == code)
            && self
                .sku
                .as_ref()
                .is_none_or(|sku| order.lines.iter().any(|line| line.row.key().0 == sku))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Position {
    pub plan_id: Uuid,
    pub order_id: Uuid,
}

impl Position {
    pub(crate) fn encode(self) -> String {
        format!("{}:{}", self.plan_id, self.order_id)
    }
}

#[derive(Serialize)]
pub(crate) struct Entry {
    pub plan_id: Uuid,
    batch_id: Uuid,
    pub issued_at: String,
    issued_by: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    issued_by_name: Option<String>,
    state: IssuedState,
    currency: Currency,
    pub purchase_order_number: Option<String>,
    pub order: IssuedOrder,
}

impl Entry {
    pub(crate) fn position(&self) -> Position {
        Position {
            plan_id: self.plan_id,
            order_id: self.order.purchase_order_id,
        }
    }
}

impl Store {
    pub(crate) async fn directory(
        &self,
        scope: Scope,
        search: Search,
        after: Option<Position>,
        limit: usize,
    ) -> Result<Vec<Entry>, IssueFailure> {
        let order_filter = search.order_filter();
        let mut filter = doc! {
            "_id.tenantId": scope.tenant_id.to_string(),
            "_id.organizationId": scope.organization_id.to_string(),
            "schemaVersion": 1,
            ORDERS: {"$elemMatch": &order_filter},
        };
        if let Some(number) = &search.number {
            // Explicitly imply the partial index predicate; $elemMatch above
            // still requires every condition to hold on the same order.
            filter.insert(
                format!("{ORDERS}.{NUMBER}"),
                doc! {"$exists": true, "$eq": number},
            );
        }
        if let Some(position) = after {
            let plan = position.plan_id.to_string();
            let mut remaining = order_filter;
            let mut cursor_order = doc! {"$gt": position.order_id.to_string()};
            if let Some(id) = search.order_id {
                cursor_order.insert("$eq", id.to_string());
            }
            remaining.insert(ORDER_ID, cursor_order);
            filter.insert(
                "$or",
                vec![
                    doc! {PLAN: {"$gt": &plan}},
                    doc! {PLAN: plan, ORDERS: {"$elemMatch": remaining}},
                ],
            );
        }

        // Every selected batch contributes at least one matching order after
        // the cursor. One extra match tells the caller whether to emit a cursor.
        let mut cursor = self
            .batches
            .find(filter)
            .sort(doc! {PLAN: 1})
            .limit((limit + 1) as i64)
            .max_time(DB_TIMEOUT)
            .await
            .map_err(|_| IssueFailure::Unavailable)?;
        let mut entries = Vec::new();
        while cursor
            .advance()
            .await
            .map_err(|_| IssueFailure::Unavailable)?
        {
            let document: Document = cursor
                .deserialize_current()
                .map_err(|_| IssueFailure::Unavailable)?;
            let plan_id = document
                .get_document("_id")
                .and_then(|id| id.get_str("planId"))
                .ok()
                .and_then(crate::material_plan::canonical_uuid)
                .ok_or(IssueFailure::Unavailable)?;
            let mut batch =
                IssuedBatch::try_from(legacy_record(document)?.checked_batch(plan_id)?)?;
            batch
                .purchase_orders
                .sort_unstable_by_key(|order| order.purchase_order_id);
            for mut order in batch.purchase_orders {
                if after.is_some_and(|position| {
                    plan_id == position.plan_id && order.purchase_order_id <= position.order_id
                }) || !search.matches(&order)
                {
                    continue;
                }
                entries.push(Entry {
                    plan_id,
                    batch_id: batch.batch_id,
                    issued_at: batch.issued_at.clone(),
                    issued_by: batch.issued_by,
                    issued_by_name: batch.issued_by_name.clone(),
                    state: batch.state,
                    currency: batch.currency,
                    purchase_order_number: order.purchase_order_number.take(),
                    order,
                });
                if entries.len() > limit {
                    return Ok(entries);
                }
            }
        }
        Ok(entries)
    }
}
