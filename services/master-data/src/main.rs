mod article_catalog;
mod article_commercial;
mod article_images;
mod article_management;
mod article_pack_rules;
mod article_search;
mod article_substitution;
mod article_unit_roles;
mod article_versions;
mod assistant_tools;
mod catalog_seed;
mod classification;
mod company_profile;
mod domain;
mod http;
mod identity_directory;
mod image_format;
mod imports;
mod object_storage;
mod partners;
mod session;
mod store;
mod supplier_catalog;
mod supplier_price_preview;
mod units;

use erp4us_service_runtime::{config, lifecycle::ShutdownSignal, mongo};
use std::{env, io, net::SocketAddr, time::Duration};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> io::Result<()> {
    // The observer fixture discovers the ephemeral port from the JSON startup log on stdout.
    tracing_subscriber::fmt()
        .json()
        .try_init()
        .map_err(|_| io::Error::other("Could not initialize Master Data tracing"))?;
    let uri = config::required("MASTER_DATA_MONGODB_URI").map_err(io::Error::other)?;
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
    let identity_policy = config::required("ERP4US_IDENTITY_POLICY").map_err(io::Error::other)?;
    let issuer_keys = config::required("ERP4US_ISSUER_JWKS").map_err(io::Error::other)?;
    let (auth, users) = identity_directory::load_identity(&identity_policy, &issuer_keys)?;
    let session = session::Session::load(
        auth.clone(),
        env::var_os("MASTER_DATA_SESSION_DISPLAY_NAMES").as_deref(),
        env::var_os("MASTER_DATA_SESSION_SCOPE_NAMES").as_deref(),
    )?;
    let store = open_store(&uri)
        .await?
        .with_image_storage(object_storage::ObjectStorage::from_env()?)
        .with_documents(company_profile::Documents::from_env()?);
    // The existing bind setting also defaults on non-Unicode input.
    let address = env::var("ERP4US_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let address: SocketAddr = address
        .parse()
        .map_err(|_| io::Error::other("ERP4US_BIND must be a socket address"))?;
    let listener = TcpListener::bind(address).await?;
    let signal = ShutdownSignal::install()?;
    tracing::info!(address = %listener.local_addr()?, "Master Data listening");
    let client = store.database().client().clone();
    let sweeper = tokio::spawn(article_images::sweep_forever(store.clone()));
    let result = axum::serve(
        listener,
        http::router(store, auth, session, users).layer(axum::middleware::map_response(
            erp4us_owner_http::problem::fill_empty_errors,
        )),
    )
    .with_graceful_shutdown(signal.recv())
    .await;
    sweeper.abort();
    let _ = sweeper.await;
    // A completed page may drop a live Mongo cursor after its lookahead.
    // Let the driver close cursors and sessions before Tokio stops its workers.
    if let Err(error) = mongo::shutdown(client, Duration::from_secs(5)).await {
        tracing::warn!(%error, "Master Data storage cleanup did not complete");
    }
    result
}

async fn open_store(uri: &str) -> io::Result<store::Store> {
    let client = mongo::open_client(uri, Duration::from_secs(5))
        .await
        .map_err(io::Error::other)?;
    store::Store::open(client.database("master_data"))
        .await
        .map_err(|_| io::Error::other("Could not initialize the master-data database"))
}

fn seed_scope(key: &'static str) -> io::Result<uuid::Uuid> {
    config::parse::<uuid::Uuid>(key)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| io::Error::other(format!("Missing or invalid {key}")))
}
