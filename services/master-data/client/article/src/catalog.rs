use crate::classified::{boolean_header, validate};
use crate::pageable::{SearchPosition, complete};
use crate::{
    Article, ClassRevision, ClassifiedSort, ContinuationScope, Criterion, ImageThumbnail,
    Lifecycle, ManagementSnapshot, NewDocumentUse, StandardKind, ValidationError, limit, nullable,
    search_text,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const CATALOG_PATH: &str = "/v1/articles:catalog";

#[derive(Clone, Debug, Default, Serialize)]
pub struct CatalogFilters {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lifecycle: Vec<Lifecycle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub standard_kind: Vec<StandardKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standard_reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_image: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_replacement: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogClassification {
    class_id: Uuid,
    class_revision: i32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    criteria: Vec<Criterion>,
}

impl CatalogClassification {
    pub fn new(class: ClassRevision, criteria: Vec<Criterion>) -> Result<Self, ValidationError> {
        validate(&criteria)?;
        let (class_id, class_revision) = class.parts();
        Ok(Self {
            class_id,
            class_revision,
            criteria,
        })
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CatalogOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    pub filters: CatalogFilters,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification: Option<CatalogClassification>,
    pub sort: ClassifiedSort,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u8>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CatalogRequest {
    #[serde(skip)]
    pub(crate) continuation: ContinuationScope,
    #[serde(flatten)]
    options: CatalogOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<SearchPosition>,
}

impl CatalogRequest {
    pub fn new(options: CatalogOptions) -> Result<Self, ValidationError> {
        limit(options.limit, 50)?;
        if let Some(query) = &options.query {
            search_text(query)?;
        }
        Ok(Self {
            continuation: ContinuationScope::FirstPage,
            options,
            after: None,
        })
    }

    pub(crate) fn opt_in_header(&self) -> Option<(&'static str, &'static str)> {
        boolean_header(&self.options.classification.as_ref()?.criteria)
    }

    #[cfg(feature = "hyper-transport")]
    pub(crate) fn has_classification(&self) -> bool {
        self.options.classification.is_some()
    }

    #[cfg(feature = "hyper-transport")]
    pub(crate) fn page_limit(&self) -> usize {
        usize::from(self.options.limit.unwrap_or(25))
    }

    pub(crate) fn next(&self, page: &CatalogPage) -> Result<Option<Self>, ValidationError> {
        let Some(after) = &page.next_after else {
            return Ok(None);
        };
        after.validate(
            self.after.as_ref(),
            page.items.last().map(|item| &item.article),
        )?;
        Ok(Some(Self {
            after: Some(after.clone()),
            ..self.clone()
        }))
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogPage {
    pub items: Vec<CatalogItem>,
    #[serde(deserialize_with = "nullable")]
    next_after: Option<SearchPosition>,
    #[serde(deserialize_with = "complete")]
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogItem {
    #[serde(flatten)]
    pub article: Article,
    pub management: CatalogManagement,
    pub primary_image: Option<PrimaryImage>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogManagement {
    #[serde(flatten)]
    pub facts: ManagementSnapshot,
    pub lifecycle_reason: Option<String>,
    pub lifecycle_changed_at: Option<String>,
    pub new_document_use: NewDocumentUse,
    pub has_image: bool,
    pub image_count: u32,
    pub replacement_count: u32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PrimaryImage {
    pub id: Uuid,
    pub alt_text: String,
    pub width: u32,
    pub height: u32,
    /// Owner-supplied reference, never followed by the client.
    pub content_url: String,
    pub thumbnail: Option<ImageThumbnail>,
}
