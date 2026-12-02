use super::{Client, DB_LIMIT, Uuid, fixture_options};
use erp4us_messaging::{ConnectOptions, Connection, JetStream};
use mongodb::Database;
use serde::Deserialize;
use std::{collections::BTreeMap, num::NonZeroU16, path::PathBuf};
use uuid::uuid;

pub(in crate::store::dispatch::persistence) const TENANT: Uuid =
    uuid!("ddcae139-c1e8-47d2-8b48-349cb6f30ce5");
pub(in crate::store::dispatch::persistence) const ORGANIZATION: Uuid =
    uuid!("3e793fb5-75a7-45f6-8f66-45a58fcec674");

pub(in crate::store::dispatch::persistence) fn confirmation_path() -> PathBuf {
    std::env::var_os("ERP4US_JOINED_DISPATCH_CONFIRMATION_FILE")
        .expect("path for the saved Sales confirmation")
        .into()
}

pub(in crate::store::dispatch::persistence) async fn database() -> Database {
    let uri = std::env::var("SALES_DISPATCH_TEST_MONGO_URI")
        .unwrap_or_else(|_| panic!("missing or invalid Sales test Mongo URI"));
    let options = fixture_options(&uri)
        .await
        .expect("disposable Sales dispatch database");
    assert!(
        options.credential.as_ref().is_some_and(|credential| {
            credential
                .username
                .as_ref()
                .is_some_and(|name| !name.is_empty())
                && credential
                    .password
                    .as_ref()
                    .is_some_and(|password| !password.is_empty())
        }),
        "the joined proof requires an authenticated Sales database connection"
    );
    Client::with_options(options)
        .unwrap_or_else(|_| panic!("invalid Sales fixture client"))
        .default_database()
        .expect("Sales fixture database")
}

#[derive(Deserialize)]
pub(in crate::store::dispatch::persistence) struct BrokerAccess {
    port: String,
    passwords: BTreeMap<String, String>,
}

impl BrokerAccess {
    pub(in crate::store::dispatch::persistence) fn load(roles: &[&str]) -> Self {
        let access: Self = serde_json::from_str(
            &std::env::var("ERP4US_STOCK_BROKER_TEST_ACCESS")
                .unwrap_or_else(|_| panic!("missing or invalid stock broker access")),
        )
        .unwrap_or_else(|_| panic!("invalid stock broker access JSON"));
        assert_eq!(access.passwords.len(), roles.len());
        for role in roles {
            assert!(
                access
                    .passwords
                    .get(*role)
                    .is_some_and(|password| !password.is_empty()),
                "missing fixture credential for {role}"
            );
        }
        access
    }

    pub(in crate::store::dispatch::persistence) async fn connect(&self, role: &str) -> JetStream {
        let port: NonZeroU16 = self.port.parse().expect("loopback fixture broker port");
        Connection::connect(
            &format!("nats://127.0.0.1:{port}"),
            ConnectOptions::with_user_and_password(role.into(), self.passwords[role].clone())
                .custom_inbox_prefix(format!("_INBOX.{role}"))
                .connection_timeout(DB_LIMIT)
                .ignore_discovered_servers()
                .max_reconnects(1),
        )
        .await
        .unwrap_or_else(|_| panic!("cannot connect to fixture broker as {role}"))
        .jetstream(DB_LIMIT)
    }

    pub(in crate::store::dispatch::persistence) fn assert_token_free(&self, body: &[u8]) {
        let body = std::str::from_utf8(body).expect("wire body is UTF-8");
        let lower = body.to_ascii_lowercase();
        for marker in [
            "authorization",
            "bearer ",
            "token",
            "password",
            "mongodb://",
        ] {
            assert!(
                !lower.contains(marker),
                "credential marker in business message"
            );
        }
        for password in self.passwords.values() {
            assert!(
                !body.contains(password),
                "broker credential in business message"
            );
        }
    }
}
