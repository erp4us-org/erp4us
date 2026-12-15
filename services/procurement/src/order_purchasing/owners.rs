//! Reads from the owners of the facts a purchase proposal needs: Inventory (what an order needs
//! and has reserved) and Master Data (article prices and preferred suppliers). Every call
//! forwards the caller's bearer and verified scope; nothing is read from another database.
use super::{ArticleFacts, Coverage, PreferredSupplier};
use crate::{Scope, master_data, material_plan::canonical_id, owner_http, terms::Supplier};
use axum::http::{HeaderValue, StatusCode};
use erp4us_owner_http::hyper_transport::Peer;
use erp4us_values::UnitPrice;
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::Deserialize;
use serde_json::json;
use std::{collections::HashMap, env, io, sync::Arc};
use tokio::time::timeout;
use uuid::Uuid;

const INVENTORY_SETTING: &str = "ERP4US_PROCUREMENT_INVENTORY_AUTHORITY";
const MAX_COVERAGE_BYTES: usize = 256 * 1024;
const PARALLEL_LOOKUPS: usize = 8;

/// The Inventory owner, configured by operators. Absent: order availability answers `503`.
#[derive(Clone)]
pub(crate) struct Inventory(Option<Arc<Peer>>);

impl Inventory {
    pub(crate) fn from_env() -> io::Result<Self> {
        let invalid =
            || io::Error::other(format!("{INVENTORY_SETTING} must be a private host:port"));
        match env::var(INVENTORY_SETTING) {
            Err(env::VarError::NotPresent) => Ok(Self(None)),
            Ok(authority) if !authority.is_empty() && !authority.contains(['@', '/']) => {
                let peer = Peer::new(&authority, &authority, owner_http::OWNER_TIMEOUT)
                    .map_err(|_| invalid())?;
                Ok(Self(Some(Arc::new(peer))))
            }
            _ => Err(invalid()),
        }
    }

    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self(None)
    }

    /// The order's stock coverage, or `404` if Inventory has no confirmed lines for it.
    pub(crate) async fn coverage(
        &self,
        bearer: &HeaderValue,
        scope: Scope,
        order_id: Uuid,
    ) -> Result<Coverage, StatusCode> {
        let peer = self.0.as_ref().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let body = owner_http::get_from(
            peer,
            bearer,
            scope,
            format!("/v1/inventory/sales-orders/{order_id}/stock-coverage"),
            None,
            MAX_COVERAGE_BYTES,
        )
        .await
        .map_err(status)?
        .ok_or(StatusCode::NOT_FOUND)?;
        let coverage: Coverage =
            serde_json::from_slice(&body).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if coverage.order_id != order_id {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(coverage)
    }
}

fn status(failure: owner_http::Failure) -> StatusCode {
    match failure {
        owner_http::Failure::Invalid => StatusCode::BAD_REQUEST,
        owner_http::Failure::Unauthenticated => StatusCode::UNAUTHORIZED,
        owner_http::Failure::Forbidden => StatusCode::FORBIDDEN,
        owner_http::Failure::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[derive(Deserialize)]
struct Article {
    #[serde(with = "canonical_id")]
    tenant_id: Uuid,
    #[serde(with = "canonical_id")]
    organization_id: Uuid,
    sku: String,
    name: String,
    #[serde(default)]
    commercial: Option<Commercial>,
}

#[derive(Deserialize)]
struct Commercial {
    #[serde(default)]
    purchase_price: Option<UnitPrice>,
    #[serde(default)]
    preferred_supplier: Option<PreferredSupplier>,
}

fn decode_article(body: &[u8], scope: Scope, sku: &str) -> Result<ArticleFacts, StatusCode> {
    let article: Article =
        serde_json::from_slice(body).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if (article.tenant_id, article.organization_id) != (scope.tenant_id, scope.organization_id)
        || article.sku != sku
        || article.name.trim().is_empty()
        || article.name.chars().count() > 200
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let commercial = article.commercial;
    Ok(ArticleFacts {
        name: article.name,
        purchase_price: commercial
            .as_ref()
            .and_then(|facts| facts.purchase_price.clone())
            .filter(|price| !price.amount.is_negative()),
        preferred_supplier: commercial.and_then(|facts| facts.preferred_supplier),
    })
}

/// Article facts per SKU; `None` where Master Data has no article with that SKU.
pub(crate) async fn articles(
    bearer: &HeaderValue,
    scope: Scope,
    skus: impl Iterator<Item = String>,
) -> Result<HashMap<String, Option<ArticleFacts>>, StatusCode> {
    timeout(
        master_data::OWNER_DEADLINE,
        stream::iter(skus)
            .map(|sku| async move {
                let body = master_data::get(
                    bearer,
                    scope,
                    "/v1/articles:find-by-sku".into(),
                    Some(json!({"sku": sku})),
                )
                .await
                .map_err(status)?;
                let facts = body
                    .map(|body| decode_article(&body, scope, &sku))
                    .transpose()?;
                Ok::<_, StatusCode>((sku, facts))
            })
            .buffer_unordered(PARALLEL_LOOKUPS)
            .try_collect(),
    )
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

/// The suppliers Master Data still confirms as suppliers of this company. A partner that is
/// gone or no longer a supplier is left out; the proposal lists its parts as unresolved.
pub(crate) async fn suppliers(
    bearer: &HeaderValue,
    scope: Scope,
    ids: impl Iterator<Item = Uuid>,
) -> Result<HashMap<Uuid, Supplier>, StatusCode> {
    let mut unique: Vec<Uuid> = ids.collect();
    unique.sort_unstable();
    unique.dedup();
    let found: Vec<Option<Supplier>> = timeout(
        master_data::OWNER_DEADLINE,
        stream::iter(unique)
            .map(|id| async move { crate::partners::lookup(bearer, scope, id).await })
            .buffer_unordered(PARALLEL_LOOKUPS)
            .try_collect(),
    )
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(StatusCode::from)?;
    Ok(found
        .into_iter()
        .flatten()
        .map(|supplier| (supplier.id, supplier))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn article_facts_are_read_only_from_the_callers_scope() {
        let scope = Scope {
            tenant_id: Uuid::from_u128(1),
            organization_id: Uuid::from_u128(2),
        };
        let supplier = Uuid::from_u128(9);
        let article = json!({
            "id": Uuid::from_u128(3), "tenant_id": scope.tenant_id,
            "organization_id": scope.organization_id, "sku": "MB-GUIDE", "name": "Guide",
            "revision": 2, "commercial": {
                "kind": "bought_in_part", "updated_at": "2026-12-01T10:00:00Z",
                "updated_by": Uuid::from_u128(4),
                "purchase_price": {"amount": "7.25", "currency": "EUR",
                                   "per": {"value": "1", "unit": "EA"}},
                "preferred_supplier": {"partner_id": supplier, "lead_time_days": 14},
            },
        });
        let decode = |value: &serde_json::Value, sku| {
            decode_article(&serde_json::to_vec(value).unwrap(), scope, sku)
        };
        let facts = decode(&article, "MB-GUIDE").unwrap();
        assert_eq!(facts.preferred_supplier.unwrap().partner_id, supplier);
        assert_eq!(facts.purchase_price.unwrap().amount.to_string(), "7.25");
        let mut bare = article.clone();
        bare.as_object_mut().unwrap().remove("commercial");
        let facts = decode(&bare, "MB-GUIDE").unwrap();
        assert!(facts.preferred_supplier.is_none() && facts.purchase_price.is_none());
        let mut foreign = article.clone();
        foreign["organization_id"] = json!(Uuid::from_u128(5));
        assert_eq!(
            decode(&foreign, "MB-GUIDE"),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
        assert_eq!(
            decode(&article, "MB-OTHER"),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
    }
}
