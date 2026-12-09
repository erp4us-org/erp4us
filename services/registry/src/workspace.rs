//! Read-only Agent Gateway pilot mounted in the existing Registry process.
mod intent;
mod model;
mod owner;
mod quote;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use erp4us_identity::{Auth, Denial, Scope};
use erp4us_model_adapter::v1::OpenAiProvider;
use intent::{Catalog, Clarification, Intent, MAX_QUESTION_BYTES, Parse};
use owner::{Missing, Observation, Owners, PlannedPurchaseLine};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::{env, io, io::Read, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::timeout};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    master_data: SocketAddr,
    inventory: SocketAddr,
    procurement: Option<SocketAddr>,
    model: Option<model::Config>,
}

struct Workspace {
    auth: Auth,
    owners: Owners,
    model: Option<model::Configuration>,
    requests: Semaphore,
}

impl Workspace {
    fn model(&self) -> Option<&model::Router<OpenAiProvider>> {
        self.model.as_ref()?.fast.as_ref().ok()
    }

    fn model_health(&self) -> model::Health {
        match self.model.as_ref().map(|config| &config.fast) {
            Some(Ok(model)) => model.health(),
            None => model::Health::Disabled,
            Some(Err(_)) => model::Health::Misconfigured,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Goal {
    text: String,
    mode: Option<GoalMode>,
    warehouse_id: Option<String>,
    #[serde(default)]
    allow_model: bool,
    quote_selection: Option<quote::Selection>,
    planned_purchase_line: Option<Box<RawValue>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum GoalMode {
    ArticleSearchV1,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Deterministic,
    Model,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ResultBody {
    Answer {
        source: Source,
        evidence: String,
        data: Value,
    },
    NoMatch {
        source: Source,
        evidence: String,
    },
    NoStockEvidence {
        source: Source,
        evidence: String,
    },
    Clarification {
        reason: Clarification,
    },
    SupplierQuoteReview {
        source: Source,
        #[serde(flatten)]
        handoff: Box<quote::Handoff>,
    },
}

fn clarify(reason: Clarification) -> Json<ResultBody> {
    Json(ResultBody::Clarification { reason })
}

fn ranked_result((evidence, data, empty): (String, Value, bool)) -> Json<ResultBody> {
    let source = Source::Deterministic;
    Json(if empty {
        ResultBody::NoMatch { source, evidence }
    } else {
        ResultBody::Answer {
            source,
            evidence,
            data,
        }
    })
}

impl Goal {
    async fn extract(request: Request) -> Result<Self, StatusCode> {
        let Json(raw) = timeout(
            Duration::from_secs(5),
            Json::<Box<RawValue>>::from_request(request, &()),
        )
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
        .map_err(|error| match error.status() {
            StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNSUPPORTED_MEDIA_TYPE => error.status(),
            _ => StatusCode::BAD_REQUEST,
        })?;
        if !raw.get().starts_with('{') {
            return Err(StatusCode::BAD_REQUEST);
        }
        serde_json::from_str(raw.get()).map_err(|_| StatusCode::BAD_REQUEST)
    }

    fn warehouse(&self) -> Result<Option<Uuid>, StatusCode> {
        self.warehouse_id
            .as_deref()
            .map(|value| {
                Uuid::try_parse(value)
                    .ok()
                    .filter(|id| !id.is_nil() && id.to_string() == value)
                    .ok_or(StatusCode::BAD_REQUEST)
            })
            .transpose()
    }
}

struct Grants {
    scope: Scope,
    catalog: Vec<Catalog>,
}

impl Grants {
    fn resolve(auth: &Auth, headers: &HeaderMap, quote_enabled: bool) -> Result<Self, StatusCode> {
        let mut catalog = Vec::with_capacity(5);
        let mut scope = None;
        // Missing a grant for one operation need not prevent another authorized observation.
        'catalog: for operation in [
            Catalog::Article,
            Catalog::Partner,
            Catalog::Stock,
            Catalog::Quote,
            Catalog::SavedQuotes,
        ] {
            if operation == Catalog::Quote && !quote_enabled {
                continue;
            }
            for permission in operation.permissions() {
                match auth.authorize(headers, permission) {
                    Ok(verified) => scope = Some(verified),
                    Err(Denial::Forbidden) => continue 'catalog,
                    Err(denial) => return Err(super::denial_status(denial)),
                }
            }
            catalog.push(operation);
        }
        let scope = scope
            .filter(|_| !catalog.is_empty())
            .ok_or(StatusCode::FORBIDDEN)?;
        Ok(Self { scope, catalog })
    }
}

async fn evaluate(
    State(workspace): State<Arc<Workspace>>,
    request: Request,
) -> Result<Json<ResultBody>, StatusCode> {
    let _slot = workspace
        .requests
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let quote_enabled = workspace.owners.quote_enabled();
    let grants = Grants::resolve(&workspace.auth, request.headers(), quote_enabled)?;
    let mut bearer = request
        .headers()
        .get(header::AUTHORIZATION)
        .ok_or(StatusCode::UNAUTHORIZED)?
        .clone();
    bearer.set_sensitive(true);
    let goal = Goal::extract(request).await?;
    if let Some(GoalMode::ArticleSearchV1) = goal.mode {
        if !grants.catalog.contains(&Catalog::Article) {
            return Err(StatusCode::FORBIDDEN);
        }
        if goal.warehouse_id.is_some()
            || goal.quote_selection.is_some()
            || goal.planned_purchase_line.is_some()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let result = workspace
            .owners
            .search_articles(&goal.text, grants.scope, &bearer)
            .await?;
        return Ok(ranked_result(result));
    }
    let question = goal.text.trim();
    if question.is_empty()
        || goal.text.len() > MAX_QUESTION_BYTES
        || goal.text.chars().any(char::is_control)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let warehouse = goal.warehouse()?;
    let parsed = intent::parse(question);
    if goal.planned_purchase_line.is_some() && !matches!(&parsed, Parse::Read(Intent::SavedQuotes))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if let Some(selection) = &goal.quote_selection
        && (!selection.valid() || quote::quote_text(question).is_none())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (intent, source) = match parsed {
        Parse::Read(intent) => (intent, Source::Deterministic),
        Parse::Clarify(reason) => return Ok(clarify(reason)),
        Parse::Paraphrase(candidate) => {
            if candidate == Catalog::Quote && !quote_enabled {
                return Ok(clarify(Clarification::QuoteUnavailable));
            }
            if !grants.catalog.contains(&candidate) {
                return Err(StatusCode::FORBIDDEN);
            }
            if candidate == Catalog::Stock && warehouse.is_none() {
                return Ok(clarify(Clarification::Warehouse));
            }
            let Some(model) = workspace.model().filter(|_| goal.allow_model) else {
                return Ok(clarify(Clarification::ModelDisabled));
            };
            match model.classify(grants.scope, question, candidate).await {
                Ok(intent) => (intent, Source::Model),
                Err(reason) => return Ok(clarify(reason)),
            }
        }
    };
    if !grants.catalog.contains(&intent.catalog()) {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Intent::Partner(role, text) = &intent {
        if warehouse.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let result = workspace
            .owners
            .search_partners(*role, text, grants.scope, &bearer)
            .await?;
        return Ok(ranked_result(result));
    }
    if let Intent::SavedQuotes = intent {
        if grants.scope.actor.is_nil() {
            return Err(StatusCode::FORBIDDEN);
        }
        let Some(context) = goal.planned_purchase_line else {
            return Ok(clarify(Clarification::PlannedPurchaseLine));
        };
        if !context.get().starts_with('{') {
            return Err(StatusCode::BAD_REQUEST);
        }
        let line: PlannedPurchaseLine =
            serde_json::from_str(context.get()).map_err(|_| StatusCode::BAD_REQUEST)?;
        let Some((evidence, limit)) = line.discovery()? else {
            return Ok(clarify(Clarification::PlannedPurchaseLine));
        };
        let data = workspace
            .owners
            .saved_quotes(&evidence, limit, grants.scope, &bearer)
            .await?;
        return Ok(Json(ResultBody::Answer {
            source,
            evidence,
            data,
        }));
    }
    if let Intent::Quote(commercial) = intent {
        let mut handoff = quote::Handoff::new(commercial, goal.quote_selection.unwrap_or_default());
        workspace
            .owners
            .preview_quote(&mut handoff, grants.scope, &bearer)
            .await?;
        return Ok(Json(ResultBody::SupplierQuoteReview {
            source,
            handoff: Box::new(handoff),
        }));
    }
    let Some(read) = workspace.owners.read(intent, warehouse) else {
        return Ok(clarify(Clarification::Warehouse));
    };
    let observation = read.observe(grants.scope, &bearer).await?;
    let evidence = read.evidence;
    Ok(Json(match observation {
        Observation::Answer(data) => ResultBody::Answer {
            source,
            evidence,
            data,
        },
        Observation::Missing(Missing::Article) => ResultBody::NoMatch { source, evidence },
        Observation::Missing(Missing::StockEvidence) => {
            ResultBody::NoStockEvidence { source, evidence }
        }
    }))
}

async fn health(State(workspace): State<Arc<Workspace>>, headers: HeaderMap) -> Response {
    match workspace
        .auth
        .authorize_platform(&headers, "platform.health.read")
    {
        Ok(()) => {
            let config = workspace.model.as_ref();
            let chat = config.map_or_else(
                model::CapabilityStatus::disabled,
                model::Configuration::chat_status,
            );
            let embedding = model::CapabilityStatus::disabled();
            Json(serde_json::json!({
                "fast": workspace.model_health(),
                "embedding": model::Health::Disabled,
                "last_observation": workspace.model().and_then(model::Router::last_observation),
                "configuration_error": config.and_then(|config| config.fast.as_ref().err()),
                "capabilities": {
                    "chat": chat,
                    "embedding": config.map_or(&embedding, |config| &config.embedding)
                }
            }))
            .into_response()
        }
        Err(denial) => super::denial_status(denial).into_response(),
    }
}

pub(super) fn load(auth: Auth) -> io::Result<Router> {
    let Some(path) = env::var_os("ERP4US_WORKSPACE_INTENT_CONFIG") else {
        return Ok(Router::new());
    };
    let invalid = || io::Error::other("Invalid workspace intent configuration");
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| invalid())?
        .take(16 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > 16 * 1024 {
        return Err(invalid());
    }
    let config: Config = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    router(auth, config)
}

fn router(auth: Auth, config: Config) -> io::Result<Router> {
    let owners = Owners::new(config.master_data, config.inventory, config.procurement)
        .ok_or_else(|| io::Error::other("Workspace owner sockets must be literal loopback"))?;
    let model = config.model.map(model::Config::build);
    let state = Workspace {
        auth,
        owners,
        model,
        requests: Semaphore::new(4),
    };
    Ok(Router::new()
        .route("/v1/workspace/goals", post(evaluate))
        .route("/v1/admin/workspace-model-health", get(health))
        .layer(DefaultBodyLimit::max(2048))
        .with_state(Arc::new(state)))
}
