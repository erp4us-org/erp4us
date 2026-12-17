use crate::Response;
use serde::Deserialize;
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InputError {
    Scope,
    Sku,
    Revision,
    Quantity,
    PageLimit,
    Cursor,
    RunId,
    RunInputs,
    BomVersion,
    StockRunLocation,
    MeasuredMaterials,
    MeasuredDefinition,
    MeasuredWarehouse,
    PlannedYield,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[non_exhaustive]
#[serde(from = "String")]
pub enum ProblemCode {
    StaleRevision,
    RevisionReleased,
    PinExists,
    ReleaseBlocked,
    AmbiguousRevision,
    CandidateRevision,
    AmbiguousSource,
    Cycle,
    SelfReference,
    DuplicateLine,
    TooManyLines,
    NoLines,
    ArticleMissing,
    ArticleNotUsable,
    VersionNotUsable,
    ArticleDiscouraged,
    ReplacementAvailable,
    ComponentHasBomWithoutPin,
    MissingAssembly,
    EmptyAssembly,
    UnsupportedUnit,
    InvalidLine,
    QuantityOverflow,
    StructureLimitExceeded,
    InvalidEffectivity,
    InvalidDate,
    InvalidNote,
    InvalidQuery,
    InvalidBody,
    InvalidIdentifier,
    InvalidPlannedYield,
    UnsupportedPlannedYield,
    PlannedYieldNotConfigured,
    InvalidTargetOutput,
    GrossInputOutOfRange,
    Other(String),
}

impl From<String> for ProblemCode {
    fn from(code: String) -> Self {
        match code.as_str() {
            "stale_revision" => Self::StaleRevision,
            "revision_released" => Self::RevisionReleased,
            "pin_exists" => Self::PinExists,
            "release_blocked" => Self::ReleaseBlocked,
            "ambiguous_revision" => Self::AmbiguousRevision,
            "candidate_revision" => Self::CandidateRevision,
            "ambiguous_source" => Self::AmbiguousSource,
            "cycle" => Self::Cycle,
            "self_reference" => Self::SelfReference,
            "duplicate_line" => Self::DuplicateLine,
            "too_many_lines" => Self::TooManyLines,
            "no_lines" => Self::NoLines,
            "article_missing" => Self::ArticleMissing,
            "version_not_usable" => Self::VersionNotUsable,
            "article_not_usable" => Self::ArticleNotUsable,
            "article_discouraged" => Self::ArticleDiscouraged,
            "replacement_available" => Self::ReplacementAvailable,
            "component_has_bom_without_pin" => Self::ComponentHasBomWithoutPin,
            "missing_assembly" => Self::MissingAssembly,
            "empty_assembly" => Self::EmptyAssembly,
            "unsupported_unit" => Self::UnsupportedUnit,
            "invalid_line" => Self::InvalidLine,
            "quantity_overflow" => Self::QuantityOverflow,
            "structure_limit_exceeded" => Self::StructureLimitExceeded,
            "invalid_effectivity" => Self::InvalidEffectivity,
            "invalid_date" => Self::InvalidDate,
            "invalid_note" => Self::InvalidNote,
            "invalid_query" => Self::InvalidQuery,
            "invalid_body" => Self::InvalidBody,
            "invalid_identifier" => Self::InvalidIdentifier,
            "invalid_planned_yield" => Self::InvalidPlannedYield,
            "unsupported_planned_yield" => Self::UnsupportedPlannedYield,
            "planned_yield_not_configured" => Self::PlannedYieldNotConfigured,
            "invalid_target_output" => Self::InvalidTargetOutput,
            "gross_input_out_of_range" => Self::GrossInputOutOfRange,
            _ => Self::Other(code),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Deserialize)]
pub struct Issue {
    pub severity: Severity,
    pub code: ProblemCode,
    pub sku: Option<String>,
    pub revision: Option<String>,
    /// Owner-supplied text for authorized consumers.
    pub detail: String,
}

impl fmt::Debug for Issue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Issue")
            .field("severity", &self.severity)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Deserialize)]
pub struct Problem {
    pub status: u16,
    pub code: ProblemCode,
    /// Owner-supplied text for authorized consumers.
    pub detail: String,
    #[serde(default)]
    pub issues: Vec<Issue>,
}

impl fmt::Debug for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Problem")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[non_exhaustive]
pub enum Error<E> {
    InvalidInput(InputError),
    Encode,
    Transport(E),
    InvalidResponse,
    ResponseTooLarge,
    MalformedRequest(Option<Problem>),
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict(Option<Problem>),
    PayloadTooLarge,
    UnsupportedMediaType,
    Rejected(Option<Problem>),
    Unavailable,
    UnexpectedStatus(u16),
}

impl<E> Error<E> {
    pub(crate) fn from_response(response: &Response) -> Self {
        let problem = || {
            response
                .decode::<Problem>()
                .ok()
                .filter(|problem| problem.status == response.status)
        };
        match response.status {
            400 => Self::MalformedRequest(problem()),
            401 => Self::Unauthorized,
            403 => Self::Forbidden,
            404 => Self::NotFound,
            409 => Self::Conflict(problem()),
            413 => Self::PayloadTooLarge,
            415 => Self::UnsupportedMediaType,
            422 => Self::Rejected(problem()),
            503 => Self::Unavailable,
            status => Self::UnexpectedStatus(status),
        }
    }
}

impl<E> fmt::Display for Error<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidInput(field) => {
                return write!(formatter, "invalid Manufacturing request field: {field:?}");
            }
            Self::Encode => "could not encode Manufacturing request",
            Self::Transport(_) => "Manufacturing transport failed",
            Self::InvalidResponse => "invalid Manufacturing owner response",
            Self::ResponseTooLarge => "Manufacturing owner response exceeds the byte limit",
            Self::MalformedRequest(_) => "Manufacturing rejected the request shape",
            Self::Unauthorized => "Manufacturing requires authentication",
            Self::Forbidden => "Manufacturing denied the operation",
            Self::NotFound => "Manufacturing resource not found in the selected scope",
            Self::Conflict(_) => "Manufacturing request conflicts with saved state",
            Self::PayloadTooLarge => "Manufacturing request payload is too large",
            Self::UnsupportedMediaType => "Manufacturing request media type is unsupported",
            Self::Rejected(_) => "Manufacturing rejected the request input",
            Self::Unavailable => "Manufacturing or its dependency is unavailable",
            Self::UnexpectedStatus(status) => {
                return write!(formatter, "unexpected Manufacturing HTTP status {status}");
            }
        };
        formatter.write_str(message)
    }
}

impl<E> fmt::Debug for Error<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl<E> std::error::Error for Error<E> {}
