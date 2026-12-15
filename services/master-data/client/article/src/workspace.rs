//! Scoped, read-only Article goals on the Registry Workspace route.

use crate::{Scope, SearchResults, ValidationError, article_path, search_text, valid_article};
use erp4us_owner_http::{
    Method, Request,
    hyper_transport::{
        Error as TransportError, HeaderValue, JsonResponseError, Peer, check_no_store_json_response,
    },
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use std::{collections::HashSet, fmt};
use uuid::Uuid;

const GOAL: &str = "/v1/workspace/goals";
const SEARCH_SOURCE: &str = "/v1/articles:search";
const SEARCH_LIMIT: usize = 10;
const EVIDENCE_LIMIT: usize = 5;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// Bound to the caller's original verified bearer and selected tenant and
/// organization. Configure `peer` for Registry on a trusted private boundary.
/// Registry verifies the bearer (including its actor) and grants every time.
pub struct Client<'a> {
    peer: &'a Peer,
    bearer: &'a HeaderValue,
    scope: Scope,
}

impl<'a> Client<'a> {
    pub fn new(peer: &'a Peer, bearer: &'a HeaderValue, scope: Scope) -> Self {
        Self {
            peer,
            bearer,
            scope,
        }
    }

    /// Submit literal text using the deterministic `article_search_v1` mode.
    pub async fn search(&self, text: &str) -> Result<SearchResult, Error> {
        self.read::<Classical>("article_search_v1", text)
            .await?
            .validate()
    }

    /// Explicitly opt into the synthetic `article_evidence_v1` preview pinned
    /// to Backend #250. Preserves the classical result in all coverage states.
    pub async fn article_evidence_preview(&self, text: &str) -> Result<EvidencePreview, Error> {
        let Preview::ArticleEvidence {
            classical,
            retrieval,
        } = self.read("article_evidence_v1", text).await?;
        Ok(EvidencePreview {
            classical: classical.validate()?,
            retrieval: retrieval.validate()?,
        })
    }

    async fn read<R: DeserializeOwned>(&self, mode: &str, text: &str) -> Result<R, Error> {
        search_text(text).map_err(Error::Input)?;
        let request = Request {
            method: Method::Post,
            path: GOAL.into(),
            query: None,
            body: Some(json!({ "text": text, "mode": mode, "allow_model": false })),
        };
        let expected = &[200];
        let result = self
            .peer
            .send(
                self.bearer,
                self.scope,
                request,
                MAX_RESPONSE_BYTES,
                expected,
            )
            .await;
        check_no_store_json_response(result, MAX_RESPONSE_BYTES, expected).map_err(|error| {
            match error {
                JsonResponseError::Transport(error) => Error::Transport(error),
                JsonResponseError::Status(status) => Error::Status(status),
                JsonResponseError::ResponseTooLarge => Error::ResponseTooLarge,
                JsonResponseError::InvalidResponse => Error::InvalidResponse,
            }
        })
    }
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Input(ValidationError),
    Transport(TransportError),
    /// Actual non-200 Registry status; the response body is discarded.
    Status(u16),
    ResponseTooLarge,
    InvalidResponse,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(error) => error.fmt(formatter),
            Self::Transport(error) => error.fmt(formatter),
            Self::Status(status) => write!(formatter, "Registry Workspace HTTP status {status}"),
            Self::ResponseTooLarge => {
                formatter.write_str("Registry Workspace response exceeds the byte limit")
            }
            Self::InvalidResponse => formatter.write_str("invalid Registry Workspace response"),
        }
    }
}

impl std::error::Error for Error {}

/// The original ranked result. An empty `Answer` with `truncated: true` is
/// still an answer with bounded coverage; it is not `NoMatch`.
#[derive(Clone, Debug)]
pub enum SearchResult {
    Answer(SearchResults),
    NoMatch,
}

impl SearchResult {
    /// The fixed relative Master Data search route (a POST, not a document URL).
    pub fn evidence_path(&self) -> &'static str {
        SEARCH_SOURCE
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Classical {
    Answer {
        source: Deterministic,
        evidence: String,
        data: SearchResults,
    },
    NoMatch {
        source: Deterministic,
        evidence: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Deterministic {
    Deterministic,
}

impl Classical {
    fn validate(self) -> Result<SearchResult, Error> {
        match self {
            Self::Answer {
                source: Deterministic::Deterministic,
                evidence,
                data,
            } if evidence == SEARCH_SOURCE
                && data.matches.len() <= SEARCH_LIMIT
                && (!data.matches.is_empty() || data.truncated)
                && data.matches.iter().all(valid_article) =>
            {
                Ok(SearchResult::Answer(data))
            }
            Self::NoMatch {
                source: Deterministic::Deterministic,
                evidence,
            } if evidence == SEARCH_SOURCE => Ok(SearchResult::NoMatch),
            _ => Err(Error::InvalidResponse),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Preview {
    ArticleEvidence {
        classical: Classical,
        retrieval: RetrievalPayload,
    },
}

#[derive(Clone, Debug)]
pub struct EvidencePreview {
    pub classical: SearchResult,
    pub retrieval: Retrieval,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Disabled,
    Unavailable,
    Incomplete,
    /// Complete within the pilot's bounds and visible scope.
    #[serde(rename = "complete")]
    CompleteWithinBounds,
}

#[derive(Clone, Debug)]
pub struct Retrieval {
    coverage: Coverage,
    items: Vec<ArticleEvidence>,
}

impl Retrieval {
    pub fn coverage(&self) -> Coverage {
        self.coverage
    }

    pub fn items(&self) -> &[ArticleEvidence] {
        &self.items
    }
}

#[derive(Deserialize)]
struct RetrievalPayload {
    coverage: Coverage,
    items: Vec<EvidenceFields>,
}

impl RetrievalPayload {
    fn validate(self) -> Result<Retrieval, Error> {
        if self.items.len() > EVIDENCE_LIMIT
            || (matches!(self.coverage, Coverage::Disabled | Coverage::Unavailable)
                && !self.items.is_empty())
        {
            return Err(Error::InvalidResponse);
        }
        let mut seen = HashSet::new();
        for item in &self.items {
            if item.article_id.is_nil()
                || item.revision == 0
                || item.source != article_path(item.article_id)
                || !seen.insert((item.article_id, item.revision))
            {
                return Err(Error::InvalidResponse);
            }
        }
        Ok(Retrieval {
            coverage: self.coverage,
            items: self.items.into_iter().map(ArticleEvidence).collect(),
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Catalog,
    ServiceParts,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArticleEvidence(EvidenceFields);

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
struct EvidenceFields {
    profile: Profile,
    article_id: Uuid,
    revision: u32,
    source: String,
    observed_at_unix_seconds: i64,
}

impl ArticleEvidence {
    pub fn profile(&self) -> Profile {
        self.0.profile
    }

    pub fn article_id(&self) -> Uuid {
        self.0.article_id
    }

    pub fn revision(&self) -> u32 {
        self.0.revision
    }

    /// Canonical relative Master Data path bound to `article_id`.
    pub fn source(&self) -> &str {
        &self.0.source
    }

    /// Original UTC verification time reported by Registry, in Unix seconds.
    pub fn observed_at_unix_seconds(&self) -> i64 {
        self.0.observed_at_unix_seconds
    }
}
