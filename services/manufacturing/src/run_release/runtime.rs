use super::{
    completion::{
        fact::ActorKind,
        store::{Store, relay::Relay},
    },
    http::{self, CompletionActorBinding},
    peer,
    store::READ_LIMIT,
};
use crate::required;
use axum::Router;
use erp4us_identity::{Auth, Scope};
use erp4us_messaging::{ConnectOptions, Connection};
use mongodb::Database;
use std::{io, time::Duration};
use tokio::{signal, time::timeout};
use uuid::Uuid;

const STARTUP_LIMIT: Duration = Duration::from_secs(10);
const CONNECT_LIMIT: Duration = Duration::from_secs(2);
const RELAY_USER: &str = "manufacturing_completion_relay";
const RELAY_INBOX: &str = "_INBOX.manufacturing_completion_relay";
const INVENTORY_PEER: &str = "inventory:8093";

async fn open_store(db: Database) -> io::Result<Store> {
    timeout(STARTUP_LIMIT, Store::open(db))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| io::Error::other("Manufacturing execution storage is unavailable"))
}

fn check_inventory_peer(raw: &str) -> io::Result<()> {
    if raw != INVENTORY_PEER {
        return Err(io::Error::other(
            "ERP4US_INVENTORY_PEER must match the isolated Inventory service",
        ));
    }
    Ok(())
}

fn completer(
    raw: &str,
    (tenant, organization): (Uuid, Uuid),
) -> io::Result<CompletionActorBinding> {
    let actor = Uuid::try_parse(raw)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == raw)
        .ok_or_else(|| io::Error::other("Invalid ERP4US_MFG_COMPLETER_ACTOR_ID"))?;
    Ok(CompletionActorBinding {
        scope: Scope {
            tenant,
            organization,
            actor,
        },
        kind: ActorKind::User,
    })
}

pub(crate) async fn router(db: Database, auth: Auth, scope: (Uuid, Uuid)) -> io::Result<Router> {
    check_inventory_peer(&required("ERP4US_INVENTORY_PEER")?)?;
    let binding = completer(&required("ERP4US_MFG_COMPLETER_ACTOR_ID")?, scope)?;
    let store = open_store(db).await?;
    Ok(http::router(
        store,
        auth,
        scope,
        |request| peer::observe(INVENTORY_PEER, request),
        vec![binding],
    ))
}

pub(crate) async fn completion_relay(
    db: Database,
    (tenant, organization): (Uuid, Uuid),
) -> io::Result<()> {
    let url = required("NATS_URL")?;
    let password = required("NATS_PASSWORD")?;
    if url.contains('@') || password.is_empty() {
        return Err(io::Error::other(
            "Manufacturing relay requires a broker address and a dedicated password",
        ));
    }

    let shutdown = shutdown();
    tokio::pin!(shutdown);
    let (store, broker) = tokio::select! {
        biased;
        result = &mut shutdown => return result,
        result = async {
            let store = open_store(db).await?;
            let broker = timeout(
                READ_LIMIT,
                Connection::connect(
                    &url,
                    ConnectOptions::with_user_and_password(RELAY_USER.into(), password)
                        .custom_inbox_prefix(RELAY_INBOX)
                        .connection_timeout(CONNECT_LIMIT)
                        .max_reconnects(4)
                        .ignore_discovered_servers(),
                ),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| io::Error::other("Could not initialize Manufacturing relay broker"))?;
            Ok::<_, io::Error>((store, broker))
        } => result?,
    };

    let result = tokio::select! {
        biased;
        result = shutdown => result,
        result = async {
            let relay = Relay::open(&store, tenant, organization).await
                .map_err(|_| io::Error::other("Could not initialize Manufacturing completion outbox"))?;
            tracing::info!("Manufacturing completion relay started");
            relay.run(&broker.jetstream(READ_LIMIT)).await
        } => result,
    };
    // A shutdown may interrupt publication before marking it. The next relay
    // recovers the pending record using the original bytes and message ID.
    if !timeout(CONNECT_LIMIT, broker.drain())
        .await
        .is_ok_and(|result| result.is_ok())
    {
        tracing::warn!("Manufacturing relay broker drain incomplete");
    }
    result
}

async fn shutdown() -> io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    signal::ctrl_c().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_release::AUTOMATION_SCOPE;

    #[test]
    fn inventory_peer_is_fixed_to_the_isolated_service() {
        assert!(check_inventory_peer("inventory:8093").is_ok());
        for invalid in [
            "inventory",
            "inventory:8092",
            "127.0.0.1:8093",
            "[::1]:8093",
            "inventory:8093/path",
            "user@inventory:8093",
            "http://inventory:8093",
        ] {
            assert!(check_inventory_peer(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn completer_needs_a_canonical_non_nil_uuid_and_is_attributed_as_user() {
        let id = Uuid::new_v4();
        let binding = completer(&id.to_string(), AUTOMATION_SCOPE).unwrap();
        assert_eq!(binding.scope.actor, id);
        assert_eq!(
            (binding.scope.tenant, binding.scope.organization),
            AUTOMATION_SCOPE
        );
        assert_eq!(binding.kind, ActorKind::User);
        assert!(completer(&id.simple().to_string(), AUTOMATION_SCOPE).is_err());
        assert!(completer(&Uuid::nil().to_string(), AUTOMATION_SCOPE).is_err());
        assert!(completer(" ", AUTOMATION_SCOPE).is_err());
    }
}
