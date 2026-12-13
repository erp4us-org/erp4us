//! Authorize business references through each owner's scoped APIs.
//!
//! A client-supplied `{kind, id}` is only a claim. Documents asks the owner of
//! that kind to read the record with the caller's own credentials and scope; an
//! read never confers attach permission. Without a configured attach check,
//! the owner can only authorize reads.
use crate::model::Entity;
use axum::http::{HeaderMap, StatusCode, header};
use erp4us_identity::Scope;
use http_body_util::Empty;
use hyper::{Request, body::Bytes};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::{collections::BTreeMap, io, time::Duration};
use tokio::{net::TcpStream, task::JoinSet, time::timeout};

const OWNER_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Allowed,
    /// The owner denies or does not know the record; callers must not tell which.
    Hidden,
    Unavailable,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Owner {
    host: String,
    port: u16,
    path: String,
    #[serde(default)]
    attach_path: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Owners {
    by_kind: BTreeMap<String, Owner>,
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn valid_path(path: &str) -> bool {
    path.starts_with("/v1/")
        && path.matches("{id}").count() == 1
        && path
            .replace("{id}", "")
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_".contains(&b))
}

impl Owners {
    pub(crate) fn parse(json: &str) -> io::Result<Self> {
        let by_kind: BTreeMap<String, Owner> = serde_json::from_str(json)
            .map_err(|_| io::Error::other("Invalid Documents entity owner configuration"))?;
        for (kind, owner) in &by_kind {
            if !crate::model::valid_kind(kind)
                || !valid_host(&owner.host)
                || owner.port == 0
                || !valid_path(&owner.path)
                || owner
                    .attach_path
                    .as_ref()
                    .is_some_and(|path| !valid_path(path) || path == &owner.path)
            {
                return Err(io::Error::other(
                    "Invalid Documents entity owner configuration",
                ));
            }
        }
        Ok(Self { by_kind })
    }

    pub(crate) fn from_env() -> io::Result<Self> {
        let Ok(path) = std::env::var("DOCUMENTS_ENTITY_OWNERS") else {
            return Ok(Self {
                by_kind: BTreeMap::new(),
            });
        };
        let json = std::fs::read_to_string(path)
            .map_err(|_| io::Error::other("Cannot read the Documents entity owner file"))?;
        Self::parse(&json)
    }

    pub(crate) fn knows(&self, kind: &str) -> bool {
        self.by_kind.contains_key(kind)
    }

    pub(crate) async fn authorize(
        &self,
        headers: &HeaderMap,
        scope: Scope,
        entity: &Entity,
    ) -> Verdict {
        self.check(headers, scope, entity, false).await
    }

    async fn check(
        &self,
        headers: &HeaderMap,
        scope: Scope,
        entity: &Entity,
        attach: bool,
    ) -> Verdict {
        let Some(owner) = self.by_kind.get(&entity.kind) else {
            return Verdict::Hidden;
        };
        let Some(path) = (if attach {
            owner.attach_path.as_deref()
        } else {
            Some(owner.path.as_str())
        }) else {
            return Verdict::Hidden;
        };
        let path = path.replace("{id}", &entity.id.to_string());
        match read_status(&owner.host, owner.port, &path, headers, scope).await {
            Some(StatusCode::OK) if !attach => Verdict::Allowed,
            Some(StatusCode::NO_CONTENT) if attach => Verdict::Allowed,
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => {
                Verdict::Hidden
            }
            _ => Verdict::Unavailable,
        }
    }

    pub(crate) async fn can_attach(
        &self,
        headers: &HeaderMap,
        scope: Scope,
        entity: &Entity,
    ) -> Verdict {
        match self.authorize(headers, scope, entity).await {
            Verdict::Allowed => self.check(headers, scope, entity, true).await,
            other => other,
        }
    }

    pub(crate) async fn all_allowed(
        &self,
        headers: &HeaderMap,
        scope: Scope,
        entities: &[Entity],
        attach: bool,
    ) -> Verdict {
        if entities.is_empty() {
            return Verdict::Hidden;
        }
        let mut tasks = JoinSet::new();
        for entity in entities {
            let (owners, headers, entity) = (self.clone(), headers.clone(), entity.clone());
            tasks.spawn(async move {
                if attach {
                    owners.can_attach(&headers, scope, &entity).await
                } else {
                    owners.authorize(&headers, scope, &entity).await
                }
            });
        }
        let mut verdict = Verdict::Allowed;
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Verdict::Allowed) => {}
                Ok(Verdict::Hidden) => return Verdict::Hidden,
                _ => verdict = Verdict::Unavailable,
            }
        }
        verdict
    }
}

async fn read_status(
    host: &str,
    port: u16,
    path: &str,
    headers: &HeaderMap,
    scope: Scope,
) -> Option<StatusCode> {
    let bearer = headers.get(header::AUTHORIZATION)?;
    let request = Request::get(path)
        .header(header::HOST, host)
        .header(header::CONNECTION, "close")
        .header(header::AUTHORIZATION, bearer)
        .header("X-Erp4us-Tenant", scope.tenant.to_string())
        .header("X-Erp4us-Organization", scope.organization.to_string())
        .body(Empty::<Bytes>::new())
        .ok()?;
    timeout(OWNER_TIMEOUT, async move {
        let socket = TcpStream::connect((host, port)).await.ok()?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
            .await
            .ok()?;
        let mut task = JoinSet::new();
        task.spawn(connection);
        // The status alone is the verdict: no redirects and no body is read.
        let response = sender.send_request(request).await.ok()?;
        Some(response.status())
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_well_formed_owner_configuration() {
        let ok = r#"{"article":{"host":"master-data","port":8080,"path":"/v1/articles/{id}"}}"#;
        let owners = Owners::parse(ok).expect("valid");
        assert!(owners.knows("article") && !owners.knows("order"));
        for bad in [
            r#"{"Article":{"host":"h","port":1,"path":"/v1/a/{id}"}}"#,
            r#"{"article":{"host":"h/x","port":1,"path":"/v1/a/{id}"}}"#,
            r#"{"article":{"host":"h","port":1,"path":"/v1/a/"}}"#,
            r#"{"article":{"host":"h","port":1,"path":"/other/{id}"}}"#,
            r#"{"article":{"host":"h","port":1,"path":"/v1/{id}/{id}"}}"#,
            r#"{"article":{"host":"h","port":1,"path":"/v1/a/{id}?x=1"}}"#,
            r#"{"article":{"host":"h","port":1,"path":"/v1/a/{id}","extra":1}}"#,
            r#"{"article":{"host":"h","port":1,"path":"/v1/a/{id}","attach_path":"/v1/a/{id}"}}"#,
            r#"{"article":{"host":"h","port":1,"path":"/v1/a/{id}","attach_path":"/v1/a/{id}?attach"}}"#,
            "not json",
        ] {
            assert!(Owners::parse(bad).is_err(), "{bad}");
        }
    }
}
