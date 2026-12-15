use super::{
    ClientError, Page, Request, catalog_page, catalog_request, check_continuation, detail_request,
    matching_detail, sku_request,
};
use crate::{ArticleDetail, CatalogPage, CatalogRequest, OwnerError, Scope, valid_article};
use erp4us_owner_http::hyper_transport::{
    Error, HeaderValue, JsonResponseError, Peer, check_no_store_json_response,
};
use serde::de::DeserializeOwned;
use uuid::Uuid;

const DETAIL_MAX_BYTES: usize = 4 * 1024;
const CATALOG_TEN_ROWS_MAX_BYTES: usize = 64 * 1024;

/// Read-only Master Data client over the SDK's bounded internal Hyper transport.
///
/// Bind this client to a verified caller's original Authorization value and
/// selected tenant/company. The configured peer must be a trusted Master Data
/// endpoint on a private HTTP boundary. Master Data authorizes every exchange.
pub struct AsyncClient<'a> {
    peer: &'a Peer,
    bearer: &'a HeaderValue,
    scope: Scope,
}

impl<'a> AsyncClient<'a> {
    pub fn new(peer: &'a Peer, bearer: &'a HeaderValue, scope: Scope) -> Self {
        Self {
            peer,
            bearer,
            scope,
        }
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// Exact, case-sensitive lookup. A scoped miss is `OwnerError::NotFound`.
    pub async fn find_by_sku(&self, sku: &str) -> Result<ArticleDetail, ClientError<Error>> {
        let detail = self.read(sku_request(sku)?, DETAIL_MAX_BYTES).await?;
        matching_detail(self.scope, detail, |article| {
            article.sku == sku && valid_article(article)
        })
    }

    pub async fn detail(&self, id: Uuid) -> Result<ArticleDetail, ClientError<Error>> {
        let detail = self.read(detail_request(id)?, DETAIL_MAX_BYTES).await?;
        matching_detail(self.scope, detail, |article| {
            article.id == id && valid_article(article)
        })
    }

    /// Read one live catalog page, including owner-supplied management facts.
    /// Pass the returned continuation to the same scoped client. Classification
    /// filters are rejected locally; use the synchronous client for those reads.
    pub async fn catalog(
        &self,
        request: &CatalogRequest,
    ) -> Result<Page<CatalogPage, CatalogRequest>, ClientError<Error>> {
        check_continuation(self.scope, request.continuation)?;
        if request.has_classification() {
            return Err(ClientError::ClassificationUnsupported);
        }
        let limit = request.page_limit();
        let max_bytes = CATALOG_TEN_ROWS_MAX_BYTES * limit.max(10) / 10;
        let page: CatalogPage = self.read(catalog_request(request)?, max_bytes).await?;
        if page.items.len() > limit || page.items.iter().any(|item| !valid_article(&item.article)) {
            return Err(ClientError::InvalidResponse);
        }
        catalog_page(self.scope, request, page)
    }

    async fn read<R: DeserializeOwned>(
        &self,
        request: Request,
        max_bytes: usize,
    ) -> Result<R, ClientError<Error>> {
        if self.scope.tenant_id.is_nil() || self.scope.organization_id.is_nil() {
            return Err(ClientError::ScopeMismatch);
        }
        // The shared adapter accepts plain JSON exchanges. Fail closed if a
        // future operation adds per-request instructions to this read path.
        if request.opt_in_headers().next().is_some() {
            return Err(ClientError::ClassificationUnsupported);
        }
        if request.image_http().is_some() {
            return Err(ClientError::ImageHttpUnsupported);
        }
        let expected = &[200];
        let result = self
            .peer
            .send(self.bearer, self.scope, request.http, max_bytes, expected)
            .await;
        check_no_store_json_response(result, max_bytes, expected).map_err(|error| match error {
            JsonResponseError::Transport(error) => ClientError::Transport(error),
            JsonResponseError::Status(status) => {
                ClientError::Owner(OwnerError::from_status(status))
            }
            JsonResponseError::ResponseTooLarge => ClientError::ResponseTooLarge,
            JsonResponseError::InvalidResponse => ClientError::InvalidResponse,
        })
    }
}
