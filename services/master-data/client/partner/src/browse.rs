use crate::{Partner, Role, Scope, ValidationError, valid_code, valid_text};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Code,
    Name,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct BrowseOptions {
    pub role: Option<Role>,
    pub query: Option<String>,
    pub sort: Sort,
    pub limit: Option<u8>,
}

/// GET query parameters, including the owner position on a continuation.
#[derive(Clone, Debug, Serialize)]
pub struct Browse {
    #[serde(skip)]
    pub(crate) continuation_scope: Option<Scope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<Role>,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<String>,
    sort: Sort,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BrowsePage {
    pub items: Vec<Partner>,
    // The field is required even when its value is null.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_after: Option<String>,
}

/// The returned position cannot continue the current traversal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidPosition;

impl std::fmt::Display for InvalidPosition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("invalid or non-advancing partner catalog position")
    }
}

impl std::error::Error for InvalidPosition {}

impl Browse {
    pub fn new(options: BrowseOptions) -> Result<Self, ValidationError> {
        if options
            .limit
            .is_some_and(|limit| !(1..=50).contains(&limit))
        {
            return Err(ValidationError::Limit);
        }
        if options
            .query
            .as_deref()
            .is_some_and(|text| !valid_text(text))
        {
            return Err(ValidationError::Query);
        }
        Ok(Self {
            continuation_scope: None,
            role: options.role,
            query: options.query,
            sort: options.sort,
            limit: options.limit,
            after: None,
            after_name: None,
        })
    }

    /// Use the response to this request, in the same scope. Pages are live and
    /// an intervening edit can move a row across the cursor.
    pub fn next(&self, page: &BrowsePage) -> Result<Option<Self>, InvalidPosition> {
        let Some(after) = &page.next_after else {
            return Ok(None);
        };
        let last = page.items.last().ok_or(InvalidPosition)?;
        let name = (self.sort == Sort::Name).then_some(&last.name);
        if after != &last.code
            || !valid_code(after)
            || name.is_some_and(|name| !valid_text(name))
            || self
                .after
                .as_ref()
                .is_some_and(|previous| (name, after) <= (self.after_name.as_ref(), previous))
        {
            return Err(InvalidPosition);
        }
        Ok(Some(Self {
            continuation_scope: Some(last.scope()),
            after: Some(after.clone()),
            after_name: name.cloned(),
            ..self.clone()
        }))
    }
}
