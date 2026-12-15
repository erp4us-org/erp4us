use crate::{
    Article, ContinuationScope, ValidationError, limit, nullable, search_text, valid_name,
    valid_sku,
};
use serde::{Deserialize, Deserializer, Serialize};

pub use crate::ClassifiedSort as SearchSort;

pub const SEARCH_PAGE_PATH: &str = "/v1/articles:search-page";

/// POST body for pageable SKU/name search. The owner puts an exact ASCII
/// case-insensitive SKU first, then applies the selected sort and SKU ties.
#[derive(Clone, Debug, Serialize)]
pub struct SearchPageRequest {
    #[serde(skip)]
    pub(super) continuation: ContinuationScope,
    query: String,
    sort: SearchSort,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<SearchPosition>,
}

impl SearchPageRequest {
    pub fn new(
        query: String,
        sort: SearchSort,
        page_limit: Option<u8>,
    ) -> Result<Self, ValidationError> {
        limit(page_limit, 50)?;
        search_text(&query)?;
        Ok(Self {
            continuation: ContinuationScope::FirstPage,
            query,
            sort,
            limit: page_limit,
            after: None,
        })
    }

    /// Replay the owner's position with the same scope, text and sort. Each
    /// page is a live read; a catalog change may move rows across the position.
    pub fn next(&self, page: &SearchPage) -> Result<Option<Self>, ValidationError> {
        let Some(after) = &page.next_after else {
            return Ok(None);
        };
        after.validate(self.after.as_ref(), page.items.last())?;
        Ok(Some(Self {
            continuation: ContinuationScope::Unbound,
            after: Some(after.clone()),
            ..self.clone()
        }))
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct SearchPage {
    pub items: Vec<Article>,
    #[serde(deserialize_with = "nullable")]
    next_after: Option<SearchPosition>,
    /// Always false in the pageable contract. An incomplete read is a 503.
    #[serde(deserialize_with = "complete")]
    pub truncated: bool,
}

pub(crate) fn complete<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    if bool::deserialize(deserializer)? {
        return Err(serde::de::Error::custom(
            "pageable Article search is not truncated",
        ));
    }
    Ok(false)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SearchPosition {
    sku: String,
    name: String,
}

impl SearchPosition {
    pub(crate) fn validate(
        &self,
        previous: Option<&Self>,
        last: Option<&Article>,
    ) -> Result<(), ValidationError> {
        let last = last.ok_or(ValidationError::Position)?;
        if self.sku != last.sku
            || self.name != last.name
            || !valid_sku(&self.sku)
            || !valid_name(&self.name)
            || previous == Some(self)
        {
            return Err(ValidationError::Position);
        }
        Ok(())
    }
}
