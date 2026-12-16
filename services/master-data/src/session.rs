use crate::{company_profile, store::Store};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use erp4us_identity::{Auth, Denial, Principal};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Number, Value, value::RawValue};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    sync::Arc,
};
use uuid::Uuid;

const MAX_SCOPE_NAMES_BYTES: u64 = 1024 * 1024;
const INVALID_SCOPE_NAMES: &str = "Invalid Master Data session scope names file";
type ScopeNames = HashMap<(Uuid, Uuid), ScopeNameEntry>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeNameEntry {
    tenant_id: Uuid,
    organization_id: Uuid,
    #[serde(default, deserialize_with = "configured_name")]
    tenant_name: Option<String>,
    #[serde(default, deserialize_with = "configured_name")]
    organization_name: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Session {
    auth: Auth,
    display_names: Arc<HashMap<Uuid, String>>,
    scope_names: Arc<ScopeNames>,
}

impl Session {
    pub(crate) fn authenticate(&self, headers: &HeaderMap) -> Result<Arc<Principal>, Denial> {
        self.auth.authenticate(headers)
    }

    pub(crate) fn actor_label(&self, actor: Uuid) -> Option<&str> {
        self.display_names.get(&actor).map(String::as_str)
    }

    pub(crate) fn scope_labels(
        &self,
        tenant: Uuid,
        organization: Uuid,
    ) -> (Option<&str>, Option<&str>) {
        self.scope_names
            .get(&(tenant, organization))
            .map_or((None, None), |entry| {
                (
                    entry.tenant_name.as_deref(),
                    entry.organization_name.as_deref(),
                )
            })
    }

    pub(crate) fn load(
        auth: Auth,
        actor_names_path: Option<&OsStr>,
        scope_names_path: Option<&OsStr>,
    ) -> io::Result<Self> {
        let display_names = match actor_names_path {
            Some(path) => load_display_names(path)?,
            None => HashMap::new(),
        };
        let scope_names = match scope_names_path {
            Some(path) => load_scope_names(path)?,
            None => HashMap::new(),
        };
        Ok(Self {
            auth,
            display_names: Arc::new(display_names),
            scope_names: Arc::new(scope_names),
        })
    }

    /// The grant scopes the names file leaves without a tenant or organization name.
    fn unnamed_scopes(&self, principal: &Principal) -> Vec<(Uuid, Uuid)> {
        let Ok(Value::Object(body)) = serde_json::to_value(principal) else {
            return Vec::new();
        };
        let Some(Value::Array(grants)) = body.get("grants") else {
            return Vec::new();
        };
        grants
            .iter()
            .filter_map(grant_scope)
            .filter(|&(tenant, organization)| {
                let (tenant_name, organization_name) = self.scope_labels(tenant, organization);
                tenant_name.is_none() || organization_name.is_none()
            })
            .collect()
    }

    fn response_for(&self, principal: &Principal, legal_names: &LegalNames) -> Response {
        if self.display_names.is_empty() && self.scope_names.is_empty() && legal_names.is_empty() {
            return Json(principal).into_response();
        }

        // The pinned SDK exposes the verified actor and grants via serialization.
        // Enrich only those grants; the request never supplies lookup keys.
        let Ok(Value::Object(mut body)) = serde_json::to_value(principal) else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let actor_name = body
            .get("actor_id")
            .and_then(json_uuid)
            .and_then(|id| self.actor_label(id));
        if let Some(name) = actor_name {
            body.insert("display_name".into(), Value::String(name.to_owned()));
        }
        let mut enriched = actor_name.is_some();
        if let Some(Value::Array(grants)) = body.get_mut("grants") {
            enriched |= name_grants(grants, &self.scope_names, legal_names);
        }
        if enriched {
            Json(body).into_response()
        } else {
            Json(principal).into_response()
        }
    }
}

/// Company legal names by `(tenant, organization)`, from Master Data's company profiles.
type LegalNames = HashMap<(Uuid, Uuid), String>;

fn grant_scope(grant: &Value) -> Option<(Uuid, Uuid)> {
    grant
        .get("tenant_id")
        .and_then(json_uuid)
        .zip(grant.get("organization_id").and_then(json_uuid))
}

/// Adds `tenant_name` and `organization_name` to each grant. A name from the configured
/// names file wins; otherwise the company profile's legal name names the company.
fn name_grants(grants: &mut [Value], scope_names: &ScopeNames, legal_names: &LegalNames) -> bool {
    let mut enriched = false;
    for grant in grants.iter_mut() {
        let Some(scope) = grant_scope(grant) else {
            continue;
        };
        let Some(grant) = grant.as_object_mut() else {
            continue;
        };
        let configured = scope_names.get(&scope);
        let legal_name = legal_names.get(&scope).and_then(|name| display_name(name));
        let tenant_name = configured
            .and_then(|entry| entry.tenant_name.as_deref())
            .or(legal_name);
        let organization_name = configured
            .and_then(|entry| entry.organization_name.as_deref())
            .or(legal_name);
        if let Some(name) = tenant_name {
            grant.insert("tenant_name".into(), Value::String(name.to_owned()));
        }
        if let Some(name) = organization_name {
            grant.insert("organization_name".into(), Value::String(name.to_owned()));
        }
        enriched |= tenant_name.is_some() || organization_name.is_some();
    }
    enriched
}

fn json_uuid(value: &Value) -> Option<Uuid> {
    Uuid::try_parse(value.as_str()?).ok()
}

pub(crate) fn display_name(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 120
        || Uuid::try_parse(trimmed).is_ok()
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    Some(trimmed)
}

fn load_display_names(path: &OsStr) -> io::Result<HashMap<Uuid, String>> {
    let file = File::open(path)
        .map_err(|_| io::Error::other("Could not open Master Data session display names"))?;
    let mut names: HashMap<Uuid, String> = serde_json::from_reader(io::BufReader::new(file))
        .map_err(|_| io::Error::other("Invalid Master Data session display names file"))?;
    for name in names.values_mut() {
        *name = display_name(name)
            .ok_or_else(|| io::Error::other("Invalid Master Data session display name"))?
            .to_owned();
    }
    Ok(names)
}

fn configured_name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let name = String::deserialize(deserializer)?;
    let name = display_name(&name)
        .ok_or_else(|| serde::de::Error::custom("Invalid session scope name"))?;
    Ok(Some(name.to_owned()))
}

fn load_scope_names(path: &OsStr) -> io::Result<ScopeNames> {
    let file = File::open(path)
        .map_err(|_| io::Error::other("Could not open Master Data session scope names"))?;
    parse_scope_names(file)
}

fn parse_scope_names(reader: impl Read) -> io::Result<ScopeNames> {
    let invalid = || io::Error::other(INVALID_SCOPE_NAMES);
    let mut bytes = Vec::new();
    reader
        .take(MAX_SCOPE_NAMES_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() as u64 > MAX_SCOPE_NAMES_BYTES {
        return Err(invalid());
    }
    let entries: Vec<&RawValue> = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let mut names = HashMap::new();
    for entry in entries {
        // Serde also accepts positional arrays for derived structs by default.
        if !entry.get().starts_with('{') {
            return Err(invalid());
        }
        let entry: ScopeNameEntry = serde_json::from_str(entry.get()).map_err(|_| invalid())?;
        if (entry.tenant_name.is_none() && entry.organization_name.is_none())
            || names
                .insert((entry.tenant_id, entry.organization_id), entry)
                .is_some()
        {
            return Err(invalid());
        }
    }
    Ok(names)
}

pub(crate) async fn read(
    State((session, store)): State<(Session, Store)>,
    headers: HeaderMap,
) -> Response {
    no_store(match session.authenticate(&headers) {
        Ok(principal) => {
            let unnamed = session.unnamed_scopes(&principal);
            // Names are display-only: without them the session still answers.
            let legal_names = company_profile::legal_names(&store, &unnamed)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "Company names unavailable for the session");
                    HashMap::new()
                });
            session.response_for(&principal, &legal_names)
        }
        Err(denial) => session_denial(denial),
    })
}

#[derive(Serialize)]
struct Timing {
    access_token_expires_at: Number,
    sso_idle: Expiry,
    sso_max: Expiry,
    client_idle: Expiry,
    client_max: Expiry,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Expiry {
    Unknown,
}

pub(crate) async fn timing(State(session): State<Session>, headers: HeaderMap) -> Response {
    // The pinned SDK validates signature, issuer, audience, type and exp before
    // we read exp from the same immutable header. This decode grants no authority.
    no_store(match session.authenticate(&headers) {
        Ok(_) => match verified_expiry(&headers) {
            Some(access_token_expires_at) => Json(Timing {
                access_token_expires_at,
                sso_idle: Expiry::Unknown,
                sso_max: Expiry::Unknown,
                client_idle: Expiry::Unknown,
                client_max: Expiry::Unknown,
            })
            .into_response(),
            None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Err(denial) => session_denial(denial),
    })
}

fn verified_expiry(headers: &HeaderMap) -> Option<Number> {
    #[derive(Deserialize)]
    struct Claims {
        exp: Number,
    }
    let (_, token) = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    let claims: Claims = serde_json::from_slice(&payload).ok()?;
    Some(claims.exp)
}

fn session_denial(denial: Denial) -> Response {
    match denial {
        Denial::Unauthenticated => (
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            StatusCode::UNAUTHORIZED,
        )
            .into_response(),
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TENANT: &str = "ddcae139-c1e8-47d2-8b48-349cb6f30ce5";
    const ORGANIZATION: &str = "feb9ba8d-4caa-458d-9f07-fa3aa38e2ea1";

    #[test]
    fn scope_names_allow_empty_configuration_and_independent_unicode_labels() {
        assert!(parse_scope_names("[]".as_bytes()).unwrap().is_empty());
        let input = json!([{
            "tenant_id": TENANT,
            "organization_id": ORGANIZATION,
            "organization_name": format!("  {} ", "界".repeat(120)),
        }])
        .to_string();
        let names = parse_scope_names(input.as_bytes()).unwrap();
        let entry = &names[&(
            Uuid::parse_str(TENANT).unwrap(),
            Uuid::parse_str(ORGANIZATION).unwrap(),
        )];
        assert_eq!(entry.tenant_name, None);
        assert_eq!(entry.organization_name, Some("界".repeat(120)));
    }

    #[test]
    fn scope_names_reject_invalid_entries_with_a_redacted_error() {
        let ids = format!(r#""tenant_id":"{TENANT}","organization_id":"{ORGANIZATION}""#);
        let valid = format!(r#"{{{ids},"tenant_name":"Synthetic private value"}}"#);
        let same_pair = valid.replace(ORGANIZATION, &ORGANIZATION.to_uppercase());
        for invalid in [
            format!("[{valid},{same_pair}]"),
            format!("[{{{ids}}}]"),
            format!(r#"[{{{ids},"tenant_name":"Name","tenant_name":"Duplicate"}}]"#),
            format!(r#"[{{{ids},"tenant_name":"Name","organization_name":null}}]"#),
            format!(r#"[{{{ids},"tenant_name":"Name","display_name":"Private"}}]"#),
            format!(r#"[[ "{TENANT}", "{ORGANIZATION}", "Name", "Company" ]]"#),
            format!("[{}]", valid.replace(TENANT, "invalid-uuid")),
            format!("[{valid}"),
        ] {
            assert_invalid(&invalid);
        }
        for invalid_name in [
            "   ".to_owned(),
            "界".repeat(121),
            TENANT.to_owned(),
            "Private\nName".to_owned(),
            "Private\u{202e}Name".to_owned(),
        ] {
            assert_invalid(
                &json!([{
                    "tenant_id": TENANT,
                    "organization_id": ORGANIZATION,
                    "organization_name": invalid_name,
                }])
                .to_string(),
            );
        }
        assert_invalid(&format!("[]{}", " ".repeat(MAX_SCOPE_NAMES_BYTES as usize)));
    }

    #[test]
    fn company_legal_name_names_grants_the_names_file_leaves_unnamed() {
        let tenant = Uuid::parse_str(TENANT).unwrap();
        let organization = Uuid::parse_str(ORGANIZATION).unwrap();
        let other = Uuid::from_u128(7);
        let grant = |organization: &str| json!({"tenant_id": TENANT, "organization_id": organization, "permissions": []});
        let legal_names = LegalNames::from([
            (
                (tenant, organization),
                " Synthetische Maschinenbau GmbH ".to_owned(),
            ),
            ((tenant, other), "Synthetic\nInvalid".to_owned()),
        ]);

        let mut grants = vec![grant(ORGANIZATION), grant(&other.to_string())];
        assert!(name_grants(&mut grants, &ScopeNames::new(), &legal_names));
        assert_eq!(
            grants[0]["organization_name"],
            "Synthetische Maschinenbau GmbH"
        );
        assert_eq!(grants[0]["tenant_name"], "Synthetische Maschinenbau GmbH");
        assert!(
            grants[1].get("organization_name").is_none(),
            "unsafe names stay out"
        );

        let configured = parse_scope_names(
            json!([{"tenant_id": TENANT, "organization_id": ORGANIZATION,
                    "tenant_name": "Synthetic Group"}])
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let mut grants = vec![grant(ORGANIZATION)];
        assert!(name_grants(&mut grants, &configured, &legal_names));
        assert_eq!(grants[0]["tenant_name"], "Synthetic Group");
        assert_eq!(
            grants[0]["organization_name"],
            "Synthetische Maschinenbau GmbH"
        );

        let mut grants = vec![grant(ORGANIZATION)];
        assert!(!name_grants(
            &mut grants,
            &ScopeNames::new(),
            &LegalNames::new()
        ));
        assert_eq!(grants[0], grant(ORGANIZATION));
    }

    fn assert_invalid(input: &str) {
        let Err(error) = parse_scope_names(input.as_bytes()) else {
            panic!("Invalid session scope name configuration accepted");
        };
        assert_eq!(error.to_string(), INVALID_SCOPE_NAMES);
    }
}
