use crate::{Article, BROWSE_PATH, Scope, ValidationError, valid_name, valid_sku};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const REGISTER_PATH: &str = "/v1/articles:register";

/// GET the Article in the same scope as the list or search result.
pub fn article_path(id: Uuid) -> String {
    format!("{BROWSE_PATH}/{id}")
}

/// The full Article representation returned by detail, register and rename.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ArticleDetail {
    #[serde(flatten)]
    pub article: Article,
    pub tenant_id: Uuid,
    pub organization_id: Uuid,
    pub created_by: Uuid,
    pub schema_version: u32,
    /// Owner-supplied RFC 3339 timestamp.
    pub created_at: String,
}

impl ArticleDetail {
    pub fn scope(&self) -> Scope {
        Scope {
            tenant_id: self.tenant_id,
            organization_id: self.organization_id,
        }
    }
}

/// POST JSON to [`REGISTER_PATH`]. Decode [`ArticleDetail`] on HTTP 201.
#[derive(Clone, Debug, Serialize)]
pub struct RegisterArticle {
    pub(super) sku: String,
    pub(super) name: String,
}

impl RegisterArticle {
    pub fn new(sku: String, name: String) -> Result<Self, ValidationError> {
        if !valid_sku(&sku) {
            return Err(ValidationError::Sku);
        }
        if !valid_name(&name) {
            return Err(ValidationError::Name);
        }
        Ok(Self { sku, name })
    }
}

/// POST JSON to [`Self::path`]. Decode [`ArticleDetail`] on HTTP 200.
#[derive(Clone, Debug, Serialize)]
pub struct RenameArticle {
    #[serde(skip)]
    pub(super) scope: Scope,
    #[serde(skip)]
    pub(super) id: Uuid,
    #[serde(skip)]
    pub(super) sku: String,
    #[serde(rename = "expectedRevision")]
    pub(super) expected_revision: u32,
    pub(super) name: String,
}

impl RenameArticle {
    /// Use the revision actually read for the edit. The owner checks whether
    /// it is current; on conflict or an uncertain write, read back before retrying.
    pub fn new(detail: &ArticleDetail, name: String) -> Result<Self, ValidationError> {
        if !valid_name(&name) {
            return Err(ValidationError::Name);
        }
        let revision = detail.article.revision;
        if revision == 0 || revision == u32::MAX {
            return Err(ValidationError::Revision);
        }
        Ok(Self {
            scope: detail.scope(),
            id: detail.article.id,
            sku: detail.article.sku.clone(),
            expected_revision: revision,
            name,
        })
    }

    pub fn path(&self) -> String {
        format!("{}/rename", article_path(self.id))
    }
}
