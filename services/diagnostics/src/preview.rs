//! Read-only runtime observations from the optional, operator-owned preview artifact.

use super::{Diagnostics, platform_denial, unix_ms};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use erp4us_identity::{ORGANIZATION_HEADER, TENANT_HEADER};
use ring::{hmac, rand::SystemRandom};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Semaphore;
use uuid::Uuid;

pub(super) const RUNTIME_READ: &str = "platform.runtime.read";
pub(super) const LOGS_READ: &str = "platform.logs.read";
const ARTIFACT_PATH: &str = "/run/erp4us/diagnostics/observation-v1.json";
const ARTIFACT_BYTES: u64 = 5 * 1024 * 1024;
pub(super) const FRESH_MS: u64 = 30_000;
pub(super) const RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
pub(super) const MAX_TIMESTAMP: u64 = 253_402_300_799_999;
pub(super) const PAGE_LIMIT: usize = 100;

pub(super) struct Source {
    project: String,
    path: PathBuf,
    readers: Arc<Semaphore>,
    signing_key: hmac::Key,
}

impl Source {
    pub(super) fn new(project: String) -> io::Result<Self> {
        Self::at_path(project, ARTIFACT_PATH.into())
    }

    pub(super) fn at_path(project: String, path: PathBuf) -> io::Result<Self> {
        if project.is_empty()
            || project.len() > 63
            || matches!(project.as_str(), "erp4us" | "erp4us-preview")
            || !project.bytes().enumerate().all(|(index, byte)| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || (index > 0 && matches!(byte, b'-' | b'_'))
            })
        {
            return Err(io::Error::other("Invalid diagnostics preview project"));
        }
        Ok(Self {
            project,
            path,
            readers: Arc::new(Semaphore::new(2)),
            signing_key: hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
                .map_err(|_| io::Error::other("Cannot initialize diagnostics cursor key"))?,
        })
    }

    pub(super) async fn read<T: Send + 'static>(
        self: &Arc<Self>,
        decode: fn(&[u8], &str) -> Option<T>,
    ) -> Result<Option<T>, StatusCode> {
        let permit = Arc::clone(&self.readers)
            .try_acquire_owned()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let source = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let bytes = read_artifact(&source.path)?;
            decode(&bytes, &source.project)
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }

    fn signed_message(&self, actor: Uuid, scope: &str, payload: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(17 + payload.len() + self.project.len() + scope.len());
        message.extend_from_slice(actor.as_bytes());
        message.extend_from_slice(payload);
        message.extend_from_slice(self.project.as_bytes());
        if !scope.is_empty() {
            message.push(0);
            message.extend_from_slice(scope.as_bytes());
        }
        message
    }

    fn encode_scoped_cursor(&self, actor: Uuid, scope: &str, anchor: Anchor) -> String {
        let mut data = Vec::with_capacity(65);
        data.push(anchor.direction as u8);
        data.extend_from_slice(anchor.generation.as_bytes());
        data.extend_from_slice(&anchor.position.to_be_bytes());
        data.extend_from_slice(&anchor.issued_at.to_be_bytes());
        let tag = hmac::sign(&self.signing_key, &self.signed_message(actor, scope, &data));
        data.extend_from_slice(tag.as_ref());
        URL_SAFE_NO_PAD.encode(data)
    }

    pub(super) fn decode_scoped_cursor(
        &self,
        actor: Uuid,
        scope: &str,
        token: &str,
        now: u64,
    ) -> Result<Anchor, StatusCode> {
        if token.len() != 87 {
            return Err(StatusCode::BAD_REQUEST);
        }
        let bytes: [u8; 65] = URL_SAFE_NO_PAD
            .decode(token)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(StatusCode::BAD_REQUEST)?;
        let (payload, tag) = bytes.split_at(33);
        // A cursor from a prior Diagnostics process has an obsolete signing key.
        hmac::verify(
            &self.signing_key,
            &self.signed_message(actor, scope, payload),
            tag,
        )
        .map_err(|_| StatusCode::GONE)?;
        let direction = match bytes[0] {
            0 => Direction::Before,
            1 => Direction::After,
            _ => return Err(StatusCode::BAD_REQUEST),
        };
        let anchor = Anchor {
            direction,
            generation: Uuid::from_bytes(*bytes[1..17].as_array().ok_or(StatusCode::BAD_REQUEST)?),
            position: u64::from_be_bytes(*bytes[17..25].as_array().ok_or(StatusCode::BAD_REQUEST)?),
            issued_at: u64::from_be_bytes(
                *bytes[25..33].as_array().ok_or(StatusCode::BAD_REQUEST)?,
            ),
        };
        if now
            .checked_sub(anchor.issued_at)
            .is_none_or(|age| age >= RETENTION_MS)
        {
            return Err(StatusCode::GONE);
        }
        Ok(anchor)
    }

    fn decode_cursor(&self, actor: Uuid, token: &str, now: u64) -> Result<Anchor, StatusCode> {
        self.decode_scoped_cursor(actor, "", token, now)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    version: u8,
    project: String,
    observed_at_unix_ms: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    services: Option<Services>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    logs: Option<Window<LogRecord>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Services {
    master_data: RuntimeState,
    manufacturing: RuntimeState,
    article_relay: RuntimeState,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RuntimeState {
    PresentRunning,
    PresentExited,
    Absent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Window<T> {
    pub(super) generation: Uuid,
    pub(super) first: u64,
    pub(super) records: Vec<T>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LogRecord {
    observed_at_unix_ms: u64,
    service: LogService,
    severity: Severity,
    code: Code,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum LogService {
    Manufacturing,
    ArticleRelay,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Code {
    ManufacturingListening,
    PlanReadUnavailable,
    RelayConnected,
    RelayDeliveryDelayed,
}

impl LogRecord {
    fn allowed(&self) -> bool {
        use {Code::*, LogService::*, Severity::*};
        matches!(
            (&self.service, &self.severity, &self.code),
            (Manufacturing, Info, ManufacturingListening)
                | (Manufacturing, Error, PlanReadUnavailable)
                | (ArticleRelay, Info, RelayConnected)
                | (ArticleRelay, Warning, RelayDeliveryDelayed)
        )
    }
}

fn read_artifact(path: &Path) -> Option<Vec<u8>> {
    // The operator owns the mount; the application only reads its fixed regular file.
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > ARTIFACT_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(ARTIFACT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > ARTIFACT_BYTES {
        return None;
    }
    Some(bytes)
}

fn decode_artifact(bytes: &[u8], project: &str) -> Option<Artifact> {
    let artifact: Artifact = serde_json::from_slice(bytes).ok()?;
    (artifact.version == 1
        && artifact.project == project
        && artifact.observed_at_unix_ms <= MAX_TIMESTAMP - FRESH_MS)
        .then_some(artifact)
}

impl Window<LogRecord> {
    fn valid(&self, observed: u64) -> bool {
        !self.generation.is_nil()
            && self.valid_sequence(|record| record.observed_at_unix_ms)
            && self.records.iter().all(|record| {
                record.allowed()
                    && record.observed_at_unix_ms > observed.saturating_sub(RETENTION_MS)
                    && record.observed_at_unix_ms < observed
            })
    }
}

#[derive(Serialize)]
struct RuntimeReport {
    state: &'static str,
    observed_at_unix_ms: Option<u64>,
    expires_at_unix_ms: Option<u64>,
    services: Option<Services>,
}

fn runtime_report(artifact: Option<Artifact>, now: u64) -> RuntimeReport {
    if let Some(artifact) = artifact
        && let Some(services) = artifact.services
        && artifact.observed_at_unix_ms <= now
    {
        let expiration = artifact.observed_at_unix_ms + FRESH_MS;
        let fresh = now < expiration;
        return RuntimeReport {
            state: if fresh { "fresh" } else { "stale" },
            observed_at_unix_ms: Some(artifact.observed_at_unix_ms),
            expires_at_unix_ms: fresh.then_some(expiration),
            services: fresh.then_some(services),
        };
    }
    RuntimeReport {
        state: "unavailable",
        observed_at_unix_ms: None,
        expires_at_unix_ms: None,
        services: None,
    }
}

#[derive(Clone, Copy)]
enum Direction {
    Before = 0,
    After = 1,
}

pub(super) struct Anchor {
    direction: Direction,
    generation: Uuid,
    position: u64,
    issued_at: u64,
}

#[derive(Serialize)]
pub(super) struct LogPage<'a, T> {
    records: &'a [T],
    before_cursor: Option<String>,
    after_cursor: String,
    gap_before: bool,
}

#[derive(Serialize)]
struct LogReport<'a> {
    state: &'static str,
    page: Option<LogPage<'a, LogRecord>>,
}

pub(super) struct CursorContext<'a> {
    pub(super) source: &'a Source,
    pub(super) actor: Uuid,
    pub(super) scope: &'a str,
    pub(super) now: u64,
}

impl<T> Window<T> {
    pub(super) fn valid_sequence(&self, timestamp: impl Fn(&T) -> u64) -> bool {
        self.first.checked_add(self.records.len() as u64).is_some()
            && self.records.is_sorted_by_key(timestamp)
    }

    pub(super) fn scoped_page(
        &self,
        context: CursorContext<'_>,
        anchor: Option<Anchor>,
        limit: usize,
        timestamp: impl Fn(&T) -> u64,
    ) -> Result<LogPage<'_, T>, StatusCode> {
        let CursorContext {
            source,
            actor,
            scope,
            now,
        } = context;
        let floor = self
            .records
            .partition_point(|record| timestamp(record) <= now.saturating_sub(RETENTION_MS));
        let end = self.records.len();
        let (start, stop) = match anchor {
            None => (end.saturating_sub(limit).max(floor), end),
            Some(anchor) => {
                let position = anchor
                    .position
                    .checked_sub(self.first)
                    .and_then(|pos| usize::try_from(pos).ok())
                    .filter(|&pos| pos >= floor && pos <= end)
                    .filter(|_| anchor.generation == self.generation)
                    .ok_or(StatusCode::GONE)?;
                match anchor.direction {
                    Direction::Before if position > floor => {
                        (position.saturating_sub(limit).max(floor), position)
                    }
                    Direction::Before => return Err(StatusCode::GONE),
                    Direction::After => (position, (position + limit).min(end)),
                }
            }
        };
        let cursor = |direction, position| {
            source.encode_scoped_cursor(
                actor,
                scope,
                Anchor {
                    direction,
                    generation: self.generation,
                    position: self.first + position as u64,
                    issued_at: now,
                },
            )
        };
        Ok(LogPage {
            records: &self.records[start..stop],
            before_cursor: (start > floor).then(|| cursor(Direction::Before, start)),
            after_cursor: cursor(Direction::After, stop),
            gap_before: start == floor,
        })
    }
}

impl Window<LogRecord> {
    fn page(
        &self,
        source: &Source,
        actor: Uuid,
        anchor: Option<Anchor>,
        limit: usize,
        now: u64,
    ) -> Result<LogPage<'_, LogRecord>, StatusCode> {
        self.scoped_page(
            CursorContext {
                source,
                actor,
                scope: "",
                now,
            },
            anchor,
            limit,
            |record| record.observed_at_unix_ms,
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

pub(super) fn no_store(response: Response) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

pub(super) fn has_scope(headers: &HeaderMap) -> bool {
    headers.contains_key(TENANT_HEADER) || headers.contains_key(ORGANIZATION_HEADER)
}

pub(super) async fn runtime(
    State(state): State<Diagnostics>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let response = match state.auth.authorize_platform(&headers, RUNTIME_READ) {
        Err(denial) => platform_denial(denial),
        Ok(()) if uri.query().is_some() || has_scope(&headers) => {
            StatusCode::BAD_REQUEST.into_response()
        }
        Ok(()) => match read(state.preview.as_ref()).await {
            Ok(artifact) => Json(runtime_report(artifact, unix_ms().unwrap_or(0))).into_response(),
            Err(status) => status.into_response(),
        },
    };
    no_store(response)
}

pub(super) async fn logs(
    State(state): State<Diagnostics>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let response = match state.auth.platform_actor(&headers, LOGS_READ) {
        Err(denial) => platform_denial(denial),
        Ok(_) if has_scope(&headers) => StatusCode::BAD_REQUEST.into_response(),
        Ok(actor) => match logs_response(state.preview.as_ref(), actor, &uri).await {
            Ok(response) => response,
            Err(status) => status.into_response(),
        },
    };
    no_store(response)
}

async fn logs_response(
    source: Option<&Arc<Source>>,
    actor: Uuid,
    uri: &Uri,
) -> Result<Response, StatusCode> {
    if uri.query().is_some_and(|query| query.len() > 512) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let Query(query) = Query::<LogQuery>::try_from_uri(uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    let limit = query.limit.unwrap_or(PAGE_LIMIT);
    if !(1..=PAGE_LIMIT).contains(&limit) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let artifact = read(source).await?;
    let now = unix_ms().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let anchor = match (query.cursor, source) {
        (Some(token), Some(source)) => Some(source.decode_cursor(actor, &token, now)?),
        (Some(_), None) => return Err(StatusCode::GONE),
        (None, _) => None,
    };
    let page = match (artifact, source) {
        (Some(artifact), Some(source))
            if artifact.services.is_some()
                && now
                    .checked_sub(artifact.observed_at_unix_ms)
                    .is_some_and(|age| age < FRESH_MS) =>
        {
            if let Some(window) = artifact.logs
                && window.valid(artifact.observed_at_unix_ms)
            {
                let page = window.page(source, actor, anchor, limit, now)?;
                return Ok(Json(LogReport {
                    state: "available",
                    page: Some(page),
                })
                .into_response());
            }
            None
        }
        _ => None,
    };
    Ok(Json(LogReport {
        state: "unavailable",
        page,
    })
    .into_response())
}

async fn read(source: Option<&Arc<Source>>) -> Result<Option<Artifact>, StatusCode> {
    match source {
        Some(source) => source.read(decode_artifact).await,
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::uuid;

    const PROJECT: &str = "erp4us-diagnostics-test";
    const ACTOR: Uuid = uuid!("7ca82604-3f79-4718-bf3d-d6f5f2eb65a4");
    const GENERATION: Uuid = uuid!("9d091fa2-a7f0-4044-b4f3-a56469b6b148");
    const NOW: u64 = 1_800_000_000_000;

    #[test]
    fn only_a_current_complete_scan_can_show_absent_or_exited() {
        let mut value = json!({
            "version": 1,
            "project": PROJECT,
            "observed_at_unix_ms": NOW,
            "services": {
                "master-data": "present_running",
                "manufacturing": "present_exited",
                "article-relay": "absent"
            },
            "logs": null
        });
        let read = |value: &serde_json::Value| {
            decode_artifact(&serde_json::to_vec(value).unwrap(), PROJECT)
        };
        let report = runtime_report(read(&value), NOW);
        assert_eq!(report.state, "fresh");
        assert_eq!(
            serde_json::to_value(report.services).unwrap(),
            value["services"]
        );
        let stale = runtime_report(read(&value), NOW + FRESH_MS);
        assert_eq!(stale.state, "stale");
        assert!(stale.services.is_none());
        assert!(stale.expires_at_unix_ms.is_none());
        assert_eq!(stale.observed_at_unix_ms, Some(NOW));
        assert_eq!(runtime_report(read(&value), NOW - 1).state, "unavailable");

        value["project"] = json!("foreign");
        assert!(read(&value).is_none());
        value["project"] = json!(PROJECT);
        value.as_object_mut().unwrap().remove("logs");
        assert!(read(&value).is_none());
        value["logs"] = serde_json::Value::Null;
        value["services"]["manufacturing"] = json!("paused");
        assert!(read(&value).is_none());
        value["services"] = serde_json::Value::Null;
        let unavailable = runtime_report(read(&value), NOW);
        assert_eq!(unavailable.state, "unavailable");
        assert!(unavailable.services.is_none());
        assert!(unavailable.observed_at_unix_ms.is_none());
    }

    fn entry(offset: u64) -> LogRecord {
        LogRecord {
            observed_at_unix_ms: NOW - 1000 + offset,
            service: LogService::Manufacturing,
            severity: Severity::Info,
            code: Code::ManufacturingListening,
        }
    }

    #[test]
    fn bounded_pages_continue_in_order_and_disclose_gaps() {
        let source = Source::new(PROJECT.into()).unwrap();
        let mut window = Window {
            first: 500,
            generation: GENERATION,
            records: (0..205).map(entry).collect(),
        };
        assert!(window.valid(NOW));
        let latest = window.page(&source, ACTOR, None, 100, NOW).unwrap();
        assert_eq!(latest.records.len(), 100);
        assert_eq!(latest.records[0].observed_at_unix_ms, NOW - 895);
        assert!(!latest.gap_before);
        let prior = source
            .decode_cursor(ACTOR, latest.before_cursor.as_ref().unwrap(), NOW)
            .unwrap();
        let after = latest.after_cursor;
        let older = window.page(&source, ACTOR, Some(prior), 100, NOW).unwrap();
        assert_eq!(older.records.len(), 100);
        assert_eq!(older.records[0].observed_at_unix_ms, NOW - 995);
        let prior = source
            .decode_cursor(ACTOR, older.before_cursor.as_ref().unwrap(), NOW)
            .unwrap();
        let oldest = window.page(&source, ACTOR, Some(prior), 100, NOW).unwrap();
        assert_eq!(oldest.records.len(), 5);
        assert!(oldest.gap_before);
        assert!(oldest.before_cursor.is_none());
        let first = source
            .decode_cursor(ACTOR, &oldest.after_cursor, NOW)
            .unwrap();

        window.records.extend((205..210).map(entry));
        let anchor = source.decode_cursor(ACTOR, &after, NOW).unwrap();
        let next = window.page(&source, ACTOR, Some(anchor), 2, NOW).unwrap();
        assert_eq!(next.records.len(), 2);
        assert_eq!(next.records[0].observed_at_unix_ms, NOW - 795);
        let anchor = source
            .decode_cursor(ACTOR, &next.after_cursor, NOW)
            .unwrap();
        let rest = window.page(&source, ACTOR, Some(anchor), 100, NOW).unwrap();
        assert_eq!(rest.records.len(), 3);

        window.first += 6;
        drop(window.records.drain(..6));
        assert!(matches!(
            window.page(&source, ACTOR, Some(first), 100, NOW),
            Err(StatusCode::GONE)
        ));
        let anchor = source.decode_cursor(ACTOR, &after, NOW).unwrap();
        window.generation = ACTOR;
        assert!(matches!(
            window.page(&source, ACTOR, Some(anchor), 100, NOW),
            Err(StatusCode::GONE)
        ));
    }

    #[test]
    fn cursor_is_bound_to_verified_actor_scope_expiry_and_signature() {
        let source = Source::new(PROJECT.into()).unwrap();
        let token = source.encode_scoped_cursor(
            ACTOR,
            "",
            Anchor {
                direction: Direction::After,
                generation: GENERATION,
                position: 11,
                issued_at: NOW,
            },
        );
        assert_eq!(
            source
                .decode_cursor(ACTOR, &token, NOW + 1)
                .unwrap()
                .position,
            11
        );
        assert!(matches!(
            source.decode_cursor(GENERATION, &token, NOW),
            Err(StatusCode::GONE)
        ));
        assert!(matches!(
            source.decode_cursor(ACTOR, &token, NOW + RETENTION_MS),
            Err(StatusCode::GONE)
        ));
        let mut other_project = Source::new(PROJECT.into()).unwrap();
        other_project.project = "another-project".into();
        other_project.signing_key = source.signing_key.clone();
        assert!(matches!(
            other_project.decode_cursor(ACTOR, &token, NOW),
            Err(StatusCode::GONE)
        ));
        let mut tampered = token.into_bytes();
        tampered[10] = if tampered[10] == b'A' { b'B' } else { b'A' };
        assert!(matches!(
            source.decode_cursor(ACTOR, std::str::from_utf8(&tampered).unwrap(), NOW),
            Err(StatusCode::GONE)
        ));
    }

    #[test]
    fn artifact_rejects_incidental_fields_and_log_code_mismatches() {
        let mut record = serde_json::to_value(entry(0)).unwrap();
        record["payload"] = json!("synthetic-fixture-payload-122");
        assert!(serde_json::from_value::<LogRecord>(record).is_err());
        let mut entry = entry(0);
        entry.service = LogService::ArticleRelay;
        let window = Window {
            first: 0,
            generation: GENERATION,
            records: vec![entry],
        };
        assert!(!window.valid(NOW));
    }
}
