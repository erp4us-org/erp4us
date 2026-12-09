use erp4us_messaging::{ConnectOptions, Connection};
use serde::Deserialize;
use std::{collections::BTreeMap, time::Duration};

#[derive(Deserialize)]
struct Access {
    port: String,
    passwords: BTreeMap<String, String>,
}

pub(crate) async fn connect(role: &str) -> Connection {
    let access: Access =
        serde_json::from_str(&std::env::var("ERP4US_EXACT_BROKER_TEST_ACCESS").unwrap()).unwrap();
    Connection::connect(
        &format!("nats://127.0.0.1:{}", access.port),
        ConnectOptions::with_user_and_password(role.into(), access.passwords[role].clone())
            .custom_inbox_prefix(format!("_INBOX.{role}"))
            .connection_timeout(Duration::from_secs(3)),
    )
    .await
    .expect("disposable exact plan broker")
}
