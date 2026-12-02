use crate::required;
use erp4us_identity::Scope;
use erp4us_messaging::{ConnectOptions, Connection, JetStream};
use std::{env, io, time::Duration};
use tokio::time::timeout;
use uuid::{Uuid, uuid};

pub(crate) const TENANT: Uuid = uuid!("ddcae139-c1e8-47d2-8b48-349cb6f30ce5");
pub(crate) const ORGANIZATION: Uuid = uuid!("3e793fb5-75a7-45f6-8f66-45a58fcec674");
const BROKER_LIMIT: Duration = Duration::from_secs(5);

pub(crate) fn enabled() -> bool {
    env::var("ERP4US_PREVIEW_EXECUTION").as_deref() == Ok("1")
}

pub(crate) fn matches_scope(scope: Scope) -> bool {
    scope.tenant == TENANT && scope.organization == ORGANIZATION
}

pub(crate) fn dispatcher() -> io::Result<Scope> {
    let actor = required("ERP4US_SALES_DISPATCHER_ACTOR_ID")?;
    let actor = Uuid::try_parse(&actor)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == actor)
        .ok_or_else(|| io::Error::other("Invalid ERP4US_SALES_DISPATCHER_ACTOR_ID"))?;
    Ok(Scope {
        tenant: TENANT,
        organization: ORGANIZATION,
        actor,
    })
}

pub(crate) async fn connect(user: &str) -> io::Result<JetStream> {
    let url = required("NATS_URL")?;
    let password = required("NATS_PASSWORD")?;
    if url.contains('@') || password.is_empty() {
        return Err(io::Error::other(
            "Sales execution requires a broker address and a dedicated password",
        ));
    }
    let options = ConnectOptions::with_user_and_password(user.into(), password)
        .custom_inbox_prefix(format!("_INBOX.{user}"))
        .ignore_discovered_servers()
        .connection_timeout(Duration::from_secs(3));
    let broker = timeout(BROKER_LIMIT, Connection::connect(&url, options))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| {
            io::Error::other("Could not initialize Sales execution broker connection")
        })?;
    Ok(broker.jetstream(BROKER_LIMIT))
}
