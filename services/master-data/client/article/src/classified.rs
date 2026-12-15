use crate::pageable::SearchPosition;
use crate::{
    Article, ContinuationScope, ValidationError, limit, nullable, search_text, valid_name,
    valid_sku,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const BOOLEAN: (&str, &str) = ("X-Erp4us-Classification-Types", "boolean");
pub(crate) const MULTI_SELECT: (&str, &str) = ("X-Erp4us-Classification-Multi-Select", "true");

/// One published class revision in the caller's selected tenant/organization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClassRevision {
    id: Uuid,
    revision: i32,
}

impl ClassRevision {
    pub fn new(id: Uuid, revision: i32) -> Result<Self, ValidationError> {
        if id.is_nil() || revision <= 0 {
            return Err(ValidationError::ClassRevision);
        }
        Ok(Self { id, revision })
    }

    fn articles_path(self) -> String {
        format!(
            "/v1/classification/classes/{}/revisions/{}/articles",
            self.id, self.revision
        )
    }

    pub(crate) fn parts(self) -> (Uuid, i32) {
        (self.id, self.revision)
    }
}

/// Exact, nonnegative classification decimal (up to 18 whole and 6
/// fractional digits). Construct from original decimal text.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Decimal(String);

impl Decimal {
    pub fn new(value: String) -> Result<Self, ValidationError> {
        let (whole, fraction) = value.split_once('.').unwrap_or((&value, ""));
        if !(1..=18).contains(&whole.len())
            || (whole.len() > 1 && whole.starts_with('0'))
            || !whole.bytes().all(|byte| byte.is_ascii_digit())
            || (value.contains('.')
                && (!(1..=6).contains(&fraction.len())
                    || fraction.ends_with('0')
                    || !fraction.bytes().all(|byte| byte.is_ascii_digit())))
        {
            return Err(ValidationError::Decimal);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn key(&self) -> (usize, &str, &str) {
        let (whole, fraction) = self.0.split_once('.').unwrap_or((&self.0, ""));
        (whole.len(), whole, fraction)
    }
}

impl<'de> Deserialize<'de> for Decimal {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(input)?).map_err(serde::de::Error::custom)
    }
}

/// Typed wire predicates shared by both classified operations. All supplied
/// criteria must match the same assignment; unknown values match none of them.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Predicate {
    Text {
        value: String,
    },
    Enum {
        value: String,
    },
    Integer {
        value: i32,
    },
    Boolean {
        value: bool,
    },
    Decimal {
        value: Decimal,
        unit: String,
    },
    IntegerInterval {
        min: i32,
        max: i32,
    },
    DecimalInterval {
        min: Decimal,
        max: Decimal,
        unit: String,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct Criterion {
    pub attribute_id: Uuid,
    #[serde(flatten)]
    pub predicate: Predicate,
}

pub(crate) fn validate(criteria: &[Criterion]) -> Result<(), ValidationError> {
    if criteria.len() > 4 {
        return Err(ValidationError::Criteria);
    }
    for (index, criterion) in criteria.iter().enumerate() {
        if criterion.attribute_id.is_nil()
            || criteria[..index]
                .iter()
                .any(|seen| seen.attribute_id == criterion.attribute_id)
        {
            return Err(ValidationError::AttributeId);
        }
        match &criterion.predicate {
            Predicate::Text { value } | Predicate::Enum { value } if !valid_name(value) => {
                return Err(ValidationError::FacetValue);
            }
            Predicate::IntegerInterval { min, max } if min > max => {
                return Err(ValidationError::Interval);
            }
            Predicate::DecimalInterval { min, max, .. } if min.key() > max.key() => {
                return Err(ValidationError::Interval);
            }
            Predicate::Decimal { unit, .. } | Predicate::DecimalInterval { unit, .. }
                if !valid_unit(unit) =>
            {
                return Err(ValidationError::Unit);
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn valid_unit(unit: &str) -> bool {
    (1..=16).contains(&unit.len())
        && unit.starts_with(|c: char| c.is_ascii_uppercase())
        && valid_sku(unit)
}

pub(crate) fn boolean_header(criteria: &[Criterion]) -> Option<(&'static str, &'static str)> {
    criteria
        .iter()
        .any(|criterion| matches!(criterion.predicate, Predicate::Boolean { .. }))
        .then_some(BOOLEAN)
}

#[derive(Clone, Debug)]
pub enum ClassifiedFilter {
    /// Includes current assignments with unknown optional values.
    All,
    Criteria(Vec<Criterion>),
    /// Exact containment of one choice in a recorded multi-select value.
    Contains {
        attribute_id: Uuid,
        choice: String,
    },
}

/// GET query parameters. `criteria` is one JSON string; let the HTTP client
/// URL-encode it once, along with the other parameters.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ClassifiedQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    attribute_id: Option<Uuid>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct ClassifiedBrowse {
    pub(super) continuation: ContinuationScope,
    class: ClassRevision,
    query: ClassifiedQuery,
    opt_in: Option<(&'static str, &'static str)>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum QueryError {
    Invalid(ValidationError),
    Json(serde_json::Error),
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(error) => error.fmt(formatter),
            Self::Json(_) => formatter.write_str("could not encode Article catalog criteria"),
        }
    }
}

impl std::error::Error for QueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(error) => Some(error),
            Self::Json(error) => Some(error),
        }
    }
}

impl From<ValidationError> for QueryError {
    fn from(error: ValidationError) -> Self {
        Self::Invalid(error)
    }
}

impl ClassifiedBrowse {
    pub fn new(
        class: ClassRevision,
        filter: ClassifiedFilter,
        page_limit: Option<u8>,
    ) -> Result<Self, QueryError> {
        limit(page_limit, 50)?;
        let mut query = ClassifiedQuery {
            limit: page_limit,
            ..ClassifiedQuery::default()
        };
        let opt_in = match filter {
            ClassifiedFilter::All => None,
            ClassifiedFilter::Criteria(criteria) => {
                validate(&criteria)?;
                match criteria.as_slice() {
                    [] => {}
                    [
                        Criterion {
                            attribute_id,
                            predicate: Predicate::Text { value },
                        },
                    ] => query.set_single(*attribute_id, "text", value.clone()),
                    [
                        Criterion {
                            attribute_id,
                            predicate: Predicate::Enum { value },
                        },
                    ] => query.set_single(*attribute_id, "enum", value.clone()),
                    _ => {
                        query.criteria =
                            Some(serde_json::to_string(&criteria).map_err(QueryError::Json)?);
                    }
                }
                boolean_header(&criteria)
            }
            ClassifiedFilter::Contains {
                attribute_id,
                choice,
            } => {
                if attribute_id.is_nil() {
                    return Err(ValidationError::AttributeId.into());
                }
                if !(1..=32).contains(&choice.len())
                    || !choice.starts_with(|c: char| c.is_ascii_lowercase())
                    || !choice.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'-' | b'_')
                    })
                {
                    return Err(ValidationError::FacetValue.into());
                }
                query.set_single(attribute_id, "multi_select", choice);
                Some(MULTI_SELECT)
            }
        };
        Ok(Self {
            continuation: ContinuationScope::FirstPage,
            class,
            query,
            opt_in,
        })
    }

    pub fn path(&self) -> String {
        self.class.articles_path()
    }

    pub fn query(&self) -> &ClassifiedQuery {
        &self.query
    }

    /// Required classification variant header, if any. This grants no permission.
    pub fn opt_in_header(&self) -> Option<(&'static str, &'static str)> {
        self.opt_in
    }

    pub fn next(&self, page: &ClassifiedPage) -> Result<Option<Self>, ValidationError> {
        let Some(after) = page.next_after else {
            return Ok(None);
        };
        if after.is_nil()
            || page.items.last().map(|row| row.article.id) != Some(after)
            || self.query.after.is_some_and(|previous| after <= previous)
        {
            return Err(ValidationError::Position);
        }
        let mut next = self.clone();
        next.continuation = ContinuationScope::Unbound;
        next.query.after = Some(after);
        Ok(Some(next))
    }
}

impl ClassifiedQuery {
    fn set_single(&mut self, attribute_id: Uuid, kind: &'static str, value: String) {
        self.attribute_id = Some(attribute_id);
        self.kind = Some(kind);
        self.value = Some(value);
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ClassifiedArticle {
    #[serde(flatten)]
    pub article: Article,
    /// Revision of the current assignment, independent of the Article and class.
    pub assignment_revision: i32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ClassifiedPage {
    pub items: Vec<ClassifiedArticle>,
    #[serde(default, deserialize_with = "present_id")]
    next_after: Option<Uuid>,
}

fn present_id<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Uuid>, D::Error> {
    Uuid::deserialize(deserializer).map(Some)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassifiedSort {
    #[default]
    Relevance,
    Name,
    Sku,
}

/// POST body for text search within an exact class revision. Use `path()` for
/// the route and keep scope and opt-in headers across pages.
#[derive(Clone, Debug, Serialize)]
pub struct ClassifiedSearch {
    #[serde(skip)]
    pub(super) continuation: ContinuationScope,
    #[serde(skip)]
    class: ClassRevision,
    query: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    criteria: Vec<Criterion>,
    sort: ClassifiedSort,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<SearchPosition>,
}

impl ClassifiedSearch {
    pub fn new(
        class: ClassRevision,
        query: String,
        criteria: Vec<Criterion>,
        sort: ClassifiedSort,
        page_limit: Option<u8>,
    ) -> Result<Self, ValidationError> {
        limit(page_limit, 50)?;
        search_text(&query)?;
        validate(&criteria)?;
        Ok(Self {
            continuation: ContinuationScope::FirstPage,
            class,
            query,
            criteria,
            sort,
            limit: page_limit,
            after: None,
        })
    }

    pub fn path(&self) -> String {
        format!("{}:search", self.class.articles_path())
    }

    pub fn opt_in_header(&self) -> Option<(&'static str, &'static str)> {
        boolean_header(&self.criteria)
    }

    /// `None` ends the traversal. Older owners can report `page.truncated`
    /// even when the page is empty or terminal.
    pub fn next(&self, page: &ClassifiedSearchPage) -> Result<Option<Self>, ValidationError> {
        let Some(after) = &page.next_after else {
            return Ok(None);
        };
        after.validate(
            self.after.as_ref(),
            page.items.last().map(|row| &row.article),
        )?;
        Ok(Some(Self {
            continuation: ContinuationScope::Unbound,
            after: Some(after.clone()),
            ..self.clone()
        }))
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ClassifiedSearchPage {
    pub items: Vec<ClassifiedArticle>,
    #[serde(deserialize_with = "nullable")]
    next_after: Option<SearchPosition>,
    /// Older owners may have evaluated only a bounded candidate window. This
    /// does not indicate whether there is another page.
    pub truncated: bool,
}
