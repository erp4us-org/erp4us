use super::{
    Organization, http,
    mongo::{
        DispatchRelayFailure, Store,
        receive::{Failure, Intake, Poll, Receiver},
    },
};
use crate::preview::{self, Warehouse};
use axum::Router;
use erp4us_identity::Auth;
use erp4us_messaging::{ConnectOptions, Connection, JetStream};
use mongodb::Database;
use std::{io, time::Duration};
use tokio::time::{sleep, timeout};

const STARTUP_LIMIT: Duration = Duration::from_secs(5);

pub(crate) fn readiness_router(db: &Database, auth: Auth, warehouse: Warehouse) -> Router {
    http::readiness::router(Store::for_execution(db, warehouse.id), auth, warehouse)
}

pub(crate) async fn provision_production(warehouse: Warehouse) -> io::Result<()> {
    let broker = connect("provisioner").await?;
    Intake::Production
        .provision(organization(warehouse), &broker)
        .await
        .map_err(receive_error)
}

pub(crate) async fn run_production(warehouse: Warehouse) -> io::Result<()> {
    worker(warehouse, organization(warehouse), Intake::Production).await
}

fn organization(warehouse: Warehouse) -> Organization {
    Organization {
        tenant: warehouse.tenant,
        organization: warehouse.organization,
    }
}

pub(crate) enum Role {
    Provision,
    Production,
    Dispatch,
    DispatchRelay,
}

impl Role {
    pub(crate) fn from_arg(arg: &str) -> Option<Self> {
        match arg {
            "execution-provision" => Some(Self::Provision),
            "production-worker" => Some(Self::Production),
            "dispatch-worker" => Some(Self::Dispatch),
            "dispatch-result-relay" => Some(Self::DispatchRelay),
            _ => None,
        }
    }

    pub(crate) async fn run(self, warehouse: Warehouse) -> io::Result<()> {
        let allowed = organization(warehouse);
        match self {
            Self::Provision => {
                let broker = connect("provisioner").await?;
                Intake::Production
                    .provision(allowed, &broker)
                    .await
                    .map_err(receive_error)?;
                Intake::Dispatch
                    .provision(allowed, &broker)
                    .await
                    .map_err(receive_error)
            }
            Self::Production => worker(warehouse, allowed, Intake::Production).await,
            Self::Dispatch => worker(warehouse, allowed, Intake::Dispatch).await,
            Self::DispatchRelay => relay(warehouse, allowed).await,
        }
    }
}

async fn connect(user: &str) -> io::Result<JetStream> {
    let url = preview::required("NATS_URL")?;
    let password = preview::required("NATS_PASSWORD")?;
    if url.contains('@') || password.is_empty() {
        return Err(io::Error::other(
            "Inventory execution requires a broker address and a dedicated password",
        ));
    }
    let options = ConnectOptions::with_user_and_password(user.into(), password)
        .custom_inbox_prefix(format!("_INBOX.{user}"))
        .ignore_discovered_servers()
        .connection_timeout(Duration::from_secs(3));
    timeout(STARTUP_LIMIT, Connection::connect(&url, options))
        .await
        .map_err(|_| receive_error(Failure::BrokerUnavailable))?
        .map(|connection| connection.jetstream(STARTUP_LIMIT))
        .map_err(|_| receive_error(Failure::BrokerUnavailable))
}

async fn store(warehouse: Warehouse, intake: Intake) -> io::Result<Store> {
    let unavailable = || io::Error::other("Inventory execution storage unavailable");
    timeout(STARTUP_LIMIT, async {
        let db = preview::open().await?;
        let store = Store::for_execution(&db, warehouse.id);
        match intake {
            Intake::Production => store.initialize_production_proof().await,
            Intake::Dispatch => store.initialize_dispatch_proof().await,
        }
        .map_err(|_| unavailable())?;
        Ok(store)
    })
    .await
    .map_err(|_| unavailable())?
}

async fn worker(warehouse: Warehouse, allowed: Organization, intake: Intake) -> io::Result<()> {
    let user = match intake {
        Intake::Production => "inventory_production",
        Intake::Dispatch => "inventory_dispatch",
    };
    let broker = connect(user).await?;
    let store = store(warehouse, intake).await?;
    let mut receiver = Receiver::open(&store, allowed, intake, &broker)
        .await
        .map_err(receive_error)?;
    loop {
        if receiver.poll().await.map_err(receive_error)? == Poll::Quarantined {
            tracing::warn!(role = user, "Inventory quarantined a stock delivery");
        }
    }
}

async fn relay(warehouse: Warehouse, allowed: Organization) -> io::Result<()> {
    let broker = connect("inventory_dispatch_relay").await?;
    let store = store(warehouse, Intake::Dispatch).await?;
    loop {
        match store.publish_dispatch_result(allowed, &broker).await {
            Ok(Some(_)) => continue,
            Ok(None) => {}
            Err(error) => {
                let reason = match error {
                    DispatchRelayFailure::Storage => "storage-unavailable",
                    DispatchRelayFailure::InvalidPosting => "invalid-posting",
                    DispatchRelayFailure::NotAcknowledged => "publication-not-acknowledged",
                };
                tracing::warn!(reason, "Inventory dispatch result remains pending");
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}

fn receive_error(failure: Failure) -> io::Error {
    io::Error::other(match failure {
        Failure::InvalidBinding => "Inventory execution durable policy mismatch",
        Failure::BrokerUnavailable => "Inventory execution broker unavailable",
        Failure::QuarantineUnavailable => "Inventory execution quarantine unavailable",
    })
}
