//! A scoped client and transport-independent types for Master Data Article HTTP v1.
//!
//! Master Data owns the [catalog contract] and its additive [PIM contract].
//! Send requests with the same verified tenant and organization selection
//! across pages. Decode page types only for HTTP 200; an unavailable owner
//! is not an empty catalog. Pages are live reads.
//!
//! [catalog contract]: https://github.com/erp4us-org/erp4us/blob/a1530dae840a4179a56f95d75068d1a50d22074a/contracts/openapi/master-data-v1.yaml
//! [PIM contract]: https://github.com/erp4us-org/erp4us/blob/429dc7a0f373a97023bf438a94647bad9e1c77c7/contracts/openapi/master-data-v1.yaml

use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use uuid::Uuid;

mod catalog;
mod classified;
mod client;
mod detail;
mod facets;
mod images;
mod management;
mod pageable;
mod substitutions;
#[cfg(feature = "hyper-transport")]
pub mod workspace;
pub use catalog::*;
pub use classified::*;
#[cfg(feature = "hyper-transport")]
pub use client::AsyncClient;
pub use client::{
    Client, ClientError, Method, Page, Registration, Request, Response, Scope, Scoped, WriteError,
};
pub use detail::{ArticleDetail, REGISTER_PATH, RegisterArticle, RenameArticle, article_path};
pub use facets::{FACETS_MAX_BYTES, Facet, FacetCount, FacetKind, FacetQuery, FacetSummary};
pub use images::*;
pub use management::*;
pub use pageable::{SEARCH_PAGE_PATH, SearchPage, SearchPageRequest, SearchSort};
pub use substitutions::*;

pub const BROWSE_PATH: &str = "/v1/articles";
pub const SEARCH_PATH: &str = "/v1/articles:search";

/// Local request or continuation failure. The owner still validates scope,
/// grants and business data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ValidationError {
    Limit,
    Sku,
    Name,
    SearchText,
    Position,
    ClassRevision,
    AttributeId,
    Criteria,
    FacetValue,
    Interval,
    Decimal,
    Unit,
    Revision,
    ImageSize,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Limit => "invalid Article catalog page limit",
            Self::Sku => "invalid Article catalog SKU or prefix",
            Self::Name => "invalid Article catalog name",
            Self::SearchText => "invalid Article catalog search text",
            Self::Position => "invalid or repeated Article catalog continuation",
            Self::Revision => "the revision cannot be used for this Article write",
            Self::ImageSize => "the Article image is empty or exceeds the owner's advertised limit",
            Self::ClassRevision => "invalid exact class revision",
            Self::AttributeId => "invalid or repeated attribute ID",
            Self::Criteria => "too many Article catalog criteria",
            Self::FacetValue => "invalid Article catalog facet value",
            Self::Interval => "reversed Article catalog interval",
            Self::Decimal => "noncanonical Article catalog decimal",
            Self::Unit => "invalid Article catalog unit code",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ValidationError {}

/// An unexpected HTTP status from the owner. Check the operation's expected
/// success status before decoding its body. Network errors belong to the transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum OwnerError {
    MalformedRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    PayloadTooLarge,
    UnsupportedMediaType,
    Validation,
    InvalidImageContent,
    Unavailable,
    UnexpectedStatus(u16),
}

impl OwnerError {
    pub fn from_status(status: u16) -> Self {
        match status {
            400 => Self::MalformedRequest,
            401 => Self::Unauthorized,
            403 => Self::Forbidden,
            404 => Self::NotFound,
            409 => Self::Conflict,
            413 => Self::PayloadTooLarge,
            415 => Self::UnsupportedMediaType,
            422 => Self::Validation,
            503 => Self::Unavailable,
            _ => Self::UnexpectedStatus(status),
        }
    }
}

impl fmt::Display for OwnerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::MalformedRequest => "the Article owner rejected the request format or cursor",
            Self::Unauthorized => "the Article owner requires valid identity",
            Self::Forbidden => "the Article owner denied the request in the selected scope",
            Self::NotFound => "the requested resource was not found in the selected scope",
            Self::Conflict => "the Article write conflicted; read back before retrying",
            Self::PayloadTooLarge => "the Article request body is too large",
            Self::UnsupportedMediaType => "the Article owner rejected the request media type",
            Self::Validation => "the Article owner rejected the request values",
            Self::InvalidImageContent => "the Article owner could not verify stored image content",
            Self::Unavailable => "the Article owner is unavailable",
            Self::UnexpectedStatus(status) => {
                return write!(formatter, "unexpected Article owner HTTP status {status}");
            }
        })
    }
}

impl std::error::Error for OwnerError {}

/// Article master record revision, independent of any classification revision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Article {
    pub id: Uuid,
    pub sku: String,
    pub name: String,
    pub revision: u32,
}

#[cfg(feature = "hyper-transport")]
fn valid_article(article: &Article) -> bool {
    !article.id.is_nil()
        && article.revision > 0
        && valid_sku(&article.sku)
        && valid_name(&article.name)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowseSort {
    #[default]
    Sku,
    Name,
}

#[derive(Clone, Debug, Default)]
pub struct BrowseOptions {
    pub sort: BrowseSort,
    pub sku_prefix: Option<String>,
    pub name: Option<String>,
    pub limit: Option<u8>,
}

/// GET query parameters, serialized by the caller's HTTP client.
#[derive(Clone, Debug, Serialize)]
pub struct Browse {
    #[serde(skip)]
    continuation: ContinuationScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    sort: Option<BrowseSort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sku_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BrowsePage {
    pub items: Vec<Article>,
    #[serde(deserialize_with = "nullable")]
    next_after: Option<String>,
}

impl Browse {
    pub fn new(options: BrowseOptions) -> Result<Self, ValidationError> {
        limit(options.limit, 50)?;
        if options
            .sku_prefix
            .as_deref()
            .is_some_and(|sku| !valid_sku(sku))
        {
            return Err(ValidationError::Sku);
        }
        if options
            .name
            .as_deref()
            .is_some_and(|name| !valid_name(name))
        {
            return Err(ValidationError::Name);
        }
        Ok(Self {
            continuation: ContinuationScope::FirstPage,
            sort: (options.sort == BrowseSort::Name).then_some(BrowseSort::Name),
            sku_prefix: options.sku_prefix,
            name: options.name,
            limit: options.limit,
            after: None,
            after_name: None,
        })
    }

    /// Keep the filters and sort, and use the final item's name for name order.
    pub fn next(&self, page: &BrowsePage) -> Result<Option<Self>, ValidationError> {
        let Some(after) = &page.next_after else {
            return Ok(None);
        };
        let last = page.items.last().ok_or(ValidationError::Position)?;
        if after != &last.sku
            || !valid_sku(after)
            || self
                .sku_prefix
                .as_ref()
                .is_some_and(|prefix| !after.starts_with(prefix))
            || self.name.as_ref().is_some_and(|name| name != &last.name)
        {
            return Err(ValidationError::Position);
        }
        let after_name = (self.sort == Some(BrowseSort::Name)).then_some(&last.name);
        if after_name.is_some_and(|name| !valid_name(name))
            || self
                .after
                .as_ref()
                .is_some_and(|previous| (after_name, after) <= (self.after_name.as_ref(), previous))
        {
            return Err(ValidationError::Position);
        }
        Ok(Some(Self {
            continuation: ContinuationScope::Unbound,
            after: Some(after.clone()),
            after_name: after_name.cloned(),
            ..self.clone()
        }))
    }
}

// Legacy builders can still produce wire-ready positions without a client.
// Such a position has no scope provenance and cannot enter the scoped client.
#[derive(Clone, Copy, Debug)]
enum ContinuationScope {
    FirstPage,
    Unbound,
    Bound(Scope),
}

/// POST body for plain search. There is no continuation for this operation.
#[derive(Clone, Debug, Serialize)]
pub struct Search {
    query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exact_sku_first: Option<bool>,
}

impl Search {
    pub fn new(
        query: String,
        page_limit: Option<u8>,
        exact_sku_first: bool,
    ) -> Result<Self, ValidationError> {
        limit(page_limit, 20)?;
        search_text(&query)?;
        Ok(Self {
            query,
            limit: page_limit,
            exact_sku_first: exact_sku_first.then_some(true),
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct SearchResults {
    pub matches: Vec<Article>,
    /// An empty truncated result does not establish that no Article matches.
    pub truncated: bool,
}

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

fn limit(value: Option<u8>, max: u8) -> Result<(), ValidationError> {
    if value.is_some_and(|limit| !(1..=max).contains(&limit)) {
        return Err(ValidationError::Limit);
    }
    Ok(())
}

fn valid_sku(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'-')
}

fn valid_name(value: &str) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= 120
        && !value.bytes().any(|c| c.is_ascii_control())
}

fn search_text(value: &str) -> Result<(), ValidationError> {
    // The owner validates normalized token count; do not implement its tokenizer here.
    if value.chars().count() > 120
        || value.chars().any(char::is_control)
        || !value.chars().any(char::is_alphanumeric)
    {
        return Err(ValidationError::SearchText);
    }
    Ok(())
}
