//! Scoped owner projections for isolated issuance fixtures. These functions are
//! compiled into the owner reader tests; they are not installed on the router.

use super::{
    Auth, HeaderMap, LOOKUP_TIMEOUT, StatusCode, purchase_identity, receipt_source_request,
};
use crate::{
    material_plan::canonical_uuid,
    supplier_quotes::exact_order::{Order, ReceiptSource},
    terms_store::{DB_TIMEOUT, majority_collection},
};
use erp4us_identity::Scope;
use mongodb::{
    Database,
    bson::{self, Document, doc},
};
use std::collections::BTreeSet;
use tokio::time::timeout;
use uuid::Uuid;

const FIXTURES: &str = "exact_issued_order_fixtures";
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

pub(super) fn key(identity: Scope, order: Uuid) -> Document {
    doc! {
        "tenantId": identity.tenant.to_string(),
        "organizationId": identity.organization.to_string(),
        "purchaseOrderId": order.to_string(),
    }
}

pub(super) async fn find(
    db: &Database,
    collection: &str,
    identity: Scope,
    order: Uuid,
) -> Result<Document, StatusCode> {
    timeout(LOOKUP_TIMEOUT, async {
        db.collection_with_options::<Document>(collection, majority_collection())
            .find_one(doc! {"_id": key(identity, order)})
            .max_time(DB_TIMEOUT)
            .await
            .map_err(|_| UNAVAILABLE)?
            .ok_or(StatusCode::NOT_FOUND)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

pub(super) fn checked_order(record: &Document, requested: Uuid) -> Result<Order, StatusCode> {
    match (
        record.get_str("planningPath"),
        record.get_i32("schemaVersion"),
    ) {
        (Ok("exact-v2"), Ok(2)) => (),
        (Ok("legacy-v1"), Ok(1)) => return Err(StatusCode::NOT_FOUND),
        _ => return Err(UNAVAILABLE),
    }
    let order: Order = bson::from_document(
        record
            .get_document("issuedOrder")
            .map_err(|_| UNAVAILABLE)?
            .clone(),
    )
    .map_err(|_| UNAVAILABLE)?;
    if order.purchase_order_id != requested {
        return Err(UNAVAILABLE);
    }
    order.checked().map_err(|_| UNAVAILABLE)
}

pub(super) async fn issued_order(
    db: &Database,
    collection: &str,
    auth: &Auth,
    headers: &HeaderMap,
    order: &str,
) -> Result<Order, StatusCode> {
    let identity = purchase_identity(auth, headers, false)?;
    let order = canonical_uuid(order).ok_or(StatusCode::BAD_REQUEST)?;
    checked_order(&find(db, collection, identity, order).await?, order)
}

async fn receipt_source(
    db: &Database,
    auth: &Auth,
    headers: &HeaderMap,
    order: &str,
) -> Result<ReceiptSource, StatusCode> {
    let (identity, order) = receipt_source_request(auth, headers, order)?;
    let record = find(db, FIXTURES, identity, order).await?;
    let order = checked_order(&record, order)?;
    // Fixture-only record of the excluded participants. Real adoption must
    // bind these to the immutable approval/terms/issue records in this owner.
    let exclusions = record
        .get_document("historicalActors")
        .map_err(|_| UNAVAILABLE)?;
    let actor = |value: &str| canonical_uuid(value).ok_or(UNAVAILABLE);
    let editor = actor(exclusions.get_str("editor").map_err(|_| UNAVAILABLE)?)?;
    let issuer = actor(exclusions.get_str("issuer").map_err(|_| UNAVAILABLE)?)?;
    let approvals = exclusions.get_array("approvers").map_err(|_| UNAVAILABLE)?;
    if !(1..=8).contains(&approvals.len()) {
        return Err(UNAVAILABLE);
    }
    let mut excluded = BTreeSet::from([editor, issuer]);
    for approval in approvals {
        excluded.insert(actor(approval.as_str().ok_or(UNAVAILABLE)?)?);
    }
    if excluded.contains(&identity.actor) {
        return Err(StatusCode::FORBIDDEN);
    }
    order.receipt_source().map_err(|_| UNAVAILABLE)
}

mod tests {
    use super::*;
    use crate::{
        query::{
            READ_PURCHASE_PERMISSION, READ_RECEIPT_SOURCE_PERMISSION,
            receipt_source_tests::{ACTOR, AUDIENCE, ORG, PLAN, TENANT, auth, headers},
        },
        supplier_quotes::exact_order::tests::orders,
    };
    use mongodb::Client;

    #[tokio::test]
    #[ignore = "requires a disposable MongoDB replica set"]
    async fn scoped_owner_reads_exact_orders_and_peer_sources() {
        let uri = std::env::var("PROCUREMENT_LIFECYCLE_TEST_MONGO_URI").unwrap();
        let db = Client::with_uri_str(uri)
            .await
            .unwrap()
            .default_database()
            .unwrap();
        let identity = Scope {
            tenant: TENANT.parse().unwrap(),
            organization: ORG.parse().unwrap(),
            actor: ACTOR,
        };
        let buyer = auth(ACTOR, AUDIENCE, &[READ_PURCHASE_PERMISSION]);
        let receiver = auth(ACTOR, AUDIENCE, &[READ_RECEIPT_SOURCE_PERMISSION]);
        let local = headers(TENANT, ORG);
        let collection = db.collection::<Document>(FIXTURES);
        let fixture_orders = orders();
        for value in &fixture_orders {
            let id = value["purchase_order_id"].as_str().unwrap();
            let key = key(identity, id.parse().unwrap());
            let original = doc! {
                "_id": &key, "planningPath": "exact-v2", "schemaVersion": 2,
                "issuedOrder": bson::to_document(value).unwrap(),
                "historicalActors": {
                    "editor": Uuid::from_u128(22).to_string(),
                    "approvers": [Uuid::from_u128(23).to_string()],
                    "issuer": Uuid::from_u128(24).to_string(),
                },
            };
            collection.insert_one(original.clone()).await.unwrap();
            let order = issued_order(&db, FIXTURES, &buyer, &local, id)
                .await
                .unwrap();
            assert_eq!(serde_json::to_value(order).unwrap(), *value);
            let source = receipt_source(&db, &receiver, &local, id).await.unwrap();
            let source = serde_json::to_value(source).unwrap();
            assert_eq!(source["plan_id"], value["plan_id"]);
            for (projected, issued) in source["lines"]
                .as_array()
                .unwrap()
                .iter()
                .zip(value["lines"].as_array().unwrap())
            {
                assert_eq!(projected["conversion"], issued["conversion"]);
                assert_eq!(projected["demand_id"], issued["demand_id"]);
                assert_eq!(projected["allocation_id"], issued["allocation_id"]);
                assert!(projected.get("line_net").is_none());
            }
            assert_eq!(
                collection.find_one(doc! {"_id": key}).await.unwrap(),
                Some(original)
            );
        }

        let id = fixture_orders[0]["purchase_order_id"].as_str().unwrap();
        for outside in [headers(PLAN, ORG), headers(TENANT, PLAN)] {
            assert_eq!(
                issued_order(&db, FIXTURES, &buyer, &outside, id)
                    .await
                    .unwrap_err(),
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                receipt_source(&db, &receiver, &outside, id)
                    .await
                    .unwrap_err(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            receipt_source(&db, &buyer, &local, id).await.unwrap_err(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            issued_order(&db, FIXTURES, &receiver, &local, id)
                .await
                .unwrap_err(),
            StatusCode::FORBIDDEN
        );
        for participant in [22, 23, 24] {
            let excluded = auth(
                Uuid::from_u128(participant),
                AUDIENCE,
                &[READ_RECEIPT_SOURCE_PERMISSION],
            );
            assert_eq!(
                receipt_source(&db, &excluded, &local, id)
                    .await
                    .unwrap_err(),
                StatusCode::FORBIDDEN
            );
        }
    }
}
