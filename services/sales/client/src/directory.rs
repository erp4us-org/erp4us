use crate::{Order, OrderNumber, OrderState, Scope, ValidationError, check_id, code};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

/// At most one exact, case-sensitive filter. `None` selects the whole scope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryFilter {
    OrderNumber(OrderNumber),
    OrderId(Uuid),
    CustomerId(Uuid),
    CustomerCode(String),
    Sku(String),
}

impl DirectoryFilter {
    pub(crate) fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::OrderId(id) | Self::CustomerId(id) => check_id(*id),
            Self::CustomerCode(value) if !code(value, 32) => Err(ValidationError::CustomerCode),
            Self::Sku(value) if !code(value, 64) => Err(ValidationError::Sku),
            _ => Ok(()),
        }
    }

    fn matches(&self, entry: &DirectoryEntry) -> bool {
        match self {
            Self::OrderNumber(number) => entry.order_number.as_ref() == Some(number),
            Self::OrderId(id) => entry.order.id == *id,
            Self::CustomerId(id) => entry.order.customer.id == *id,
            Self::CustomerCode(code) => entry.order.customer.code == *code,
            Self::Sku(sku) => entry.order.line.sku == *sku,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct DirectoryQuery {
    #[serde(flatten)]
    filter: Option<DirectoryFilter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<Uuid>,
}

impl DirectoryQuery {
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
        Ok(Self {
            filter,
            limit,
            after: None,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DirectoryEntry {
    /// `None` is explicit on the wire. The order state distinguishes drafts
    /// from legacy confirmations without a number.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub order_number: Option<OrderNumber>,
    pub order: Order,
}

#[derive(Deserialize)]
pub(crate) struct PageWire {
    items: Vec<DirectoryEntry>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_after: Option<Uuid>,
}

/// A live page, ordered by order UUID. Pass it to `Client::next_page` to
/// continue with the same scope, filter and limit.
#[derive(Debug)]
pub struct DirectoryPage {
    items: Vec<DirectoryEntry>,
    next: Option<DirectoryQuery>,
    scope: Scope,
}

impl DirectoryPage {
    pub fn items(&self) -> &[DirectoryEntry] {
        &self.items
    }

    pub fn next_after(&self) -> Option<Uuid> {
        self.next.as_ref().and_then(|query| query.after)
    }

    pub(crate) fn next(&self, scope: Scope) -> Result<Option<&DirectoryQuery>, ValidationError> {
        if self.scope != scope {
            return Err(ValidationError::Scope);
        }
        Ok(self.next.as_ref())
    }

    pub(crate) fn validated(scope: Scope, query: &DirectoryQuery, wire: PageWire) -> Option<Self> {
        let limit = usize::from(query.limit.unwrap_or(25));
        let unique_lookup = matches!(
            query.filter,
            Some(DirectoryFilter::OrderId(_) | DirectoryFilter::OrderNumber(_))
        );
        if wire.items.len() > limit
            || (unique_lookup && (wire.items.len() > 1 || wire.next_after.is_some()))
        {
            return None;
        }
        let mut previous = query.after;
        let mut numbers = HashSet::new();
        for entry in &wire.items {
            if previous.is_some_and(|id| entry.order.id <= id)
                || entry.order_number.as_ref().is_some_and(|number| {
                    entry.order.state == OrderState::Draft || !numbers.insert(number)
                })
                || query
                    .filter
                    .as_ref()
                    .is_some_and(|filter| !filter.matches(entry))
            {
                return None;
            }
            previous = Some(entry.order.id);
        }
        let next = match wire.next_after {
            Some(after) if wire.items.len() == limit && Some(after) == previous => {
                Some(DirectoryQuery {
                    after: Some(after),
                    ..query.clone()
                })
            }
            Some(_) => return None,
            None => None,
        };
        Some(Self {
            items: wire.items,
            next,
            scope,
        })
    }
}
