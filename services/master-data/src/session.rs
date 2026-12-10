use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use erp4us_identity::{Auth, Denial};
use serde_json::Value;
use std::{collections::HashMap, ffi::OsStr, fs::File, io, sync::Arc};
use uuid::Uuid;

#[derive(Clone, Default)]
pub(crate) struct DisplayNames(Arc<HashMap<Uuid, String>>);

impl DisplayNames {
    pub(crate) fn load(path: Option<&OsStr>) -> io::Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let file = File::open(path)
            .map_err(|_| io::Error::other("Could not open Master Data session display names"))?;
        let mut names: HashMap<Uuid, String> = serde_json::from_reader(io::BufReader::new(file))
            .map_err(|_| io::Error::other("Invalid Master Data session display names file"))?;
        for name in names.values_mut() {
            let trimmed = name.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > 120
                || Uuid::try_parse(trimmed).is_ok()
                || name.chars().any(|ch| {
                    ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                })
            {
                return Err(io::Error::other("Invalid Master Data session display name"));
            }
            *name = trimmed.to_owned();
        }
        Ok(Self(Arc::new(names)))
    }
}

#[derive(Clone)]
pub(crate) struct Session {
    auth: Auth,
    display_names: DisplayNames,
}

impl Session {
    pub(crate) fn new(auth: Auth, display_names: DisplayNames) -> Self {
        Self {
            auth,
            display_names,
        }
    }
}

pub(crate) async fn read(State(session): State<Session>, headers: HeaderMap) -> Response {
    let mut response = match session.auth.authenticate(&headers) {
        Ok(principal) if session.display_names.0.is_empty() => Json(principal).into_response(),
        // The SDK principal exposes the policy actor ID through its serialized
        // representation. Enrich that response only after SDK authentication.
        Ok(principal) => match serde_json::to_value(principal) {
            Ok(Value::Object(mut body)) => {
                let name = body
                    .get("actor_id")
                    .and_then(Value::as_str)
                    .and_then(|id| Uuid::try_parse(id).ok())
                    .and_then(|id| session.display_names.0.get(&id));
                if let Some(name) = name {
                    body.insert("display_name".into(), Value::String(name.clone()));
                }
                Json(body).into_response()
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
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
