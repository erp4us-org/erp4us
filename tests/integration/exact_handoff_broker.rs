use erp4us_messaging::{ConnectOptions, Connection};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

#[derive(Deserialize)]
struct Access {
    port_file: PathBuf,
    passwords: BTreeMap<String, String>,
}

pub(crate) async fn connect(role: &str) -> Connection {
    let access: Access =
        serde_json::from_str(&std::env::var("ERP4US_EXACT_BROKER_TEST_ACCESS").unwrap()).unwrap();
    let port = fs::read_to_string(access.port_file).expect("current disposable broker port");
    Connection::connect(
        &format!("nats://127.0.0.1:{port}"),
        ConnectOptions::with_user_and_password(role.into(), access.passwords[role].clone())
            .custom_inbox_prefix(format!("_INBOX.{role}"))
            .connection_timeout(Duration::from_secs(3)),
    )
    .await
    .expect("disposable exact plan broker")
}
