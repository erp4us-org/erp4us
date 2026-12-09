use mongodb::bson::{Bson, Document, doc};
use uuid::Uuid;

/// Inventory stock identity for the catalog. Unit and storage version describe
/// the admitted representation, not an additional stock destination.
pub(crate) struct CatalogStock<'a> {
    pub(crate) tenant: Uuid,
    pub(crate) organization: Uuid,
    pub(crate) warehouse: Uuid,
    pub(crate) sku: &'a str,
    pub(crate) revision: Option<&'a str>,
}

impl CatalogStock<'_> {
    pub(crate) fn key(&self) -> Document {
        doc! {
            "tenantId": self.tenant.to_string(),
            "organizationId": self.organization.to_string(),
            "warehouseId": self.warehouse.to_string(),
            "catalogSku": self.sku,
            "productRevision": self.revision.map_or(Bson::Null, |value| Bson::String(value.into())),
        }
    }

    pub(crate) fn balance_id(&self) -> Document {
        let mut key = self.key();
        // Keep the BSON field order and the historical discriminator. This
        // is the storage address; it does not select the admitted stock unit.
        key.insert("unit", "EA");
        key
    }
}
