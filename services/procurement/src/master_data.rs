//! Bounded reads from the fixed Master Data owner, forwarding the caller's verified scope.
use crate::{Scope, owner_http};
use axum::http::HeaderValue;
use erp4us_owner_http::hyper_transport::Peer;
use serde_json::Value;
use std::{env, io, sync::OnceLock};

pub(super) mod articles;

// Compose owner unless operators move it. No client-selected endpoint or redirect.
const OWNER: &str = "master-data:8080";
const SETTING: &str = "ERP4US_PROCUREMENT_MASTER_DATA_AUTHORITY";
static AUTHORITY: OnceLock<String> = OnceLock::new();
const MAX_RESPONSE_BYTES: usize = 65_536;

pub(super) use owner_http::{Failure, OWNER_TIMEOUT as OWNER_DEADLINE};

/// Read the Master Data authority once at startup; absent means the Compose owner.
pub(crate) fn configure() -> io::Result<()> {
    let invalid = || io::Error::other(format!("{SETTING} must be a private host:port"));
    let authority = match env::var(SETTING) {
        Err(env::VarError::NotPresent) => return Ok(()),
        Ok(authority) if !authority.is_empty() && !authority.contains(['@', '/']) => authority,
        _ => return Err(invalid()),
    };
    Peer::new(&authority, &authority, OWNER_DEADLINE).map_err(|_| invalid())?;
    let _ = AUTHORITY.set(authority);
    Ok(())
}

/// The Master Data owner every read goes to.
pub(crate) fn authority() -> &'static str {
    AUTHORITY.get().map_or(OWNER, String::as_str)
}

/// Call inside an operation deadline. An authorized 404 is distinct from an outage.
pub(super) async fn get(
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
    query: Option<Value>,
) -> Result<Option<Vec<u8>>, Failure> {
    owner_http::get(authority(), bearer, scope, path, query, MAX_RESPONSE_BYTES).await
}
