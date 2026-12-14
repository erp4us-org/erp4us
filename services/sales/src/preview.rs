use crate::{
    domain::{CreateDraft, Draft, from_v1_pieces},
    required,
};
use erp4us_identity::Scope;
use erp4us_messaging::{ConnectOptions, Connection, JetStream};
use std::{env, io, time::Duration};
use tokio::time::timeout;
use uuid::{Uuid, uuid};

pub(crate) const TENANT: Uuid = uuid!("ddcae139-c1e8-47d2-8b48-349cb6f30ce5");
pub(crate) const ORGANIZATION: Uuid = uuid!("3e793fb5-75a7-45f6-8f66-45a58fcec674");
const BROKER_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(crate) enum Execution {
    Legacy,
    Automation,
}

impl Execution {
    pub(crate) fn configured() -> io::Result<Option<Self>> {
        let legacy = env::var("ERP4US_PREVIEW_EXECUTION").as_deref() == Ok("1");
        match env::var("ERP4US_AUTOMATION_DISPATCH_PROOF").as_deref() {
            Err(env::VarError::NotPresent) | Ok("0") => Ok(legacy.then_some(Self::Legacy)),
            Ok("1") if !legacy => Ok(Some(Self::Automation)),
            _ => Err(io::Error::other(
                "Sales Automation dispatch requires an exclusive proof profile",
            )),
        }
    }

    pub(crate) fn organization(self) -> Uuid {
        match self {
            Self::Legacy => ORGANIZATION,
            Self::Automation => uuid!("feb9ba8d-4caa-458d-9f07-fa3aa38e2ea1"),
        }
    }

    pub(crate) fn for_order(tenant: &str, organization: &str) -> Option<Self> {
        [Self::Legacy, Self::Automation]
            .into_iter()
            .find(|profile| {
                tenant == TENANT.to_string() && organization == profile.organization().to_string()
            })
    }

    pub(crate) fn accepts(self, input: &CreateDraft) -> bool {
        let (sku, pieces, _) = self.line();
        input.sku == sku
            && input.product_revision == "A"
            && from_v1_pieces(pieces).is_some_and(|quantity| quantity == input.quantity)
    }

    pub(crate) fn matches_draft(self, draft: &Draft, input: &CreateDraft) -> bool {
        let (_, _, customer) = self.line();
        self.accepts(input) && draft.matches_dispatch_snapshot(input, customer)
    }

    fn line(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Legacy => ("NM-1000", "10", "CUS-ATLAS"),
            Self::Automation => ("NM2-AUT-00002", "3", "NM2-AUT-CUSTOMER-002"),
        }
    }
}

pub(crate) fn dispatcher(execution: Execution) -> io::Result<Scope> {
    let actor = required("ERP4US_SALES_DISPATCHER_ACTOR_ID")?;
    let actor = Uuid::try_parse(&actor)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == actor)
        .ok_or_else(|| io::Error::other("Invalid ERP4US_SALES_DISPATCHER_ACTOR_ID"))?;
    Ok(Scope {
        tenant: TENANT,
        organization: execution.organization(),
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
