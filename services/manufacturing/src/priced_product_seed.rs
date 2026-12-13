use crate::{Record, domain::Product, scope_filter, seed_scope, storage_failure};
use mongodb::{
    Collection,
    bson::{self, doc},
};
use std::io;
use uuid::uuid;

const SKU: &str = "NM2-AUT-00002";
const REVISION: &str = "A";

pub(super) async fn seed(catalogs: Collection<Record>) -> io::Result<()> {
    let tenant = seed_scope("ERP4US_SEED_TENANT")?;
    let organization = seed_scope("ERP4US_SEED_ORGANIZATION")?;
    if tenant != uuid!("ddcae139-c1e8-47d2-8b48-349cb6f30ce5")
        || organization != uuid!("feb9ba8d-4caa-458d-9f07-fa3aa38e2ea1")
    {
        return Err(io::Error::other(
            "The preview priced product seed requires NovaMotion Automation scope",
        ));
    }

    let scope = scope_filter(tenant, organization);
    let pin = doc! { "sku": SKU, "revision": REVISION };
    let mut recipe_filter = scope.clone();
    recipe_filter.insert("authoredRecipes", doc! { "$elemMatch": pin.clone() });
    let record = catalogs
        .find_one(recipe_filter.clone())
        .await
        .map_err(storage_failure)?
        .ok_or_else(|| {
            io::Error::other("Author the Automation BOM revision before seeding its price")
        })?;
    let authored = record
        .authored_recipes
        .iter()
        .find(|recipe| recipe.sku == SKU && recipe.revision == REVISION)
        .and_then(|recipe| recipe.authored.as_ref())
        .ok_or_else(|| io::Error::other("Missing Automation BOM snapshot"))?;
    let product = Product {
        sku: SKU.into(),
        name: authored.name.clone(),
        revision: REVISION.into(),
        price_eur: "1290.00".into(),
    };

    recipe_filter.insert("catalog.products", doc! { "$not": { "$elemMatch": pin } });
    let payload = bson::to_document(&product).map_err(io::Error::other)?;
    let result = catalogs
        .update_one(
            recipe_filter,
            doc! { "$push": { "catalog.products": payload } },
        )
        .await
        .map_err(storage_failure)?;
    if result.modified_count == 0 {
        // A replay, including concurrent seeds, succeeds only for the same owner snapshot.
        let existing = catalogs.find_one(scope).await.map_err(storage_failure)?;
        if !existing.is_some_and(|record| {
            record
                .catalog
                .products
                .iter()
                .any(|saved| saved == &product)
        }) {
            return Err(io::Error::other("Automation priced product seed conflict"));
        }
    }
    tracing::info!("NovaMotion Automation priced product seed applied");
    Ok(())
}
