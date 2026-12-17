//! A confirmed batch assigns the original version to legacy whole-piece stock.
//! Owner reads precede the transaction. A retry of a committed page replays its result.
use super::{CORRECT, Inventory, Warehouses, authorize, bounded, command_id, warehouse};
use crate::{owner_http, preview::Warehouse, stock_admission, values::count_unit};
use axum::{
    Extension, Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
};
use erp4us_owner_http::{
    Method, Request, Scope,
    hyper_transport::{JsonResponseError, check_no_store_json_response},
};
use futures_util::{FutureExt, TryStreamExt};
use mongodb::{
    ClientSession, Database,
    bson::{self, DateTime, Document, doc},
    error::{Error, Result as DbResult},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const BATCH: usize = 50;
const HISTORY: &str = "stock_version_migrations";

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    command_id: String,
    after_sku: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub(super) struct Outcome {
    balances: u64,
    reservations: u64,
    unresolved: Vec<String>,
    next_after_sku: Option<String>,
}

#[derive(Deserialize)]
struct Versions {
    tenant_id: Uuid,
    organization_id: Uuid,
    items: Vec<Initial>,
}

#[derive(Deserialize)]
struct Initial {
    sku: String,
    article_id: Uuid,
    version_id: Uuid,
}

impl Versions {
    fn checked(
        self,
        warehouse: Warehouse,
        skus: &[String],
    ) -> Result<BTreeMap<String, Document>, StatusCode> {
        let mut versions = BTreeMap::new();
        let mut articles = BTreeSet::new();
        let mut ids = BTreeSet::new();
        if (self.tenant_id, self.organization_id) != (warehouse.tenant, warehouse.organization) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        for item in self.items {
            if !skus.contains(&item.sku)
                || versions.contains_key(&item.sku)
                || item.article_id.is_nil()
                || item.version_id.is_nil()
                || !articles.insert(item.article_id)
                || !ids.insert(item.version_id)
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            versions.insert(item.sku, doc! {
                "articleId": item.article_id.to_string(), "versionId": item.version_id.to_string(), "label": "v1.0"
            });
        }
        Ok(versions)
    }
}

async fn resolve(
    headers: &HeaderMap,
    warehouse: Warehouse,
    skus: &[String],
) -> Result<BTreeMap<String, Document>, StatusCode> {
    if skus.is_empty() {
        return Ok(BTreeMap::new());
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let scope = Scope {
        tenant_id: warehouse.tenant,
        organization_id: warehouse.organization,
    };
    let request = Request {
        method: Method::Get,
        path: "/v1/articles:initial-versions".into(),
        query: Some(serde_json::json!({"skus": skus.join(",")})),
        body: None,
    };
    let peer = owner_http::peer("master-data:8080", "master-data")?;
    let reply = peer.send(bearer, scope, request, 16384, &[200]).await;
    match check_no_store_json_response::<Versions>(reply, 16384, &[200]) {
        Ok(versions) => versions.checked(warehouse, skus),
        Err(JsonResponseError::Status(401)) => Err(StatusCode::UNAUTHORIZED),
        Err(JsonResponseError::Status(403)) => Err(StatusCode::FORBIDDEN),
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

struct Page {
    key: Document,
    warehouse: Warehouse,
    actor: Uuid,
    after: Option<String>,
}

impl Page {
    fn filter(&self) -> Document {
        doc! {
            "_id.tenantId": self.warehouse.tenant.to_string(),
            "_id.organizationId": self.warehouse.organization.to_string(),
            "_id.warehouseId": self.warehouse.id.to_string(),
            "_id.unit": count_unit(), "_id.catalogSku": {"$gt": self.after.as_deref().unwrap_or("")},
            "$or": [{"schemaVersion": 1}, {"schemaVersion": {"$exists": false}}],
            "articleVersion": {"$exists": false},
            "versionBalances": {"$exists": false},
        }
    }

    async fn candidates(&self, db: &Database) -> DbResult<Vec<String>> {
        let rows: Vec<Document> = db
            .collection::<Document>("balances")
            .aggregate([
                doc! {"$match": self.filter()},
                doc! {"$group": {"_id": "$_id.catalogSku"}},
                doc! {"$sort": {"_id": 1}},
                doc! {"$limit": (BATCH+1) as i64},
            ])
            .await?
            .try_collect()
            .await?;
        rows.into_iter()
            .map(|row| {
                let sku = row.get_str("_id").map_err(Error::custom)?;
                if !erp4us_article_code::is_valid(sku) {
                    return Err(Error::custom("Invalid stock SKU"));
                }
                Ok(sku.to_owned())
            })
            .collect()
    }

    fn replay(&self, stored: Document) -> DbResult<Outcome> {
        if stored.get_str("actorId") != Ok(&self.actor.to_string())
            || stored.get("afterSku") != Some(&bson::to_bson(&self.after).map_err(Error::custom)?)
        {
            return Err(Error::custom(super::Rejected::Conflict));
        }
        bson::from_document(stored).map_err(Error::custom)
    }

    // A receipt on a later version is evidence against treating the whole pool as v1.0.
    async fn conflicts(
        &self,
        db: &Database,
        versions: &BTreeMap<String, Document>,
        session: &mut ClientSession,
    ) -> DbResult<BTreeSet<String>> {
        let skus: Vec<_> = versions.keys().cloned().collect();
        let mut cursor = db.collection::<Document>("purchase_receipts").aggregate([
            doc! {"$match": {
                "_id.tenantId": self.warehouse.tenant.to_string(),
                "_id.organizationId": self.warehouse.organization.to_string(),
                "lines.sku": {"$in": &skus},
            }},
            doc! {"$unwind": "$lines"},
            doc! {"$match": {"lines.sku": {"$in": skus}, "lines.articleVersion": {"$exists": true}}},
            doc! {"$group": {"_id": {"sku": "$lines.sku", "version": "$lines.articleVersion"}}},
        ]).session(&mut *session).await?;
        let mut conflicts = BTreeSet::new();
        while cursor.advance(&mut *session).await? {
            let row = cursor.deserialize_current()?;
            let key = row.get_document("_id").map_err(Error::custom)?;
            let sku = key.get_str("sku").map_err(Error::custom)?;
            if versions.get(sku) != key.get_document("version").ok() {
                conflicts.insert(sku.to_owned());
            }
        }
        Ok(conflicts)
    }

    async fn apply(
        &self,
        db: &Database,
        skus: &[String],
        versions: &BTreeMap<String, Document>,
        session: &mut ClientSession,
    ) -> DbResult<Outcome> {
        let history = db.collection::<Document>(HISTORY);
        if let Some(record) = history
            .find_one(doc! {"_id": &self.key})
            .session(&mut *session)
            .await?
        {
            return self.replay(record);
        }
        let mut result = Outcome {
            balances: 0,
            reservations: 0,
            unresolved: Vec::new(),
            next_after_sku: skus.get(BATCH).and_then(|_| skus.get(BATCH - 1)).cloned(),
        };
        let balances = db.collection::<Document>("balances");
        let conflicts = self.conflicts(db, versions, session).await?;
        let mut matched = Vec::new();
        for sku in skus.iter().take(BATCH) {
            if versions.contains_key(sku) && !conflicts.contains(sku) {
                matched.push(sku.clone());
            } else {
                result.unresolved.push(sku.clone());
            }
        }
        let mut filter = self.filter();
        filter.insert("_id.catalogSku", doc! {"$in": matched});
        let rows: Vec<Document> = balances
            .find(filter)
            .sort(doc! {"_id": 1})
            .session(&mut *session)
            .await?
            .stream(&mut *session)
            .try_collect()
            .await?;
        for row in rows {
            let stock = row.get_document("_id").map_err(Error::custom)?;
            let sku = stock.get_str("catalogSku").map_err(Error::custom)?;
            let version = versions
                .get(sku)
                .ok_or_else(|| Error::custom("Missing article version"))?;
            crate::legacy_stock::available(&row).map_err(Error::custom)?;
            stock_admission::legacy(db, stock, session).await?;
            let set = doc! {"$set": {"articleVersion": version}};
            result.balances += balances
                .update_one(doc! {"_id": stock}, set.clone())
                .session(&mut *session)
                .await?
                .modified_count;
            let active = doc! {
                "stock": stock, "_id.tenantId": self.warehouse.tenant.to_string(),
                "_id.organizationId": self.warehouse.organization.to_string(),
                "cancellation": {"$exists": false}, "requested": {"$gt": 0},
                "articleVersion": {"$exists": false},
            };
            result.reservations += crate::preview::reservations(db)
                .update_many(active, set)
                .session(&mut *session)
                .await?
                .modified_count;
        }
        let mut record = bson::to_document(&result).map_err(Error::custom)?;
        record.extend(doc! {
            "_id": &self.key, "actorId": self.actor.to_string(), "afterSku": &self.after,
            "warehouseId": self.warehouse.id.to_string(), "recordedAt": DateTime::now(),
        });
        history
            .insert_one(record)
            .session(session)
            .await
            .map_err(stock_admission::retry_first_write)?;
        Ok(result)
    }
}

pub(super) async fn run(
    State(state): State<Inventory>,
    Extension(warehouses): Extension<Warehouses>,
    headers: HeaderMap,
    payload: Result<Json<Command>, JsonRejection>,
) -> Result<Json<Outcome>, StatusCode> {
    let scope = authorize(&state.auth, &headers, CORRECT)?;
    authorize(&state.auth, &headers, "master-data.article.read")?;
    if scope.actor.is_nil() {
        return Err(StatusCode::FORBIDDEN);
    }
    let Json(command) = payload.map_err(|_| StatusCode::BAD_REQUEST)?;
    if command
        .after_sku
        .as_deref()
        .is_some_and(|sku| !erp4us_article_code::is_valid(sku))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut key = crate::preview::scoped(scope.tenant, scope.organization);
    key.insert("commandId", command_id(&command.command_id)?.to_string());
    let page = Page {
        key,
        warehouse: warehouse(&state, warehouses, scope).await?,
        actor: scope.actor,
        after: command.after_sku,
    };
    let db = &state.db;
    if let Some(row) = bounded(async {
        db.collection::<Document>(HISTORY)
            .find_one(doc! {"_id": &page.key})
            .await
    })
    .await?
    {
        return page
            .replay(row)
            .map(Json)
            .map_err(|error| super::status(&error));
    }
    let skus = bounded(page.candidates(db)).await?;
    let versions = resolve(&headers, page.warehouse, &skus[..skus.len().min(BATCH)]).await?;
    bounded(stock_admission::transaction(
        db,
        (db, page, skus, versions),
        |session, (db, page, skus, versions)| page.apply(db, skus, versions, session).boxed(),
    ))
    .await
    .map(Json)
}
