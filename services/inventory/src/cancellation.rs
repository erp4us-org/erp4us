use crate::{legacy_stock, stock_admission};
use futures_util::FutureExt;
use mongodb::{
    Database,
    bson::{DateTime, Document, doc},
    error::Error,
};
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Release {
    // Amount returned by this invocation, not the historical total.
    released: i32,
}

pub(super) async fn cancel(db: &Database, key: Document) -> mongodb::error::Result<Release> {
    let reservations = db.collection::<Document>("reservations");
    let balances = db.collection::<Document>("balances");
    stock_admission::transaction(
        db,
        (db, reservations, balances, key),
        |session, (db, reservations, balances, key)| {
            async move {
                let filter = doc! {"_id": key};
                let row = reservations
                    .find_one(filter.clone())
                    .session(&mut *session)
                    .await?
                    .ok_or_else(|| Error::custom("unknown reservation"))?;
                if row.contains_key("cancellation") {
                    return Ok(Release { released: 0 });
                }
                if row.contains_key("materialPlanId") {
                    return Err(Error::custom(
                        "release the material plan before cancelling this line",
                    ));
                }
                let released = row.get_i32("reserved").map_err(Error::custom)?;
                let withdrawn = row.get_i32("outstanding").map_err(Error::custom)?;
                if released > 0 {
                    let stock = row.get_document("stock").map_err(Error::custom)?;
                    for field in ["tenantId", "organizationId"] {
                        let expected = key.get_str(field).map_err(Error::custom)?;
                        if stock.get_str(field) != Ok(expected) {
                            return Err(Error::custom(stock_admission::Denied::InvalidIdentity));
                        }
                    }
                    stock_admission::legacy(&stock_admission::guards(db), stock, session).await?;
                    let balance = balances
                        .find_one(doc! {"_id": stock})
                        .session(&mut *session)
                        .await?
                        .ok_or_else(|| Error::custom("missing stock balance"))?;
                    let available = legacy_stock::available(&balance).map_err(Error::custom)?;
                    let restored = available
                        .checked_add(released)
                        .ok_or_else(|| Error::custom("cannot restore stock balance"))?;
                    // This writes the same document read in the transaction. A
                    // concurrent replacement of the balance conflicts with it.
                    let result = balances
                        .update_one(
                            doc! {"_id": stock, "available": available},
                            doc! {"$set": {"available": restored}},
                        )
                        .session(&mut *session)
                        .await?;
                    if result.matched_count != 1 {
                        return Err(Error::custom("cannot restore stock balance"));
                    }
                }
                // Keep the confirmation and both original amounts alongside the current state.
                let change = doc! {"$set": {"reserved": 0, "outstanding": 0, "cancellation": {
                    "released": released, "withdrawnDemand": withdrawn,
                    "recordedAt": DateTime::now(), "actor": "inventory.local-fixture"
                }}};
                reservations
                    .update_one(filter, change)
                    .session(session)
                    .await?;
                Ok(Release { released })
            }
            .boxed()
        },
    )
    .await
}
