mod article_catalog;
mod article_images;
mod article_management;
mod article_pack_rules;
mod article_search;
mod article_substitution;
mod article_unit_roles;
mod catalog_seed;
mod classification;
mod domain;
mod http;
mod image_format;
mod object_storage;
mod partners;
mod session;
mod store;
mod supplier_catalog;
mod supplier_price_preview;
mod units;

use std::{env, io, net::SocketAddr, time::Duration};
use tokio::{net::TcpListener, signal, time::timeout};

#[tokio::main]
async fn main() -> io::Result<()> {
    tracing_subscriber::fmt().json().init();
    let uri = env::var("MASTER_DATA_MONGODB_URI")
        .map_err(|_| io::Error::other("MASTER_DATA_MONGODB_URI is required"))?;
    if let Some(command) = env::args().nth(1) {
        if command == "seed-preview-catalog-v1" {
            if env::var("ERP4US_DISPOSABLE_CATALOG_SEED").as_deref() != Ok("1") {
                return Err(io::Error::other(
                    "Catalog seed requires the disposable Compose profile",
                ));
            }
            let store = open_store(&uri).await?;
            return catalog_seed::seed(&store).await;
        }
        if command != "seed-preview-partners" {
            return Err(io::Error::other("Unknown Master Data command"));
        }
        let scope = erp4us_identity::Scope {
            tenant: seed_scope("ERP4US_SEED_TENANT")?,
            organization: seed_scope("ERP4US_SEED_ORGANIZATION")?,
            actor: seed_scope("ERP4US_SEED_ACTOR")?,
        };
        let store = open_store(&uri).await?;
        return partners::seed_preview(scope, &store).await;
    }
    let identity_policy = env::var("ERP4US_IDENTITY_POLICY")
        .map_err(|_| io::Error::other("ERP4US_IDENTITY_POLICY is required"))?;
    let issuer_keys = env::var("ERP4US_ISSUER_JWKS")
        .map_err(|_| io::Error::other("ERP4US_ISSUER_JWKS is required"))?;
    let auth = erp4us_identity::Auth::load(&identity_policy, &issuer_keys)?;
    let session = session::Session::load(
        auth.clone(),
        env::var_os("MASTER_DATA_SESSION_DISPLAY_NAMES").as_deref(),
    )?;
    let store = open_store(&uri)
        .await?
        .with_image_storage(object_storage::ObjectStorage::from_env()?);
    let address = env::var("ERP4US_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let address: SocketAddr = address
        .parse()
        .map_err(|_| io::Error::other("ERP4US_BIND must be a socket address"))?;
    let listener = TcpListener::bind(address).await?;
    tracing::info!(address = %listener.local_addr()?, "Master Data listening");
    let client = store.database().client().clone();
    let sweeper = tokio::spawn(article_images::sweep_forever(store.clone()));
    let result = axum::serve(listener, http::router(store, auth, session))
        .with_graceful_shutdown(shutdown())
        .await;
    sweeper.abort();
    // A completed page may drop a live Mongo cursor after its lookahead.
    // Let the driver close cursors and sessions before Tokio stops its workers.
    let shutdown = timeout(Duration::from_secs(5), client.shutdown()).await;
    if shutdown.is_err() {
        tracing::warn!("MongoDB shutdown timed out");
    }
    result
}

async fn open_store(uri: &str) -> io::Result<store::Store> {
    store::Store::open(uri)
        .await
        .map_err(|_| io::Error::other("Could not initialize the master-data database"))
}

fn seed_scope(key: &str) -> io::Result<uuid::Uuid> {
    env::var(key)
        .ok()
        .and_then(|value| uuid::Uuid::parse_str(&value).ok())
        .filter(|id| !id.is_nil())
        .ok_or_else(|| io::Error::other(format!("Missing or invalid {key}")))
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    signal::ctrl_c().await.expect("install interrupt handler");
}
