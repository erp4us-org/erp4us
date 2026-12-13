//! Inventory's deadline and error mapping for trusted owner peers.
use axum::http::StatusCode;
use erp4us_owner_http::hyper_transport::Peer;
use std::time::Duration;

pub(crate) const OWNER_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) fn peer(address: &str, host: &str) -> Result<Peer, StatusCode> {
    Peer::new(address, host, OWNER_TIMEOUT).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}
