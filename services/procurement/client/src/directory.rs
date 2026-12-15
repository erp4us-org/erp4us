use crate::{
    Currency, IssuedPurchaseOrder, IssuedState, Method, PurchaseOrderNumber, ReadError,
    ReceiptObservation, Request, Scope, code, id, sku, values::timestamp,
};
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

#[derive(Clone, Debug, Default, Serialize)]
pub struct DirectoryOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purchase_order_number: Option<PurchaseOrderNumber>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purchase_order_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sku: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<IssuedState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u8>,
}

/// A first page or an opaque continuation bound to the initial filters and scope.
#[derive(Clone)]
pub struct DirectoryBrowse {
    options: DirectoryOptions,
    continuation: Option<Continuation>,
}

#[derive(Clone)]
struct Continuation {
    scope: Scope,
    token: String,
    last_key: (Uuid, Uuid),
}

impl fmt::Debug for DirectoryBrowse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DirectoryBrowse")
            .finish_non_exhaustive()
    }
}

impl DirectoryBrowse {
    pub fn new(options: DirectoryOptions) -> Result<Self, ReadError> {
        if options
            .limit
            .is_some_and(|limit| !(1..=25).contains(&limit))
            || options.purchase_order_id.is_some_and(|id| id.is_nil())
            || options.supplier_id.is_some_and(|id| id.is_nil())
            || options
                .supplier_code
                .as_deref()
                .is_some_and(|value| !code(value, 32))
            || options.sku.as_deref().is_some_and(|value| !sku(value))
        {
            return Err(ReadError::InvalidInput);
        }
        Ok(Self {
            options,
            continuation: None,
        })
    }

    pub(crate) fn request(&self, scope: Scope) -> Result<Request, ReadError> {
        #[derive(Serialize)]
        struct Parameters<'a> {
            #[serde(flatten)]
            options: &'a DirectoryOptions,
            #[serde(skip_serializing_if = "Option::is_none")]
            after: Option<&'a str>,
        }
        if self
            .continuation
            .as_ref()
            .is_some_and(|continuation| continuation.scope != scope)
        {
            return Err(ReadError::ScopeMismatch);
        }
        Request::encode(
            Method::Get,
            "/v1/procurement/purchase-orders".into(),
            Some(&Parameters {
                options: &self.options,
                after: self
                    .continuation
                    .as_ref()
                    .map(|continuation| continuation.token.as_str()),
            }),
        )
        .map_err(|_| ReadError::InvalidInput)
    }

    pub(crate) fn page(&self, scope: Scope, page: WirePage) -> Result<DirectoryPage, ReadError> {
        if page.items.len() > self.options.limit.unwrap_or(10).into()
            || page
                .items
                .windows(2)
                .any(|items| items[0].key() >= items[1].key())
            || self
                .continuation
                .as_ref()
                .zip(page.items.first())
                .is_some_and(|(continuation, first)| first.key() <= continuation.last_key)
            || !page.items.iter().all(|entry| entry.valid(&self.options))
        {
            return Err(ReadError::InvalidResponse);
        }
        let next = if let Some(token) = page.next_cursor {
            let last = page.items.last().ok_or(ReadError::InvalidResponse)?;
            if token.chars().count() != 73
                || token.chars().any(char::is_control)
                || self
                    .continuation
                    .as_ref()
                    .is_some_and(|continuation| continuation.token == token)
            {
                return Err(ReadError::InvalidResponse);
            }
            Some(Self {
                options: self.options.clone(),
                continuation: Some(Continuation {
                    scope,
                    token,
                    last_key: last.key(),
                }),
            })
        } else {
            None
        };
        Ok(DirectoryPage {
            items: page.items,
            next,
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct WirePage {
    items: Vec<DirectoryEntry>,
    #[serde(deserialize_with = "Option::deserialize")]
    next_cursor: Option<String>,
}

#[derive(Debug)]
pub struct DirectoryPage {
    pub items: Vec<DirectoryEntry>,
    /// Continue with the same scope and filters; these are live reads.
    pub next: Option<DirectoryBrowse>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DirectoryEntry {
    #[serde(deserialize_with = "id")]
    pub plan_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub batch_id: Uuid,
    #[serde(deserialize_with = "timestamp")]
    pub issued_at: String,
    pub state: IssuedState,
    pub currency: Currency,
    /// Explicitly null on orders issued before number allocation.
    #[serde(deserialize_with = "Option::deserialize")]
    pub purchase_order_number: Option<PurchaseOrderNumber>,
    pub order: IssuedPurchaseOrder,
    /// Observation as of a per-line sequence, not an open balance.
    pub receipt_evidence: Vec<ReceiptObservation>,
}

impl DirectoryEntry {
    fn key(&self) -> (Uuid, Uuid) {
        (self.plan_id, self.order.purchase_order_id)
    }

    fn valid(&self, options: &DirectoryOptions) -> bool {
        self.order.valid()
            && options
                .purchase_order_number
                .as_ref()
                .is_none_or(|number| self.purchase_order_number.as_ref() == Some(number))
            && options
                .purchase_order_id
                .is_none_or(|id| self.order.purchase_order_id == id)
            && options
                .supplier_id
                .is_none_or(|id| self.order.supplier.id == id)
            && options
                .supplier_code
                .as_ref()
                .is_none_or(|code| &self.order.supplier.code == code)
            && options
                .sku
                .as_ref()
                .is_none_or(|sku| self.order.lines.iter().any(|line| &line.sku == sku))
            && self.receipt_evidence.len() == self.order.lines.len()
            && self.order.lines.iter().all(|line| {
                let mut matches = self
                    .receipt_evidence
                    .iter()
                    .filter(|row| row.purchase_line_id == line.purchase_line_id);
                matches
                    .next()
                    .is_some_and(|row| row.evidence.valid_for(line.pieces))
                    && matches.next().is_none()
            })
    }
}
