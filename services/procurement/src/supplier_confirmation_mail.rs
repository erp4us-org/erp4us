//! Verify optional EML provenance through the Documents owner before applying
//! the existing supplier confirmation command.
use crate::{Scope, material_plan::canonical_id, owner_http};
use axum::http::{HeaderValue, StatusCode};
use erp4us_owner_http::hyper_transport::Peer;
use serde::{Deserialize, Serialize};
use std::{env, io, sync::Arc};
use tokio::sync::Semaphore;
use uuid::Uuid;

const MAX_REPLY_BYTES: usize = 32 * 1024;
const MAX_IN_FLIGHT: usize = 4;

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MailSource {
    #[serde(with = "canonical_id")]
    document_id: Uuid,
    version: i64,
    sha256: String,
    mime_part: u32,
}

impl MailSource {
    pub(super) fn valid(&self) -> bool {
        !self.document_id.is_nil()
            && self.version > 0
            && self.mime_part > 0
            && self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
}

#[derive(Deserialize)]
struct Evidence {
    #[serde(with = "canonical_id")]
    document_id: Uuid,
    version: i64,
    #[serde(with = "canonical_id")]
    purchase_order_id: Uuid,
    sha256: String,
    media_type: String,
    status: String,
    mime_part: Option<u32>,
    text: Option<String>,
}

pub(super) struct DocumentsOwner {
    peer: Peer,
    slots: Semaphore,
}

impl DocumentsOwner {
    pub(super) fn from_env() -> io::Result<Option<Arc<Self>>> {
        const SETTING: &str = "ERP4US_PROCUREMENT_DOCUMENTS_AUTHORITY";
        let authority = match env::var(SETTING) {
            Ok(value) => value,
            Err(env::VarError::NotPresent) => return Ok(None),
            Err(_) => {
                return Err(io::Error::other(format!(
                    "{SETTING} must be a private HTTP authority"
                )));
            }
        };
        let peer = Peer::new(&authority, &authority, owner_http::OWNER_TIMEOUT)
            .map_err(|_| io::Error::other(format!("{SETTING} must be a private HTTP authority")))?;
        Ok(Some(Arc::new(Self {
            peer,
            slots: Semaphore::new(MAX_IN_FLIGHT),
        })))
    }

    pub(super) async fn verify(
        &self,
        scope: Scope,
        bearer: &HeaderValue,
        order: Uuid,
        source: &MailSource,
        excerpt: &str,
    ) -> Result<(), StatusCode> {
        // Documents re-enters Procurement for the PO read. Do not hold an
        // operation/transaction slot needed by that owner authorization.
        let _permit = self
            .slots
            .try_acquire()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let path = format!(
            "/v1/documents/{}/versions/{}/purchase-orders/{order}/mail-evidence",
            source.document_id, source.version
        );
        let response = owner_http::get_from(&self.peer, bearer, scope, path, None, MAX_REPLY_BYTES)
            .await
            .map_err(|error| match error {
                owner_http::Failure::Unauthenticated => StatusCode::UNAUTHORIZED,
                owner_http::Failure::Forbidden => StatusCode::FORBIDDEN,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            })?
            .ok_or(StatusCode::NOT_FOUND)?;
        let evidence: Evidence =
            serde_json::from_slice(&response).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if evidence.document_id != source.document_id
            || evidence.version != source.version
            || evidence.purchase_order_id != order
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if evidence.media_type != "message/rfc822"
            || evidence.status != "text_available"
            || evidence.sha256 != source.sha256
            || evidence.mime_part != Some(source.mime_part)
            || evidence.text.as_deref() != Some(excerpt)
        {
            return Err(StatusCode::CONFLICT);
        }
        Ok(())
    }
}
