use crate::{AsyncClient, Error, InputError, Scope, Unit, WholeEa, client};
use erp4us_owner_http::{Method, Request, ResponseWithMetadata, Uuid};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, de::DeserializeOwned};
use std::{collections::BTreeMap, fmt, future::Future};

pub(crate) const MAX_PIECES: u32 = 1_000_000;
pub(crate) const MAX_INPUTS: usize = 32;
pub(crate) const MAX_RESPONSE_BYTES: usize = 8 * 1024;

/// Exact Sales line and pinned assembly; scope comes from the transport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProductionRunKey {
    pub order_id: Uuid,
    pub line_id: Uuid,
    pub sku: String,
    pub revision: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReleaseProductionRun {
    pub command_id: Uuid,
    pub expected_plan_id: Uuid,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RecordProductionRunCompletion {
    pub command_id: Uuid,
    pub run_id: Uuid,
    pub unit: Unit,
    pub output_pieces: MeasuredPieces,
    pub inputs: Vec<ProductionRunInput<MeasuredPieces>>,
}

/// A real measurement, including zero, in whole EA. The owner decides
/// whether it matches the instructions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasuredPieces(u32);

impl MeasuredPieces {
    pub const fn new(pieces: u32) -> Option<Self> {
        if pieces <= MAX_PIECES {
            Some(Self(pieces))
        } else {
            None
        }
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Serialize for MeasuredPieces {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for MeasuredPieces {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse()
            .ok()
            .and_then(Self::new)
            .filter(|value| value.get().to_string() == text)
            .ok_or_else(|| de::Error::custom("expected a canonical whole-EA measurement"))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProductionRunInput<P = WholeEa> {
    pub sku: String,
    /// `None` is sent as explicit JSON null for an unpinned input.
    #[serde(deserialize_with = "explicit_revision")]
    pub revision: Option<String>,
    pub pieces: P,
}

fn explicit_revision<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

/// Common immutable evidence returned by both operations.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ProductionRun {
    #[serde(deserialize_with = "run_id")]
    pub run_id: Uuid,
    #[serde(deserialize_with = "run_id")]
    pub order_id: Uuid,
    #[serde(deserialize_with = "run_id")]
    pub line_id: Uuid,
    #[serde(deserialize_with = "run_id")]
    pub plan_id: Uuid,
    pub sku: String,
    pub revision: String,
    pub output_pieces: WholeEa,
    pub unit: Unit,
    pub inputs: Vec<ProductionRunInput>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ReleasedProductionRun {
    #[serde(rename = "state")]
    state: ReleasedState,
    #[serde(flatten)]
    pub run: ProductionRun,
    pub released_at: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ReleasedState {
    Released,
}

/// Manufacturing's recorded actuals, with no assertion about Inventory posting.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct RecordedProductionRunCompletion {
    #[serde(rename = "state")]
    state: CompletionState,
    #[serde(flatten)]
    pub run: ProductionRun,
    #[serde(deserialize_with = "run_id")]
    pub completion_id: Uuid,
    pub recorded_at: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum CompletionState {
    CompletionRecorded,
}

pub(crate) fn run_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
    let text = String::deserialize(deserializer)?;
    Uuid::try_parse(&text)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == text)
        .ok_or_else(|| de::Error::custom("expected a canonical nonzero run identifier"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunWriteOutcome<R> {
    Created(R),
    Replayed(R),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
pub enum RunConflict {
    InputsBlocked,
    PlanChanged,
    RunIneligible,
    AlreadyReleased,
    RunChanged,
    QuantityVariance,
    AlreadyRecorded,
    CommandConflict,
    BomChanged,
    StockRunAlreadyCompleted,
    MeasuredRecordExists,
    #[serde(other)]
    Other,
}

#[non_exhaustive]
pub enum ProductionRunError<E> {
    /// The request was invalid locally or the owner returned a definite rejection.
    Request(Error<E>),
    Conflict(Option<RunConflict>),
    /// The write may have committed; reconcile using the scoped readback.
    Uncertain(Error<E>),
}

impl<E> fmt::Display for ProductionRunError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(error) => fmt::Display::fmt(error, formatter),
            Self::Conflict(_) => {
                formatter.write_str("Manufacturing production run conflicts with saved state")
            }
            Self::Uncertain(error) => write!(
                formatter,
                "Manufacturing production run write outcome uncertain: {error}"
            ),
        }
    }
}

impl<E> fmt::Debug for ProductionRunError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl<E> std::error::Error for ProductionRunError<E> {}

impl<T, M, F, E> AsyncClient<T, M>
where
    T: Fn(Scope, Request<M>, usize) -> F,
    M: From<Method>,
    F: Future<Output = Result<ResponseWithMetadata, E>>,
{
    pub async fn production_run_release(
        &self,
        key: &ProductionRunKey,
    ) -> Result<ReleasedProductionRun, Error<E>> {
        self.read_run(key, "release", |release: &ReleasedProductionRun| {
            release.run.matches(key) && !release.released_at.is_empty()
        })
        .await
    }

    pub async fn production_run_completion(
        &self,
        key: &ProductionRunKey,
    ) -> Result<RecordedProductionRunCompletion, Error<E>> {
        self.read_run(
            key,
            "completion",
            |saved: &RecordedProductionRunCompletion| {
                saved.run.matches(key) && !saved.recorded_at.is_empty()
            },
        )
        .await
    }

    /// Send once with the caller's command ID and exact frozen plan ID.
    pub async fn release_production_run(
        &self,
        key: &ProductionRunKey,
        command: &ReleaseProductionRun,
    ) -> Result<RunWriteOutcome<ReleasedProductionRun>, ProductionRunError<E>> {
        check_ids(command.command_id, command.expected_plan_id)
            .map_err(ProductionRunError::Request)?;
        self.write_run(
            key,
            "release",
            command,
            201,
            |release: &ReleasedProductionRun| {
                release.run.matches(key)
                    && release.run.plan_id == command.expected_plan_id
                    && !release.released_at.is_empty()
            },
        )
        .await
    }

    /// Send once with explicitly measured values; the owner checks the
    /// saved run, the measurements and the separation of actors.
    pub async fn record_production_run_completion(
        &self,
        key: &ProductionRunKey,
        command: &RecordProductionRunCompletion,
    ) -> Result<RunWriteOutcome<RecordedProductionRunCompletion>, ProductionRunError<E>> {
        check_ids(command.command_id, command.run_id).map_err(ProductionRunError::Request)?;
        let invalid_inputs =
            || ProductionRunError::Request(Error::InvalidInput(InputError::RunInputs));
        if !(1..=MAX_INPUTS).contains(&command.inputs.len())
            || !command.inputs.iter().all(ProductionRunInput::valid_pin)
        {
            return Err(invalid_inputs());
        }
        let inputs: BTreeMap<_, _> = command
            .inputs
            .iter()
            .map(|input| (input.pin(), u64::from(input.pieces.get())))
            .collect();
        if inputs.len() != command.inputs.len() {
            return Err(invalid_inputs());
        }
        self.write_run(
            key,
            "completion",
            command,
            202,
            |saved: &RecordedProductionRunCompletion| {
                saved.run.matches(key)
                    && !saved.recorded_at.is_empty()
                    && saved.run.run_id == command.run_id
                    && saved.run.output_pieces.get() == u64::from(command.output_pieces.get())
                    && saved
                        .run
                        .inputs
                        .iter()
                        .map(|input| (input.pin(), input.pieces.get()))
                        .eq(inputs)
            },
        )
        .await
    }

    async fn read_run<R: DeserializeOwned>(
        &self,
        key: &ProductionRunKey,
        resource: &str,
        matches: impl FnOnce(&R) -> bool,
    ) -> Result<R, Error<E>> {
        client::check_scope(self.transport.scope())?;
        let request = Request::encode(Method::Get, key.path(resource)?, None::<&()>)
            .map_err(|_| Error::Encode)?;
        let response = self
            .transport
            .send(request.with_method(Method::Get.into()), MAX_RESPONSE_BYTES)
            .await
            .map_err(Error::Transport)?;
        if response.response.status != 200 {
            return Err(run_http_error(&response));
        }
        decode(response, matches)
    }

    async fn write_run<R: DeserializeOwned>(
        &self,
        key: &ProductionRunKey,
        resource: &str,
        command: &impl Serialize,
        created: u16,
        matches: impl FnOnce(&R) -> bool,
    ) -> Result<RunWriteOutcome<R>, ProductionRunError<E>> {
        client::check_scope(self.transport.scope()).map_err(ProductionRunError::Request)?;
        let path = key.path(resource).map_err(ProductionRunError::Request)?;
        let request = Request::encode(Method::Post, path, Some(command))
            .map_err(|_| ProductionRunError::Request(Error::Encode))?;
        let response = self
            .transport
            .send(request.with_method(Method::Post.into()), MAX_RESPONSE_BYTES)
            .await
            .map_err(|error| ProductionRunError::Uncertain(Error::Transport(error)))?;
        let status = response.response.status;
        match status {
            200 => decode(response, matches).map(RunWriteOutcome::Replayed),
            status if status == created => decode(response, matches).map(RunWriteOutcome::Created),
            409 => {
                #[derive(Deserialize)]
                struct Conflict {
                    code: RunConflict,
                }
                return Err(ProductionRunError::Conflict(
                    decode::<Conflict, E>(response, |_| true)
                        .ok()
                        .map(|conflict| conflict.code),
                ));
            }
            400 | 401 | 403 | 404 | 413 => {
                return Err(ProductionRunError::Request(run_http_error(&response)));
            }
            _ => Err(run_http_error(&response)),
        }
        .map_err(ProductionRunError::Uncertain)
    }
}

fn run_http_error<E>(response: &ResponseWithMetadata) -> Error<E> {
    // The owner uses empty bodies for these statuses, unlike BOM problems.
    match response.response.status {
        400 => Error::MalformedRequest(None),
        401 => Error::Unauthorized,
        403 => Error::Forbidden,
        404 => Error::NotFound,
        413 => Error::PayloadTooLarge,
        503 => Error::Unavailable,
        status => Error::UnexpectedStatus(status),
    }
}

pub(crate) fn decode<R: DeserializeOwned, E>(
    response: ResponseWithMetadata,
    matches: impl FnOnce(&R) -> bool,
) -> Result<R, Error<E>> {
    decode_bounded(response, MAX_RESPONSE_BYTES, matches)
}

pub(crate) fn decode_bounded<R: DeserializeOwned, E>(
    response: ResponseWithMetadata,
    max_bytes: usize,
    matches: impl FnOnce(&R) -> bool,
) -> Result<R, Error<E>> {
    if response.response.body.len() > max_bytes {
        return Err(Error::ResponseTooLarge);
    }
    response
        .metadata
        .require_json()
        .and_then(|()| response.metadata.require_no_store())
        .map_err(|_| Error::InvalidResponse)?;
    client::decode_read(response.response, matches)
}

impl ProductionRunKey {
    fn path<E>(&self, resource: &str) -> Result<String, Error<E>> {
        check_ids(self.order_id, self.line_id)?;
        if !valid_sku(&self.sku) {
            return Err(Error::InvalidInput(InputError::Sku));
        }
        if !valid_revision(&self.revision) {
            return Err(Error::InvalidInput(InputError::Revision));
        }
        // Avoid literal URL dot segments while preserving the owner's exact pin.
        let revision = match self.revision.as_str() {
            "." => "%2E",
            ".." => "%2E%2E",
            revision => revision,
        };
        Ok(format!(
            "/v1/manufacturing/orders/{}/lines/{}/production-runs/{}/{revision}/{resource}",
            self.order_id, self.line_id, self.sku
        ))
    }
}

impl ProductionRun {
    fn matches(&self, key: &ProductionRunKey) -> bool {
        self.order_id == key.order_id
            && self.line_id == key.line_id
            && self.sku == key.sku
            && self.revision == key.revision
            && self.output_pieces.get() <= u64::from(MAX_PIECES)
            && (1..=MAX_INPUTS).contains(&self.inputs.len())
            && self
                .inputs
                .iter()
                .all(|input| input.valid_pin() && input.pieces.get() <= u64::from(MAX_PIECES))
            && self
                .inputs
                .windows(2)
                .all(|pair| pair[0].pin() < pair[1].pin())
    }
}

impl<P> ProductionRunInput<P> {
    fn pin(&self) -> (&str, Option<&str>) {
        (&self.sku, self.revision.as_deref())
    }

    fn valid_pin(&self) -> bool {
        valid_sku(&self.sku) && self.revision.as_deref().is_none_or(valid_revision)
    }
}

fn check_ids<E>(first: Uuid, second: Uuid) -> Result<(), Error<E>> {
    if first.is_nil() || second.is_nil() {
        return Err(Error::InvalidInput(InputError::RunId));
    }
    Ok(())
}

fn valid_sku(sku: &str) -> bool {
    (1..=64).contains(&sku.len())
        && sku
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_revision(revision: &str) -> bool {
    (1..=32).contains(&revision.len())
        && revision
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}
