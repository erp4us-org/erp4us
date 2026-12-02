//! HTTP boundary for the production-run contracts.

use super::{
    Intent, Item, MAX_PIECES, Observation, ReadinessFailure, Reject, RunKey, completion,
    completion::{Completion, Measured, fact::ActorKind, store as completed},
    store,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State, rejection::PathRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use erp4us_identity::{Auth, Denial, ORGANIZATION_HEADER, Scope, TENANT_HEADER};
use mongodb::bson::DateTime;
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const RELEASE: &str =
    "/v1/manufacturing/orders/{order_id}/lines/{line_id}/production-runs/{sku}/{revision}/release";
const COMPLETION: &str = "/v1/manufacturing/orders/{order_id}/lines/{line_id}/production-runs/{sku}/{revision}/completion";
const RUN_READ: &str = "manufacturing.production-run.read";
const RUN_RELEASE: &str = "manufacturing.production-run.release";
const RUN_COMPLETE: &str = "manufacturing.production-run.complete";
const RELEASE_BODY_LIMIT: usize = 1024;
const COMPLETION_BODY_LIMIT: usize = 7 * 1024;
const OBSERVATION_LIMIT: Duration = Duration::from_secs(5);
const BAD_REQUEST: StatusCode = StatusCode::BAD_REQUEST;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

/// A trusted adapter must forward the bearer only to the configured Inventory
/// owner and verify the reply before constructing an observation. The store
/// invokes it only when there is no recoverable release.
pub(super) struct ReadinessRequest {
    pub(super) authorization: HeaderValue,
    pub(super) scope: Scope,
    pub(super) run: RunKey,
}

type ObservationFuture =
    Pin<Box<dyn Future<Output = Result<Observation, ReadinessFailure>> + Send>>;
type Observe = dyn Fn(ReadinessRequest) -> ObservationFuture + Send + Sync;

/// Reviewed operator binding, keyed by the actor and both verified scope IDs.
/// It supplies attribution only, independently of the operation grants.
pub(super) struct CompletionActorBinding {
    pub(super) scope: Scope,
    pub(super) kind: ActorKind,
}

struct Api<S> {
    store: S,
    auth: Auth,
    allowed_scope: (Uuid, Uuid),
    observe: Box<Observe>,
    completion_actors: Vec<CompletionActorBinding>,
}

pub(super) fn router<F>(
    store: completed::Store,
    auth: Auth,
    allowed_scope: (Uuid, Uuid),
    observe: impl Fn(ReadinessRequest) -> F + Send + Sync + 'static,
    completion_actors: Vec<CompletionActorBinding>,
) -> Router
where
    F: Future<Output = Result<Observation, ReadinessFailure>> + Send + 'static,
{
    routes(Api {
        store,
        auth,
        allowed_scope,
        observe: Box::new(move |request| Box::pin(observe(request))),
        completion_actors,
    })
}

fn routes<S: Records>(api: Api<S>) -> Router {
    Router::new()
        .route(
            RELEASE,
            get(get_release::<S>)
                .post(post_release::<S>)
                .layer(DefaultBodyLimit::max(RELEASE_BODY_LIMIT)),
        )
        .route(
            COMPLETION,
            get(get_completion::<S>)
                .post(post_completion::<S>)
                .layer(DefaultBodyLimit::max(COMPLETION_BODY_LIMIT)),
        )
        .layer(middleware::from_fn(private_response))
        .with_state(Arc::new(api))
}

async fn private_response(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if response.status() == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}

/// Keep the router contract testable without replacing the owner decisions or
/// relying on a database for HTTP request validation.
trait Records: Send + Sync + 'static {
    fn release(
        &self,
        run: &RunKey,
    ) -> impl Future<Output = Result<Option<store::Saved>, store::Failure>> + Send;

    fn establish(
        &self,
        intent: Intent,
        observe: impl Future<Output = Result<Observation, store::Failure>> + Send,
    ) -> impl Future<Output = Result<store::Outcome, store::Failure>> + Send;

    fn completion(
        &self,
        run: &RunKey,
    ) -> impl Future<Output = Result<Option<completed::Saved>, completed::Failure>> + Send;

    fn record(
        &self,
        command: Completion,
        kind: ActorKind,
    ) -> impl Future<Output = Result<completed::Outcome, completed::Failure>> + Send;
}

impl Records for completed::Store {
    async fn release(&self, run: &RunKey) -> Result<Option<store::Saved>, store::Failure> {
        self.releases.instructions(run).await
    }

    async fn establish(
        &self,
        intent: Intent,
        observe: impl Future<Output = Result<Observation, store::Failure>> + Send,
    ) -> Result<store::Outcome, store::Failure> {
        self.releases
            .establish(intent, async move || observe.await)
            .await
    }

    async fn completion(
        &self,
        run: &RunKey,
    ) -> Result<Option<completed::Saved>, completed::Failure> {
        self.by_run(run).await
    }

    async fn record(
        &self,
        command: Completion,
        kind: ActorKind,
    ) -> Result<completed::Outcome, completed::Failure> {
        self.record(command, kind).await
    }
}

#[derive(Deserialize)]
struct RunPath {
    order_id: String,
    line_id: String,
    sku: String,
    revision: String,
}

impl RunPath {
    fn run(self, scope: Scope) -> Result<RunKey, Rejection> {
        let assembly = Item {
            sku: self.sku,
            revision: Some(self.revision),
        };
        RunKey::verified(scope, id(&self.order_id)?, id(&self.line_id)?, assembly)
            .map_err(|_| BAD_REQUEST.into())
    }
}

fn id(raw: &str) -> Result<Uuid, Rejection> {
    Uuid::try_parse(raw)
        .ok()
        .filter(|parsed| !parsed.is_nil() && parsed.to_string() == raw)
        .ok_or(BAD_REQUEST.into())
}

fn scope_id(headers: &HeaderMap, name: &str) -> Result<Uuid, Rejection> {
    let mut values = headers.get_all(name).iter();
    match (
        values.next().and_then(|value| value.to_str().ok()),
        values.next(),
    ) {
        (Some(raw), None) => id(raw),
        _ => Err(BAD_REQUEST.into()),
    }
}

impl<S> Api<S> {
    fn authorize(&self, headers: &HeaderMap, operation: Option<&str>) -> Result<Scope, Rejection> {
        let read = self.auth.authorize(headers, RUN_READ);
        if matches!(read, Err(Denial::Unauthenticated)) {
            return Err(StatusCode::UNAUTHORIZED.into());
        }
        let tenant = scope_id(headers, TENANT_HEADER)?;
        let organization = scope_id(headers, ORGANIZATION_HEADER)?;
        let scope = read.map_err(auth_status)?;
        if (scope.tenant, scope.organization) != (tenant, organization)
            || (tenant, organization) != self.allowed_scope
            || scope.actor.is_nil()
        {
            return Err(StatusCode::FORBIDDEN.into());
        }
        if let Some(permission) = operation {
            self.auth
                .authorize(headers, permission)
                .map_err(auth_status)?;
        }
        Ok(scope)
    }
}

fn auth_status(denial: Denial) -> StatusCode {
    match denial {
        Denial::Unauthenticated => StatusCode::UNAUTHORIZED,
        Denial::InvalidScope => BAD_REQUEST,
        Denial::Forbidden => StatusCode::FORBIDDEN,
    }
}

fn completing_actor(
    bindings: &[CompletionActorBinding],
    scope: Scope,
) -> Result<ActorKind, Rejection> {
    let mut matching = bindings.iter().filter(|binding| {
        binding.scope.tenant == scope.tenant
            && binding.scope.organization == scope.organization
            && binding.scope.actor == scope.actor
    });
    match (matching.next(), matching.next()) {
        (Some(binding), None) => Ok(binding.kind),
        _ => Err(StatusCode::FORBIDDEN.into()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseBody {
    command_id: String,
    expected_plan_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionBody {
    command_id: String,
    run_id: String,
    #[serde(rename = "unit")]
    _unit: Unit,
    output_pieces: String,
    inputs: Vec<InputBody>,
}

#[derive(Deserialize, Serialize)]
enum Unit {
    #[serde(rename = "EA")]
    Each,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputBody {
    sku: String,
    #[serde(deserialize_with = "explicit_revision")]
    revision: Option<String>,
    pieces: String,
}

fn explicit_revision<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

impl CompletionBody {
    fn measured(self) -> Result<Measured, Rejection> {
        Ok(Measured {
            command: id(&self.command_id)?,
            released_run: id(&self.run_id)?,
            output: measured_pieces(&self.output_pieces)?,
            inputs: self
                .inputs
                .into_iter()
                .map(|input| {
                    Ok((
                        Item {
                            sku: input.sku,
                            revision: input.revision,
                        },
                        measured_pieces(&input.pieces)?,
                    ))
                })
                .collect::<Result<_, Rejection>>()?,
        })
    }
}

fn measured_pieces(raw: &str) -> Result<i32, Rejection> {
    if raw == "0" {
        return Ok(0);
    }
    if !(1..=7).contains(&raw.len())
        || raw.starts_with('0')
        || !raw.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(BAD_REQUEST.into());
    }
    raw.parse::<i32>()
        .ok()
        .filter(|pieces| *pieces <= MAX_PIECES)
        .ok_or(BAD_REQUEST.into())
}

async fn body<T: DeserializeOwned>(request: Request) -> Result<T, Rejection> {
    Json::<T>::from_request(request, &())
        .await
        .map(|Json(value)| value)
        .map_err(|failure| match failure.status() {
            StatusCode::PAYLOAD_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE.into(),
            _ => BAD_REQUEST.into(),
        })
}

fn selected(path: Result<Path<RunPath>, PathRejection>, scope: Scope) -> Result<RunKey, Rejection> {
    let Path(selector) = path.map_err(|_| BAD_REQUEST)?;
    selector.run(scope)
}

async fn get_release<S: Records>(
    State(api): State<Arc<Api<S>>>,
    path: Result<Path<RunPath>, PathRejection>,
    headers: HeaderMap,
) -> Result<Json<ReleaseView>, Rejection> {
    let scope = api.authorize(&headers, None)?;
    let run = selected(path, scope)?;
    let saved = api
        .store
        .release(&run)
        .await?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(saved.try_into()?))
}

async fn post_release<S: Records>(
    State(api): State<Arc<Api<S>>>,
    path: Result<Path<RunPath>, PathRejection>,
    request: Request,
) -> Result<(StatusCode, Json<ReleaseView>), Rejection> {
    let scope = api.authorize(request.headers(), Some(RUN_RELEASE))?;
    let run = selected(path, scope)?;
    let mut authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    authorization.set_sensitive(true);
    let input: ReleaseBody = body(request).await?;
    let expected_plan = id(&input.expected_plan_id)?;
    let intent = Intent::new(
        scope,
        run.order,
        run.line,
        run.assembly.clone(),
        id(&input.command_id)?,
        expected_plan,
    )
    .map_err(|_| BAD_REQUEST)?;
    let observe = async {
        let request = ReadinessRequest {
            authorization,
            scope,
            run,
        };
        tokio::time::timeout(OBSERVATION_LIMIT, async { (api.observe)(request).await })
            .await
            .map_err(|_| store::Failure::Unavailable)?
            .map_err(store::Failure::Readiness)
    };
    let (status, saved) = match api.store.establish(intent, observe).await? {
        store::Outcome::Created(saved) => (StatusCode::CREATED, saved),
        store::Outcome::Replay(saved) => (StatusCode::OK, saved),
    };
    Ok((status, Json(saved.try_into()?)))
}

async fn get_completion<S: Records>(
    State(api): State<Arc<Api<S>>>,
    path: Result<Path<RunPath>, PathRejection>,
    headers: HeaderMap,
) -> Result<Json<CompletionView>, Rejection> {
    let scope = api.authorize(&headers, None)?;
    let run = selected(path, scope)?;
    let saved = api
        .store
        .completion(&run)
        .await?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(saved.try_into()?))
}

async fn post_completion<S: Records>(
    State(api): State<Arc<Api<S>>>,
    path: Result<Path<RunPath>, PathRejection>,
    request: Request,
) -> Result<(StatusCode, Json<CompletionView>), Rejection> {
    let scope = api.authorize(request.headers(), Some(RUN_COMPLETE))?;
    let kind = completing_actor(&api.completion_actors, scope)?;
    let run = selected(path, scope)?;
    let input: CompletionBody = body(request).await?;
    let command = Completion::new(scope, run.order, run.line, run.assembly, input.measured()?)
        .map_err(|_| BAD_REQUEST)?;
    let (status, saved) = match api.store.record(command, kind).await? {
        completed::Outcome::Recorded(saved) => (StatusCode::ACCEPTED, saved),
        completed::Outcome::Replay(saved) => (StatusCode::OK, saved),
    };
    Ok((status, Json(saved.try_into()?)))
}

#[derive(Serialize)]
struct InputView {
    sku: String,
    revision: Option<String>,
    pieces: String,
}

#[derive(Serialize)]
struct RunView {
    order_id: Uuid,
    line_id: Uuid,
    plan_id: Uuid,
    sku: String,
    revision: String,
    output_pieces: String,
    unit: Unit,
    inputs: Vec<InputView>,
}

impl RunView {
    fn new(
        run: RunKey,
        plan: Uuid,
        output: i32,
        inputs: BTreeMap<Item, i32>,
    ) -> Result<Self, Rejection> {
        Ok(Self {
            order_id: run.order,
            line_id: run.line,
            plan_id: plan,
            sku: run.assembly.sku,
            revision: run.assembly.revision.ok_or(UNAVAILABLE)?,
            output_pieces: output.to_string(),
            unit: Unit::Each,
            inputs: inputs
                .into_iter()
                .map(|(item, pieces)| InputView {
                    sku: item.sku,
                    revision: item.revision,
                    pieces: pieces.to_string(),
                })
                .collect(),
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
enum ReleaseView {
    Released {
        run_id: Uuid,
        #[serde(flatten)]
        run: RunView,
        released_at: String,
    },
}

impl TryFrom<store::Saved> for ReleaseView {
    type Error = Rejection;

    fn try_from(saved: store::Saved) -> Result<Self, Rejection> {
        let release = saved.release;
        Ok(Self::Released {
            run_id: release.id,
            run: RunView::new(
                release.intent.run,
                release.intent.expected_plan,
                release.instruction.output_pieces,
                release.instruction.inputs,
            )?,
            released_at: timestamp(saved.released_at)?,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
enum CompletionView {
    CompletionRecorded {
        completion_id: Uuid,
        run_id: Uuid,
        #[serde(flatten)]
        run: RunView,
        recorded_at: String,
    },
}

impl TryFrom<completed::Saved> for CompletionView {
    type Error = Rejection;

    fn try_from(saved: completed::Saved) -> Result<Self, Rejection> {
        let command = saved.actuals.command;
        Ok(Self::CompletionRecorded {
            completion_id: saved.stamp.completion,
            run_id: command.released_run,
            run: RunView::new(
                command.run,
                saved.actuals.plan,
                command.actuals.output,
                command.actuals.inputs,
            )?,
            recorded_at: timestamp(saved.stamp.at)?,
        })
    }
}

fn timestamp(at: DateTime) -> Result<String, Rejection> {
    let nanos = i128::from(at.timestamp_millis()) * 1_000_000;
    let time = OffsetDateTime::from_unix_timestamp_nanos(nanos).map_err(|_| UNAVAILABLE)?;
    time.format(&Rfc3339).map_err(|_| UNAVAILABLE.into())
}

enum Rejection {
    Status(StatusCode),
    Conflict(ConflictCode),
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ConflictCode {
    InputsBlocked,
    PlanChanged,
    RunIneligible,
    AlreadyReleased,
    RunChanged,
    QuantityVariance,
    AlreadyRecorded,
    CommandConflict,
}

impl From<StatusCode> for Rejection {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}

impl From<store::Failure> for Rejection {
    fn from(failure: store::Failure) -> Self {
        match failure {
            store::Failure::Rejected(error) => Self::from(error),
            store::Failure::Readiness(ReadinessFailure::Forbidden) => StatusCode::FORBIDDEN.into(),
            store::Failure::Readiness(ReadinessFailure::NotFound) => StatusCode::NOT_FOUND.into(),
            store::Failure::Readiness(ReadinessFailure::Ineligible) => {
                Self::Conflict(ConflictCode::RunIneligible)
            }
            store::Failure::Readiness(ReadinessFailure::Unavailable)
            | store::Failure::Unavailable => UNAVAILABLE.into(),
        }
    }
}

impl From<Reject> for Rejection {
    fn from(error: Reject) -> Self {
        match error {
            Reject::InvalidCommand => BAD_REQUEST.into(),
            Reject::InvalidEvidence => UNAVAILABLE.into(),
            Reject::InputsBlocked => Self::Conflict(ConflictCode::InputsBlocked),
            Reject::PlanChanged => Self::Conflict(ConflictCode::PlanChanged),
            Reject::AlreadyReleased => Self::Conflict(ConflictCode::AlreadyReleased),
            Reject::CommandConflict => Self::Conflict(ConflictCode::CommandConflict),
        }
    }
}

impl From<completed::Failure> for Rejection {
    fn from(failure: completed::Failure) -> Self {
        match failure {
            completed::Failure::Unavailable => UNAVAILABLE.into(),
            completed::Failure::AlreadyRecorded => Self::Conflict(ConflictCode::AlreadyRecorded),
            completed::Failure::CommandConflict => Self::Conflict(ConflictCode::CommandConflict),
            completed::Failure::Rejected(error) => match error {
                completion::Reject::InvalidCommand => BAD_REQUEST.into(),
                completion::Reject::HiddenRelease => StatusCode::NOT_FOUND.into(),
                completion::Reject::SameActor => StatusCode::FORBIDDEN.into(),
                completion::Reject::RunChanged => Self::Conflict(ConflictCode::RunChanged),
                completion::Reject::QuantityVariance => {
                    Self::Conflict(ConflictCode::QuantityVariance)
                }
            },
        }
    }
}

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ConflictView {
            code: ConflictCode,
        }

        match self {
            Self::Status(status) => status.into_response(),
            Self::Conflict(code) => {
                (StatusCode::CONFLICT, Json(ConflictView { code })).into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests;
