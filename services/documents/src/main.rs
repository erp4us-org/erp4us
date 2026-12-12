mod cleanup;
mod content;
mod documents;
mod downloads;
mod http;
mod model;
mod owners;
mod storage;
mod store;
mod uploads;

use std::{env, io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, signal};

const HARD_MAX_BYTES: usize = 64 * 1024 * 1024;

fn number(name: &str, default: u64, min: u64, max: u64) -> io::Result<u64> {
    match env::var(name) {
        Err(_) => Ok(default),
        Ok(value) => value
            .parse::<u64>()
            .ok()
            .filter(|value| (min..=max).contains(value))
            .ok_or_else(|| io::Error::other(format!("{name} must be between {min} and {max}"))),
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    tracing_subscriber::fmt().json().init();
    let uri = env::var("DOCUMENTS_MONGODB_URI")
        .map_err(|_| io::Error::other("DOCUMENTS_MONGODB_URI is required"))?;
    let identity_policy = env::var("ERP4US_IDENTITY_POLICY")
        .map_err(|_| io::Error::other("ERP4US_IDENTITY_POLICY is required"))?;
    let issuer_keys = env::var("ERP4US_ISSUER_JWKS")
        .map_err(|_| io::Error::other("ERP4US_ISSUER_JWKS is required"))?;
    let auth = erp4us_identity::Auth::load(&identity_policy, &issuer_keys)?;
    let max_bytes = number(
        "DOCUMENTS_MAX_BYTES",
        10 * 1024 * 1024,
        1,
        HARD_MAX_BYTES as u64,
    )? as usize;
    let config = http::Config {
        max_bytes,
        upload_ttl: Duration::from_secs(number("DOCUMENTS_UPLOAD_TTL_SECONDS", 900, 1, 86_400)?),
        grant_ttl: Duration::from_secs(number("DOCUMENTS_GRANT_TTL_SECONDS", 60, 1, 900)?),
    };
    let sweep = Duration::from_secs(number("DOCUMENTS_SWEEP_SECONDS", 30, 1, 3600)?);
    let app = http::App {
        store: store::Store::open(&uri)
            .await
            .map_err(|_| io::Error::other("Cannot open the Documents MongoDB database"))?,
        storage: Arc::new(storage::Storage::from_env(max_bytes)?),
        owners: Arc::new(owners::Owners::from_env()?),
        auth,
        config,
    };
    let address = env::var("ERP4US_BIND").unwrap_or_else(|_| "127.0.0.1:8100".into());
    let address: SocketAddr = address
        .parse()
        .map_err(|_| io::Error::other("ERP4US_BIND must be a socket address"))?;
    let listener = TcpListener::bind(address).await?;
    tracing::info!(address = %listener.local_addr()?, "Documents listening");
    let sweeper = tokio::spawn(cleanup::sweep_forever(app.clone(), sweep));
    let result = axum::serve(listener, http::router(app))
        .with_graceful_shutdown(shutdown())
        .await;
    sweeper.abort();
    result
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut stream) = signal::unix::signal(signal::unix::SignalKind::terminate()) {
            stream.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = terminate => {} }
}
