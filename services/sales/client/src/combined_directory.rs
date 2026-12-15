use crate::{
    AsyncClient, DirectoryFilter, Error, Method, Order, OrderNumber, OrderState, PartialOrder,
    PartialOrderState, Request, Scope, ValidationError, client::check_scope,
};
use erp4us_owner_http::{ExchangeError, NoStoreJsonError, ResponseWithMetadata, check_exchange};
use serde::{Deserialize, Serialize};
use std::future::Future;
use uuid::Uuid;

pub const COMBINED_DIRECTORY_PATH: &str = "/v1/sales/order-directory/combined";
/// Collected-body ceiling for a page of up to 50 detail snapshots. The
/// adapter must also enforce this limit while collecting the HTTP response.
pub const COMBINED_DIRECTORY_MAX_BYTES: usize = 2 * 1024 * 1024;

/// At most one exact filter. The owner defaults to 25 rows when `limit` is omitted.
#[derive(Clone, Debug, Serialize)]
pub struct CombinedDirectoryQuery {
    #[serde(flatten)]
    filter: Option<DirectoryFilter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
}

impl CombinedDirectoryQuery {
    pub fn new(
        filter: Option<DirectoryFilter>,
        limit: Option<u8>,
    ) -> Result<Self, ValidationError> {
        if limit.is_some_and(|limit| !(1..=50).contains(&limit)) {
            return Err(ValidationError::Limit);
        }
        if let Some(filter) = &filter {
            filter.validate()?;
        }
        Ok(Self { filter, limit })
    }

    fn exact_number(&self) -> bool {
        matches!(self.filter, Some(DirectoryFilter::OrderNumber(_)))
    }
}

/// An owner snapshot. The row identity is the variant and `order.id`.
/// Confirmation describes Sales only, without fulfillment evidence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum CombinedDirectoryEntry {
    Legacy {
        /// Explicitly null for drafts and pre-numbering confirmations.
        #[serde(deserialize_with = "Deserialize::deserialize")]
        order_number: Option<OrderNumber>,
        order: Order,
    },
    PartialDelivery {
        /// Explicitly null for drafts; otherwise equal to the detail number.
        #[serde(deserialize_with = "Deserialize::deserialize")]
        order_number: Option<OrderNumber>,
        order: PartialOrder,
    },
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Kind {
    Legacy,
    PartialDelivery,
}

type Position = (Uuid, Kind);

impl CombinedDirectoryEntry {
    fn position(&self) -> Position {
        match self {
            Self::Legacy { order, .. } => (order.id, Kind::Legacy),
            Self::PartialDelivery { order, .. } => (order.id, Kind::PartialDelivery),
        }
    }

    fn matches(&self, filter: Option<&DirectoryFilter>) -> bool {
        let (id, number, customer, lines) = match self {
            Self::Legacy {
                order_number,
                order,
            } => {
                if order.state == OrderState::Draft && order_number.is_some() {
                    return false;
                }
                (
                    order.id,
                    order_number,
                    &order.customer,
                    std::slice::from_ref(&order.line),
                )
            }
            Self::PartialDelivery {
                order_number,
                order,
            } => {
                let detail_number = match &order.state {
                    PartialOrderState::Draft => None,
                    PartialOrderState::Confirmed { order_number, .. } => Some(order_number),
                };
                if order_number.as_ref() != detail_number {
                    return false;
                }
                (
                    order.id,
                    order_number,
                    &order.customer,
                    order.lines.as_slice(),
                )
            }
        };
        match filter {
            None => true,
            Some(DirectoryFilter::OrderNumber(expected)) => number.as_ref() == Some(expected),
            Some(DirectoryFilter::OrderId(expected)) => id == *expected,
            Some(DirectoryFilter::CustomerId(expected)) => customer.id == *expected,
            Some(DirectoryFilter::CustomerCode(expected)) => customer.code == *expected,
            Some(DirectoryFilter::Sku(expected)) => lines.iter().any(|line| line.sku == *expected),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageWire {
    items: Vec<CombinedDirectoryEntry>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ambiguity {
    #[serde(rename = "code")]
    _code: AmbiguityCode,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AmbiguityCode {
    AmbiguousOrderNumber,
}

/// Live page ordered by UUID, with legacy before partial-delivery for equal
/// UUIDs. Continue with `AsyncClient::next_combined_page` in the same scope.
#[derive(Debug)]
pub struct CombinedDirectoryPage {
    items: Vec<CombinedDirectoryEntry>,
    next_after: Option<String>,
    query: CombinedDirectoryQuery,
    scope: Scope,
}

impl CombinedDirectoryPage {
    pub fn items(&self) -> &[CombinedDirectoryEntry] {
        &self.items
    }

    /// Opaque owner cursor. Use the page itself to continue the search.
    pub fn next_after(&self) -> Option<&str> {
        self.next_after.as_deref()
    }

    fn validated(
        scope: Scope,
        query: &CombinedDirectoryQuery,
        mut previous: Option<Position>,
        wire: PageWire,
    ) -> Option<Self> {
        let limit = usize::from(query.limit.unwrap_or(25));
        if wire.items.len() > limit
            || (query.exact_number() && (wire.items.len() > 1 || wire.next_after.is_some()))
        {
            return None;
        }
        for item in &wire.items {
            let position = item.position();
            if previous.is_some_and(|previous| position <= previous)
                || !item.matches(query.filter.as_ref())
            {
                return None;
            }
            previous = Some(position);
        }
        if let Some(cursor) = &wire.next_after {
            let (id, kind) = wire.items.last()?.position();
            let kind = match kind {
                Kind::Legacy => "legacy",
                Kind::PartialDelivery => "partial-delivery",
            };
            if wire.items.len() != limit || *cursor != format!("{id}:{kind}") {
                return None;
            }
        }
        Some(Self {
            items: wire.items,
            next_after: wire.next_after,
            query: query.clone(),
            scope,
        })
    }
}

impl<T, F, E> AsyncClient<T>
where
    T: Fn(Scope, Request, usize) -> F,
    F: Future<Output = Result<ResponseWithMetadata, E>>,
{
    /// Lists scoped legacy and (when enabled by Sales) partial-delivery rows.
    /// Uses `sales.order.read` and sends one request with no client-side retry.
    pub async fn combined_directory(
        &self,
        query: &CombinedDirectoryQuery,
    ) -> Result<CombinedDirectoryPage, Error<E>> {
        self.read_combined_directory(query, None).await
    }

    /// Resolve an exact business number. `None` means no visible match;
    /// multiple matches are returned as `Error::AmbiguousOrderNumber`.
    pub async fn lookup_order_number(
        &self,
        number: &OrderNumber,
    ) -> Result<Option<CombinedDirectoryEntry>, Error<E>> {
        let query = CombinedDirectoryQuery {
            filter: Some(DirectoryFilter::OrderNumber(number.clone())),
            limit: Some(1),
        };
        let page = self.combined_directory(&query).await?;
        Ok(page.items.into_iter().next())
    }

    /// Continue with the verified owner cursor and the original filter and limit.
    pub async fn next_combined_page(
        &self,
        page: &CombinedDirectoryPage,
    ) -> Result<Option<CombinedDirectoryPage>, Error<E>> {
        if self.transport.scope() != page.scope {
            return Err(Error::InvalidInput(ValidationError::Scope));
        }
        match (page.next_after(), page.items.last()) {
            (Some(cursor), Some(last)) => self
                .read_combined_directory(&page.query, Some((cursor, last.position())))
                .await
                .map(Some),
            _ => Ok(None),
        }
    }

    async fn read_combined_directory(
        &self,
        query: &CombinedDirectoryQuery,
        after: Option<(&str, Position)>,
    ) -> Result<CombinedDirectoryPage, Error<E>> {
        #[derive(Serialize)]
        struct Parameters<'a> {
            #[serde(flatten)]
            query: &'a CombinedDirectoryQuery,
            #[serde(skip_serializing_if = "Option::is_none")]
            after: Option<&'a str>,
        }

        let scope = self.transport.scope();
        check_scope(scope)?;
        let request = Request::encode(
            Method::Get,
            COMBINED_DIRECTORY_PATH.into(),
            Some(&Parameters {
                query,
                after: after.map(|(cursor, _)| cursor),
            }),
        )
        .map_err(|_| Error::Encode)?;
        let expected: &[u16] = if query.exact_number() {
            &[200, 409]
        } else {
            &[200]
        };
        let reply = check_exchange(
            self.transport
                .send(request, COMBINED_DIRECTORY_MAX_BYTES)
                .await,
            |reply| reply.response.status,
            expected,
        )
        .map_err(|error| match error {
            ExchangeError::Status(400 | 401 | 403 | 503) | ExchangeError::Transport(_) => {
                Error::from_exchange(error)
            }
            ExchangeError::Status(status) => Error::UnexpectedStatus(status),
        })?;
        let decode_error = |error| match error {
            NoStoreJsonError::Metadata(error) => Error::ResponseMetadata(error),
            NoStoreJsonError::Body(_) => Error::InvalidResponse,
        };
        if reply.response.status == 409 {
            reply
                .decode_no_store_json::<Ambiguity>(COMBINED_DIRECTORY_MAX_BYTES)
                .map_err(decode_error)?;
            return Err(Error::AmbiguousOrderNumber);
        }
        let wire = reply
            .decode_no_store_json(COMBINED_DIRECTORY_MAX_BYTES)
            .map_err(decode_error)?;
        CombinedDirectoryPage::validated(scope, query, after.map(|(_, position)| position), wire)
            .ok_or(Error::InvalidResponse)
    }
}
