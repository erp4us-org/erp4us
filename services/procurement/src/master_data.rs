//! Bounded reads from the fixed Master Data owner, forwarding the caller's verified scope.
use crate::{Scope, owner_http};
use axum::http::HeaderValue;
use serde_json::Value;

pub(super) mod articles;

// Fixed Compose owner, as in Sales. No client-selected endpoint or redirect.
const OWNER: &str = "master-data:8080";
const MAX_RESPONSE_BYTES: usize = 65_536;

pub(super) use owner_http::{Failure, OWNER_TIMEOUT as OWNER_DEADLINE};

/// Call inside an operation deadline. An authorized 404 is distinct from an outage.
pub(super) async fn get(
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
    query: Option<Value>,
) -> Result<Option<Vec<u8>>, Failure> {
    owner_http::get(OWNER, bearer, scope, path, query, MAX_RESPONSE_BYTES).await
}
