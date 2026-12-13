use super::{SavedOrder, Store, scoped};
use crate::domain::Draft;
use erp4us_identity::Scope;
use mongodb::{Collection, IndexModel, bson::doc, error::Error, options::IndexOptions};
use serde::Serialize;
use uuid::Uuid;

const ORDER_NUMBER: &str = "confirmation.order_number";
const CUSTOMER_ID: &str = "draft.customer.id";
const CUSTOMER_CODE: &str = "draft.customer.code";
const SKU: &str = "draft.line.sku";

pub(crate) enum Filter {
    Number(String),
    OrderId(Uuid),
    CustomerId(Uuid),
    CustomerCode(String),
    Sku(String),
}

#[derive(Serialize)]
pub(crate) struct Entry {
    pub order_number: Option<String>,
    pub order: Draft,
}

impl SavedOrder {
    pub(super) fn directory_entry(mut self) -> Entry {
        let order_number = self
            .confirmation
            .as_mut()
            .and_then(|confirmation| confirmation.order_number.take());
        Entry {
            order_number,
            order: self.view(),
        }
    }
}

pub(super) async fn create_indexes(orders: &Collection<SavedOrder>) -> Result<(), Error> {
    let number = IndexModel::builder()
        .keys(doc! { "tenant_id": 1, "organization_id": 1, ORDER_NUMBER: 1 })
        .options(
            IndexOptions::builder()
                .unique(true)
                .partial_filter_expression(doc! { ORDER_NUMBER: { "$type": "string" } })
                .build(),
        )
        .build();
    let searches = [CUSTOMER_ID, CUSTOMER_CODE, SKU].map(|field| {
        IndexModel::builder()
            .keys(doc! { "tenant_id": 1, "organization_id": 1, field: 1, "draft.id": 1 })
            .build()
    });
    orders
        .create_indexes([number].into_iter().chain(searches))
        .await?;
    Ok(())
}

impl Store {
    pub(crate) async fn directory(
        &self,
        scope: Scope,
        filter: Option<Filter>,
        after: Option<Uuid>,
        limit: usize,
    ) -> Result<(Vec<Entry>, Option<Uuid>), Error> {
        let mut query = scoped(scope);
        match filter {
            Some(Filter::Number(value)) => {
                query.insert(ORDER_NUMBER, doc! { "$eq": value, "$type": "string" })
            }
            Some(Filter::OrderId(value)) => query.insert("draft.id", value.to_string()),
            Some(Filter::CustomerId(value)) => query.insert(CUSTOMER_ID, value.to_string()),
            Some(Filter::CustomerCode(value)) => query.insert(CUSTOMER_CODE, value),
            Some(Filter::Sku(value)) => query.insert(SKU, value),
            None => None,
        };
        let (orders, next) = self.page_orders(query, after, limit).await?;
        Ok((
            orders
                .into_iter()
                .map(SavedOrder::directory_entry)
                .collect(),
            next,
        ))
    }
}
