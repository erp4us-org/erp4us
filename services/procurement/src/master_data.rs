//! Bounded reads from the fixed Master Data owner, forwarding the caller's verified scope.
use crate::{Scope, owner_http};
use axum::http::HeaderValue;
use hyper::body::Bytes;
use std::time::Duration;

pub(super) mod articles;

// Fixed Compose owner, as in Sales. No client-selected endpoint or redirect.
const OWNER: (&str, u16) = ("master-data", 8080);
pub(super) const OWNER_DEADLINE: Duration = Duration::from_secs(3);
const MAX_RESPONSE_BYTES: usize = 65_536;

pub(super) use owner_http::Failure;

/// Call inside an operation deadline. An authorized 404 is distinct from an outage.
pub(super) async fn get(
    bearer: &HeaderValue,
    scope: Scope,
    path: String,
) -> Result<Option<Bytes>, Failure> {
    owner_http::get(OWNER, bearer, scope, path, MAX_RESPONSE_BYTES).await
}
