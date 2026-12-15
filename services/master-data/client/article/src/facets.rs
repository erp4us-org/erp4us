use crate::{
    ClassRevision, Criterion, Decimal, QueryError,
    classified::{valid_unit, validate},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

pub const FACETS_MAX_BYTES: usize = 256 * 1024;
pub(crate) const ADDITIONAL_FACET_HEADERS: &[(&str, &str)] = &[
    ("X-Erp4us-Classification-Constraints", "numeric-range"),
    crate::classified::MULTI_SELECT,
];

/// Summarize the current assignments of exactly one published class revision.
/// A criterion must match the assignment; unknown values match none.
#[derive(Clone, Debug, Serialize)]
pub struct FacetQuery {
    #[serde(skip)]
    class: ClassRevision,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria: Option<String>,
}

impl FacetQuery {
    pub fn new(class: ClassRevision, criteria: &[Criterion]) -> Result<Self, QueryError> {
        validate(criteria)?;
        let criteria = if criteria.is_empty() {
            None
        } else {
            Some(serde_json::to_string(criteria).map_err(QueryError::Json)?)
        };
        Ok(Self { class, criteria })
    }

    pub fn path(&self) -> String {
        let (id, revision) = self.class.parts();
        format!("/v1/classification/classes/{id}/revisions/{revision}/facets")
    }

    pub(crate) fn matches(&self, summary: &FacetSummary) -> bool {
        self.class.parts() == (summary.class_id, summary.class_revision)
            && summary.attributes.len() <= 16
            && {
                let mut ids = HashSet::new();
                summary
                    .attributes
                    .iter()
                    .all(|facet| ids.insert(facet.attribute_id) && facet.valid(summary.articles))
            }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct FacetSummary {
    pub class_id: Uuid,
    pub class_revision: i32,
    /// Matching assignments of this class revision, never the full catalog.
    pub articles: u64,
    /// Visible definitions in class slot order.
    pub attributes: Vec<Facet>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Facet {
    pub attribute_id: Uuid,
    pub name: String,
    pub required: bool,
    pub recorded: u64,
    pub unknown: u64,
    #[serde(flatten)]
    pub kind: FacetKind,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FacetKind {
    Text,
    Integer {
        min: Option<i32>,
        max: Option<i32>,
    },
    Decimal {
        unit: String,
        min: Option<Decimal>,
        max: Option<Decimal>,
    },
    Boolean {
        values: Vec<FacetCount<bool>>,
    },
    Enum {
        values: Vec<FacetCount<String>>,
    },
    MultiSelect {
        values: Vec<FacetCount<String>>,
    },
}

#[derive(Clone, Debug, Deserialize)]
pub struct FacetCount<T> {
    pub value: T,
    /// Zero is a known count for an allowed value.
    pub count: u64,
}

impl Facet {
    fn valid(&self, articles: u64) -> bool {
        if self.attribute_id.is_nil()
            || !crate::valid_name(&self.name)
            || self.recorded.checked_add(self.unknown) != Some(articles)
        {
            return false;
        }
        match &self.kind {
            FacetKind::Text => true,
            FacetKind::Integer { min, max } => self.bounds(
                min.zip(*max).map(|(min, max)| min <= max),
                min.is_none() && max.is_none(),
            ),
            FacetKind::Decimal { unit, min, max } => {
                valid_unit(unit)
                    && self.bounds(
                        min.as_ref()
                            .zip(max.as_ref())
                            .map(|(min, max)| min.key() <= max.key()),
                        min.is_none() && max.is_none(),
                    )
            }
            FacetKind::Boolean { values } => values.len() == 2 && self.counts(values, false),
            FacetKind::Enum { values } => self.counts(values, false),
            FacetKind::MultiSelect { values } => self.counts(values, true),
        }
    }

    fn bounds(&self, ordered: Option<bool>, both_absent: bool) -> bool {
        if self.recorded == 0 {
            both_absent
        } else {
            ordered == Some(true)
        }
    }

    fn counts<T: Eq + std::hash::Hash>(
        &self,
        values: &[FacetCount<T>],
        multi_select: bool,
    ) -> bool {
        let mut seen = HashSet::new();
        (1..=16).contains(&values.len())
            && values
                .iter()
                .all(|value| value.count <= self.recorded && seen.insert(&value.value))
            && (multi_select
                || values
                    .iter()
                    .try_fold(0_u64, |sum, value| sum.checked_add(value.count))
                    == Some(self.recorded))
    }
}
