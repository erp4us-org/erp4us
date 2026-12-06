use erp4us_identity::Scope;
use erp4us_messaging::{Kind, Layer, Route, Scope as MessageScope};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const STREAM: &str = "ERP4US_BUSINESS_EVENTS_V1";
const ARTICLE_REGISTERED: Route<'static> = Route {
    layer: Layer::Business,
    domain: "master-data",
    kind: Kind::Event,
    resource: "article",
    action: "registered",
};

/// Reviewed policy for the one pinned bundle. Manifest metadata never supplies
/// broker names, ACL patterns or an authorized scope.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantPlan {
    tenant_id: Uuid,
    organization_id: Uuid,
    stream: &'static str,
    durable: String,
    filter_subject: String,
    publish: [String; 3],
    subscribe: [&'static str; 1],
}

impl GrantPlan {
    pub fn article_observer(scope: Scope) -> Result<Self, erp4us_messaging::Error> {
        let filter_subject =
            ARTICLE_REGISTERED.subject(1, MessageScope::Tenant(scope.tenant), 1)?;
        let mut hash = Sha256::new();
        hash.update(scope.tenant.as_bytes());
        hash.update(scope.organization.as_bytes());
        // The SDK observer limits durable names to 64 characters. Use 160
        // bits of the scope digest to keep the name stable across revisions.
        let durable = format!("article-observer-{}", hex::encode(&hash.finalize()[..20]));
        let consumer = format!("{STREAM}.{durable}");
        Ok(Self {
            tenant_id: scope.tenant,
            organization_id: scope.organization,
            stream: STREAM,
            durable,
            filter_subject,
            publish: [
                format!("$JS.API.CONSUMER.INFO.{consumer}"),
                format!("$JS.API.CONSUMER.MSG.NEXT.{consumer}"),
                format!("$JS.ACK.{consumer}.>"),
            ],
            subscribe: ["_INBOX.article-observer.>"],
        })
    }
}
