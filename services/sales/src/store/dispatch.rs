//! Isolated Sales decision. A caller must check current read and dispatch grants
//! before loading scoped records. Persistence must enforce both uniqueness keys
//! when saving a new intent; a decision here does not reserve or post stock.

use super::SavedOrder;
use crate::{
    delivery::Outgoing,
    domain::{Status, Unit, from_v1_pieces, v1_pieces},
};
use erp4us_identity::Scope;
use erp4us_values::Decimal;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineKey {
    tenant_id: Uuid,
    organization_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Request {
    line: LineKey,
    actor: Uuid,
    command_id: Uuid,
    expected_revision: u32,
    /// Whole EA, as the v1 dispatch wire carries them.
    pieces: Decimal,
}

// Constructed only from a verified, explicitly persisted ship-complete term
// for this scoped line and confirmation. Absence is never ship-complete.
#[derive(Clone, Copy)]
struct VerifiedShipComplete {
    line: LineKey,
    confirmation_event_id: Uuid,
}

impl VerifiedShipComplete {
    #[cfg(test)]
    fn from_persisted(line: LineKey, confirmation_event_id: Uuid, term: &str) -> Option<Self> {
        (term == "ship-complete").then_some(Self {
            line,
            confirmation_event_id,
        })
    }

    #[cfg(feature = "preview-execution-proof")]
    fn from_confirmed(order: &SavedOrder) -> Option<Self> {
        use crate::{domain::ShipmentTerms, preview};

        let execution = preview::Execution::for_order(&order.tenant_id, &order.organization_id)?;
        let confirmation = order.confirmation.as_ref()?;
        if confirmation.shipment_terms != Some(ShipmentTerms::ShipComplete)
            || order.shipment_terms != confirmation.shipment_terms
            || !order
                .input
                .as_ref()
                .is_some_and(|input| execution.matches_draft(&order.draft, input))
        {
            return None;
        }
        Some(Self {
            line: LineKey {
                tenant_id: preview::TENANT,
                organization_id: execution.organization(),
                order_id: order.draft.id,
                line_id: order.draft.single_line()?.id,
            },
            confirmation_event_id: confirmation.message_id,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ShipCompleteIntent {
    request: Request,
    confirmation_event_id: Uuid,
    sku: String,
    product_revision: String,
    unit: Unit,
}

#[derive(Debug, PartialEq, Eq)]
struct SavedDispatch {
    id: Uuid,
    intent: ShipCompleteIntent,
}

#[derive(Debug, PartialEq, Eq)]
enum Decision<'a> {
    New(ShipCompleteIntent),
    Replay(&'a SavedDispatch),
}

#[derive(Debug, PartialEq, Eq)]
enum Reject {
    InvalidRequest,
    OrderLineNotFound,
    OrderChanged,
    DispatchIneligible,
    ShipCompleteRequired,
    DispatchConflict,
    Unavailable,
}

impl Request {
    fn new(
        scope: Scope,
        order_id: Uuid,
        line_id: Uuid,
        command_id: Uuid,
        expected_revision: u32,
        requested_pieces: &str,
    ) -> Result<Self, Reject> {
        if [
            scope.tenant,
            scope.organization,
            scope.actor,
            order_id,
            line_id,
            command_id,
        ]
        .iter()
        .any(Uuid::is_nil)
            || expected_revision == 0
        {
            return Err(Reject::InvalidRequest);
        }
        Ok(Self {
            line: LineKey::in_scope(scope, order_id, line_id),
            actor: scope.actor,
            command_id,
            expected_revision,
            pieces: from_v1_pieces(requested_pieces)
                .ok_or(Reject::InvalidRequest)?
                .value,
        })
    }

    fn decide<'a>(
        self,
        order: Option<&SavedOrder>,
        terms: Option<VerifiedShipComplete>,
        by_line: Option<&'a SavedDispatch>,
        by_command: Option<&'a SavedDispatch>,
    ) -> Result<Decision<'a>, Reject> {
        if let Some(saved) = self.recover(by_line, by_command)? {
            return Ok(Decision::Replay(saved));
        }

        let order = order.ok_or(Reject::OrderLineNotFound)?;
        if order.tenant_id != self.line.tenant_id.to_string()
            || order.organization_id != self.line.organization_id.to_string()
            || order.draft.id != self.line.order_id
        {
            return Err(Reject::OrderLineNotFound);
        }
        let current = order.current();
        let line = current
            .offer()
            .lines()
            .iter()
            .find(|line| line.id == self.line.line_id)
            .ok_or(Reject::OrderLineNotFound)?;
        let confirmation = order
            .confirmation
            .as_ref()
            .ok_or(Reject::DispatchIneligible)?;
        let source = Outgoing::decode(&confirmation.envelope_json)
            .ok()
            .and_then(Outgoing::confirmation)
            .ok_or(Reject::Unavailable)?;
        if !matches!(order.schema_version, 1 | 2)
            || source.message_id != confirmation.message_id
            || source.timestamp != confirmation.confirmed_at
            || source.source_service != "erp4us.sales"
            || source.tenant_id != Some(self.line.tenant_id)
            || source.organization_id != Some(self.line.organization_id)
            || source.order_id != order.draft.id
            || source.actor_id.as_deref() != Some(confirmation.confirmed_by.as_str())
            || confirmation.expected_revision.checked_add(1) != Some(source.revision)
        {
            return Err(Reject::Unavailable);
        }
        if current.status() == Status::Cancelled {
            return Err(Reject::DispatchIneligible);
        }
        // A change after confirmation is a new revision; the confirmed line no longer holds.
        if current.revision() != source.revision || self.expected_revision != source.revision {
            return Err(Reject::OrderChanged);
        }
        let confirmed = source
            .lines
            .into_iter()
            .find(|confirmed| confirmed.line_id == line.id)
            .ok_or(Reject::Unavailable)?;
        if confirmed.sku != line.sku()
            || confirmed.product_revision.as_deref() != line.product_revision()
            || &confirmed.quantity != line.quantity()
        {
            return Err(Reject::Unavailable);
        }
        if !terms.is_some_and(|term| {
            term.line == self.line && term.confirmation_event_id == confirmation.message_id
        }) {
            return Err(Reject::DispatchIneligible);
        }
        // No earlier intent exists and this preview has no split shipment.
        // The immutable confirmed quantity is therefore all outstanding demand.
        let outstanding = v1_pieces(&confirmed.quantity)
            .and_then(|pieces| from_v1_pieces(&pieces))
            .ok_or(Reject::Unavailable)?;
        if self.pieces != outstanding.value {
            return Err(Reject::ShipCompleteRequired);
        }

        Ok(Decision::New(ShipCompleteIntent {
            request: self,
            confirmation_event_id: confirmation.message_id,
            sku: confirmed.sku,
            // Ship-complete terms exist only on single-line orders of a product revision.
            product_revision: confirmed.product_revision.ok_or(Reject::Unavailable)?,
            unit: Unit::Each,
        }))
    }

    fn recover<'a>(
        &self,
        by_line: Option<&'a SavedDispatch>,
        by_command: Option<&'a SavedDispatch>,
    ) -> Result<Option<&'a SavedDispatch>, Reject> {
        if by_line.is_some_and(|saved| saved.intent.request.line != self.line)
            || by_command.is_some_and(|saved| {
                let original = saved.intent.request;
                original.command_id != self.command_id
                    || original.line.tenant_id != self.line.tenant_id
                    || original.line.organization_id != self.line.organization_id
            })
        {
            return Err(Reject::Unavailable);
        }

        match (by_line, by_command) {
            (None, None) => Ok(None),
            (Some(line), Some(command)) if line == command => {
                if command.intent.request != *self {
                    return Err(Reject::DispatchConflict);
                }
                if command.id.is_nil()
                    || command.id == self.command_id
                    || command.id == command.intent.confirmation_event_id
                {
                    return Err(Reject::Unavailable);
                }
                Ok(Some(command))
            }
            (Some(line), _) if line.intent.request.command_id != self.command_id => {
                Err(Reject::DispatchConflict)
            }
            (_, Some(command)) if command.intent.request.line != self.line => {
                Err(Reject::DispatchConflict)
            }
            _ => Err(Reject::Unavailable),
        }
    }
}

impl LineKey {
    fn in_scope(scope: Scope, order_id: Uuid, line_id: Uuid) -> Self {
        Self {
            tenant_id: scope.tenant,
            organization_id: scope.organization,
            order_id,
            line_id,
        }
    }
}

mod http;
mod persistence;
#[cfg(test)]
mod tests;
mod wire;

#[cfg(feature = "preview-execution-proof")]
pub(crate) use persistence::posting::receive::provision;

#[cfg(feature = "preview-execution-proof")]
use {super::Store, persistence::DispatchStore, std::io};

#[cfg(feature = "preview-execution-proof")]
async fn open(store: &Store) -> io::Result<DispatchStore> {
    DispatchStore::open(store)
        .await
        .map_err(|_| io::Error::other("Could not initialize Sales dispatch storage"))
}

#[cfg(feature = "preview-execution-proof")]
pub(crate) async fn router(
    auth: erp4us_identity::Auth,
    store: &Store,
    dispatcher: Scope,
) -> io::Result<axum::Router> {
    Ok(http::router(auth, open(store).await?, dispatcher))
}

#[cfg(feature = "preview-execution-proof")]
pub(crate) async fn relay(store: Store, organization: Uuid) -> io::Result<()> {
    persistence::relay::run(&open(&store).await?, organization).await
}

#[cfg(feature = "preview-execution-proof")]
pub(crate) async fn consume(store: Store, organization: Uuid) -> io::Result<()> {
    persistence::posting::receive::run(&open(&store).await?, organization).await
}
