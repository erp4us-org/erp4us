use crate::{ContinuationScope, ValidationError, limit};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Registration allows only the two initial lifecycle states.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InitialLifecycle {
    Draft,
    Active,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Lifecycle {
    Draft,
    Active,
    PhaseOut,
    Obsolete,
    Blocked,
}

/// Advice reported by Master Data for new documents.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NewDocumentUse {
    Allowed,
    Discouraged,
    Denied,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StandardKind {
    Regular,
    StandardPart,
    CompanyStandard,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ManagementSnapshot {
    pub lifecycle: Lifecycle,
    pub standard_kind: StandardKind,
    pub standard_references: Vec<String>,
    pub preferred: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ArticleManagement {
    pub article_id: Uuid,
    pub article_revision: u32,
    #[serde(flatten)]
    pub facts: ManagementSnapshot,
    pub lifecycle_reason: Option<String>,
    pub lifecycle_changed_at: Option<String>,
    pub lifecycle_changed_by: Option<Uuid>,
    pub new_document_use: NewDocumentUse,
    pub policy_changed_at: Option<String>,
    pub policy_changed_by: Option<Uuid>,
    pub image_count: u32,
    pub primary_image_id: Option<Uuid>,
    pub images_revision: u32,
    pub replacement_count: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct LifecycleChange {
    pub lifecycle: Lifecycle,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Replaces all policy fields. Master Data normalizes references and checks
/// the current lifecycle and policy rules.
#[derive(Clone, Debug, Serialize)]
pub struct PolicyChange {
    pub standard_kind: StandardKind,
    pub standard_references: Vec<String>,
    pub preferred: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ManagementChangeKind {
    Lifecycle,
    Policy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ManagementHistoryEntry {
    pub article_revision: u32,
    pub kind: ManagementChangeKind,
    pub before: ManagementSnapshot,
    pub after: ManagementSnapshot,
    pub reason: Option<String>,
    pub preference_cleared: bool,
    pub actor: Uuid,
    pub at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ManagementHistory {
    pub items: Vec<ManagementHistoryEntry>,
    next_before_revision: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ManagementHistoryRequest {
    #[serde(skip)]
    pub(crate) continuation: ContinuationScope,
    #[serde(skip)]
    pub(crate) article_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    before_revision: Option<u32>,
}

impl ManagementHistoryRequest {
    pub fn new(article_id: Uuid, page_limit: Option<u8>) -> Result<Self, ValidationError> {
        limit(page_limit, 50)?;
        Ok(Self {
            continuation: ContinuationScope::FirstPage,
            article_id,
            limit: page_limit,
            before_revision: None,
        })
    }

    pub(crate) fn next(&self, page: &ManagementHistory) -> Result<Option<Self>, ValidationError> {
        let mut previous = self.before_revision;
        for item in &page.items {
            if item.article_revision < 2 || previous.is_some_and(|rev| item.article_revision >= rev)
            {
                return Err(ValidationError::Position);
            }
            previous = Some(item.article_revision);
        }
        let Some(before) = page.next_before_revision else {
            return Ok(None);
        };
        if page.items.last().map(|item| item.article_revision) != Some(before) {
            return Err(ValidationError::Position);
        }
        Ok(Some(Self {
            before_revision: Some(before),
            ..self.clone()
        }))
    }
}
