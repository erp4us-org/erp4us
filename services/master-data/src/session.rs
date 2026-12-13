use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use erp4us_identity::{Auth, Denial, Principal};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::{collections::HashMap, ffi::OsStr, fs::File, io, io::Read, sync::Arc};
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

    fn response_for(&self, principal: &Principal) -> Response {
        if self.display_names.is_empty() && self.scope_names.is_empty() {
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
            .and_then(|id| self.display_names.get(&id));
        if let Some(name) = actor_name {
            body.insert("display_name".into(), Value::String(name.clone()));
        }
        let mut enriched = actor_name.is_some();
        if let Some(Value::Array(grants)) = body.get_mut("grants") {
            for grant in grants.iter_mut().filter_map(Value::as_object_mut) {
                let pair = grant
                    .get("tenant_id")
                    .and_then(json_uuid)
                    .zip(grant.get("organization_id").and_then(json_uuid));
                if let Some(names) = pair.and_then(|pair| self.scope_names.get(&pair)) {
                    if let Some(name) = &names.tenant_name {
                        grant.insert("tenant_name".into(), Value::String(name.clone()));
                    }
                    if let Some(name) = &names.organization_name {
                        grant.insert("organization_name".into(), Value::String(name.clone()));
                    }
                    enriched = true;
                }
            }
        }
        if enriched {
            Json(body).into_response()
        } else {
            Json(principal).into_response()
        }
    }
}

fn json_uuid(value: &Value) -> Option<Uuid> {
    Uuid::try_parse(value.as_str()?).ok()
}

fn display_name(name: &str) -> Option<&str> {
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
    display_name(&name)
        .map(|name| Some(name.to_owned()))
        .ok_or_else(|| serde::de::Error::custom("Invalid session scope name"))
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
    let entries: Vec<ScopeNameEntry> = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let mut names = HashMap::new();
    for entry in entries {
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

pub(crate) async fn read(State(session): State<Session>, headers: HeaderMap) -> Response {
    let mut response = match session.auth.authenticate(&headers) {
        Ok(principal) => session.response_for(principal),
        Err(Denial::Unauthenticated) => (
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            StatusCode::UNAUTHORIZED,
        )
            .into_response(),
        Err(_) => StatusCode::FORBIDDEN.into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
