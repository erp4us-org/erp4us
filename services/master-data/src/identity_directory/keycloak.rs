use axum::{
    body::Bytes,
    http::{HeaderValue, Method, Request, StatusCode, header},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde::{Deserialize, de::DeserializeOwned};
use std::{io, sync::Arc, time::Duration};
use url::Url;
use uuid::Uuid;

const MAX_REPLY_BYTES: usize = 64 * 1024;
const REQUEST_DEADLINE: Duration = Duration::from_secs(2);

pub(super) struct Keycloak {
    token_url: Url,
    users_url: Url,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    token_form: Bytes,
}

#[derive(Debug)]
pub(super) struct Unavailable;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Account {
    id: Uuid,
    pub(super) enabled: bool,
    pub(super) first_name: Option<String>,
    pub(super) last_name: Option<String>,
}

impl Keycloak {
    pub(super) fn new(issuer: &str, client_id: &str, secret: &str) -> io::Result<Self> {
        let (token_url, users_url) = endpoints(issuer)
            .ok_or_else(|| io::Error::other("Invalid Keycloak directory issuer"))?;
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(Arc::new(
                tokio_rustls::rustls::crypto::ring::default_provider(),
            ))
            .map_err(|_| io::Error::other("Could not load Keycloak directory TLS roots"))?
            .https_only()
            .enable_http1()
            .build();
        let client = Client::builder(TokioExecutor::new())
            .pool_max_idle_per_host(8)
            .build(connector);
        let token_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "client_credentials")
            .append_pair("client_id", client_id)
            .append_pair("client_secret", secret)
            .finish();
        Ok(Self {
            token_url,
            users_url,
            client,
            token_form: Bytes::from(token_form),
        })
    }

    pub(super) async fn authenticate(&self) -> Result<HeaderValue, Unavailable> {
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
        }
        let request = Request::builder()
            .method(Method::POST)
            .uri(self.token_url.as_str())
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Full::new(self.token_form.clone()))
            .map_err(|_| Unavailable)?;
        let (status, token) = self.send::<Token>(request).await?;
        let Some(token) = token.filter(|_| status == StatusCode::OK) else {
            return Err(Unavailable);
        };
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", token.access_token))
            .map_err(|_| Unavailable)?;
        bearer.set_sensitive(true);
        Ok(bearer)
    }

    pub(super) async fn account(
        &self,
        subject: Uuid,
        bearer: HeaderValue,
    ) -> Result<Option<Account>, Unavailable> {
        let mut url = self.users_url.clone();
        url.path_segments_mut()
            .map_err(|_| Unavailable)?
            .push(&subject.to_string());
        let request = Request::get(url.as_str())
            .header(header::AUTHORIZATION, bearer)
            .body(Full::default())
            .map_err(|_| Unavailable)?;
        match self.send::<Account>(request).await? {
            (StatusCode::OK, Some(account)) if account.id == subject => Ok(Some(account)),
            (StatusCode::NOT_FOUND, _) => Ok(None),
            _ => Err(Unavailable),
        }
    }

    async fn send<T: DeserializeOwned>(
        &self,
        mut request: Request<Full<Bytes>>,
    ) -> Result<(StatusCode, Option<T>), Unavailable> {
        request
            .headers_mut()
            .insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        tokio::time::timeout(REQUEST_DEADLINE, async {
            let response = self
                .client
                .request(request)
                .await
                .map_err(|_| Unavailable)?;
            let status = response.status();
            if status != StatusCode::OK {
                return Ok((status, None));
            }
            let bytes = Limited::new(response.into_body(), MAX_REPLY_BYTES)
                .collect()
                .await
                .map_err(|_| Unavailable)?
                .to_bytes();
            let body = serde_json::from_slice(&bytes).map_err(|_| Unavailable)?;
            Ok((status, Some(body)))
        })
        .await
        .map_err(|_| Unavailable)?
    }
}

fn endpoints(issuer: &str) -> Option<(Url, Url)> {
    let mut issuer = Url::parse(issuer).ok()?;
    if issuer.scheme() != "https"
        || issuer.query().is_some()
        || issuer.fragment().is_some()
        || !issuer.username().is_empty()
        || issuer.password().is_some()
    {
        return None;
    }
    let (prefix, realm) = issuer.path().rsplit_once("/realms/")?;
    if realm.is_empty()
        || !realm
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    let admin_path = format!("{prefix}/admin/realms/{realm}/users");
    let mut token_url = issuer.clone();
    token_url
        .path_segments_mut()
        .ok()?
        .extend(["protocol", "openid-connect", "token"]);
    issuer.set_path(&admin_path);
    Some((token_url, issuer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycloak_urls_stay_in_the_configured_https_realm() {
        let (token, users) =
            endpoints("https://sso.example.invalid:9443/auth/realms/work-space").unwrap();
        assert_eq!(
            token.as_str(),
            "https://sso.example.invalid:9443/auth/realms/work-space/protocol/openid-connect/token"
        );
        assert_eq!(
            users.as_str(),
            "https://sso.example.invalid:9443/auth/admin/realms/work-space/users"
        );
        for invalid in [
            "http://sso.example.invalid/realms/work",
            "https://user@sso.example.invalid/realms/work",
            "https://sso.example.invalid/realms/work/extra",
            "https://sso.example.invalid/realms/work%2fother",
            "https://sso.example.invalid/realms/work?x=1",
            "https://sso.example.invalid/realms/",
        ] {
            assert!(endpoints(invalid).is_none());
        }
    }
}
