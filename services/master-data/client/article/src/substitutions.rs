use crate::Lifecycle;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SubstitutionStatus {
    Approved,
    Withdrawn,
}

/// Complete replacement facts, including optional ISO calendar dates as
/// provided by the caller. Master Data decides validity and eligibility.
#[derive(Clone, Debug, Serialize)]
pub struct SubstitutionChange {
    pub status: SubstitutionStatus,
    pub preferred: bool,
    pub reason: String,
    pub applicability: Option<String>,
    pub valid_from: Option<String>,
    pub valid_until: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ArticleSubstitution {
    pub id: Uuid,
    pub replaced_article_id: Uuid,
    pub replacement_article_id: Uuid,
    /// Relation revision, independent of both Articles' revisions.
    pub revision: u32,
    pub status: SubstitutionStatus,
    pub preferred: bool,
    pub reason: String,
    pub applicability: Option<String>,
    pub valid_from: Option<String>,
    pub valid_until: Option<String>,
    pub updated_by: Uuid,
    pub updated_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SubstitutionArticle {
    pub id: Uuid,
    pub sku: String,
    pub name: String,
    pub lifecycle: Lifecycle,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SubstitutionRelation {
    pub substitution: ArticleSubstitution,
    pub article: SubstitutionArticle,
    pub usable_now: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RecommendationBasis {
    Preferred,
    FirstUsable,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SubstitutionRecommendation {
    pub article_id: Uuid,
    pub sku: String,
    pub name: String,
    pub basis: RecommendationBasis,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ArticleSubstitutions {
    pub article_id: Uuid,
    pub lifecycle: Lifecycle,
    pub needs_replacement: bool,
    pub replaced_by: Vec<SubstitutionRelation>,
    pub replaces: Vec<SubstitutionRelation>,
    pub replaces_truncated: bool,
    pub recommendation: Option<SubstitutionRecommendation>,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct SubstitutionQuery {
    pub include_withdrawn: bool,
}
