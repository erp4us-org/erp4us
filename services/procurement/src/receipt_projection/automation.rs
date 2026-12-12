use super::{Admission, LineKey, Observation, store};
use crate::{
    Scope, configured_scope, drafts,
    material_plan::{AUTOMATION_SCOPE, AUTOMATION_WAREHOUSE},
    purchase_batch::ConfirmationLine,
    purchase_store, receipt_wire,
    supplier_confirmation::Target,
};
use axum::http::StatusCode;
use erp4us_messaging::Message;
use mongodb::Database;
use serde::Serialize;
use std::{env, io};
use uuid::Uuid;

pub(in crate::receipt_projection) fn unavailable() -> StatusCode {
    StatusCode::SERVICE_UNAVAILABLE
}

pub(crate) fn enabled() -> io::Result<bool> {
    match env::var("ERP4US_PROCUREMENT_AUTOMATION_RECEIPTS").as_deref() {
        Err(env::VarError::NotPresent) | Ok("0") => Ok(false),
        Ok("1") if configured_scope().ok() == Some(AUTOMATION_SCOPE) => Ok(true),
        _ => Err(io::Error::other(
            "Procurement Automation receipts require an explicit, exact scope",
        )),
    }
}

pub(crate) fn require_scope(scope: Scope) -> Result<(), StatusCode> {
    if scope == AUTOMATION_SCOPE {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

#[derive(Clone)]
pub(crate) struct Observer {
    store: store::Store,
    purchases: purchase_store::Store,
}

impl Observer {
    pub(crate) async fn open(db: &Database) -> io::Result<Self> {
        Ok(Self {
            store: store::Store::open(db).await.map_err(|_| {
                io::Error::other("Cannot initialize the Procurement receipt observation store")
            })?,
            purchases: purchase_store::Store::open(db).await?,
        })
    }

    async fn issued(
        &self,
        drafts: &drafts::Store,
        scope: Scope,
        target: Target,
    ) -> Result<ConfirmationLine, StatusCode> {
        require_scope(scope)?;
        let batch = self.purchases.get(scope, target.plan_id).await?;
        let line = batch
            .issued_line(target.purchase_order_id, target.purchase_line_id)?
            .ok_or(StatusCode::NOT_FOUND)?;
        let draft = drafts
            .get(scope, target.plan_id)
            .await
            .map_err(|_| unavailable())?
            .ok_or(StatusCode::NOT_FOUND)?;
        if draft.warehouse_id.as_deref() != Some(AUTOMATION_WAREHOUSE.to_string().as_str())
            || !draft.plan.is_automation()
            || draft.plan.plan_id != target.plan_id
            || (draft.plan.order_id, draft.plan.line_id) != batch.source_sales_line()?
            || !matches!(draft.plan.buy_rows.as_slice(), [row]
                if row.key() == (line.sku.as_str(), line.revision.as_deref())
                    && row.whole_pieces().map(|qty| qty.to_string()).as_deref() == Some(&line.ordered_pieces))
        {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(line)
    }

    /// Only the dedicated pull durable and its exclusive Inventory publisher
    /// may call this adapter. Envelope identity is checked independently.
    pub(crate) async fn record(
        &self,
        drafts: &drafts::Store,
        scope: Scope,
        message: &Message,
    ) -> Result<bool, StatusCode> {
        require_scope(scope)?;
        let event = message
            .headers
            .as_ref()
            .and_then(|headers| {
                receipt_wire::decode(scope, message.subject.as_str(), headers, &message.payload)
            })
            .ok_or(StatusCode::BAD_REQUEST)?;
        let target = Target {
            plan_id: event.payload.plan_id,
            purchase_order_id: event.payload.purchase_order_id,
            purchase_line_id: event.payload.purchase_line_id,
        };
        let line = self.issued(drafts, scope, target).await?;
        let issued = issued_line(scope, target, &line)?;
        match self.store.record(issued, scope, &event).await {
            Ok(Admission::Staged | Admission::Replay) => self
                .store
                .continue_pending(issued)
                .await
                .map_err(|_| unavailable()),
            Ok(Admission::Conflict(_) | Admission::Blocked) => Err(StatusCode::CONFLICT),
            Ok(Admission::NotForLine) | Err(store::Failure::InvalidFact) => {
                Err(StatusCode::BAD_REQUEST)
            }
            Err(_) => Err(unavailable()),
        }
    }

    pub(crate) async fn read(
        &self,
        drafts: &drafts::Store,
        scope: Scope,
        target: Target,
    ) -> Result<View, StatusCode> {
        let line = self.issued(drafts, scope, target).await?;
        let issued = issued_line(scope, target, &line)?;
        let status = self.store.read(issued).await.map_err(|_| unavailable())?;
        let mut view = View {
            purchase_order_id: target.purchase_order_id,
            purchase_line_id: target.purchase_line_id,
            unit: line.unit,
            ordered_pieces: line.ordered_pieces,
            state: "unknown",
            received_pieces: None,
            open_pieces: None,
            through_receipt_sequence: None,
            projected_at: None,
        };
        if let Observation::Observed {
            received_pieces,
            open_pieces,
            through_receipt_sequence,
        } = status.state
        {
            let timestamp = status
                .projected_at
                .ok_or_else(unavailable)?
                .try_to_rfc3339_string()
                .map_err(|_| unavailable())?;
            view.state = "observed";
            view.received_pieces = Some(received_pieces.to_string());
            view.open_pieces = Some(open_pieces.to_string());
            view.through_receipt_sequence = Some(through_receipt_sequence);
            view.projected_at = Some(timestamp);
        }
        Ok(view)
    }
}

fn issued_line(
    scope: Scope,
    target: Target,
    line: &ConfirmationLine,
) -> Result<store::IssuedLine<'_>, StatusCode> {
    let key = LineKey {
        tenant_id: scope.tenant_id,
        organization_id: scope.organization_id,
        plan_id: target.plan_id,
        purchase_order_id: target.purchase_order_id,
        purchase_line_id: target.purchase_line_id,
        sku: &line.sku,
        revision: line.revision.as_deref(),
        unit: line.unit,
    };
    store::IssuedLine::new(scope, key, &line.ordered_pieces).map_err(|_| unavailable())
}

#[derive(Serialize)]
pub(crate) struct View {
    purchase_order_id: Uuid,
    purchase_line_id: Uuid,
    unit: &'static str,
    ordered_pieces: String,
    pub(crate) state: &'static str,
    pub(crate) received_pieces: Option<String>,
    open_pieces: Option<String>,
    pub(crate) through_receipt_sequence: Option<u32>,
    pub(crate) projected_at: Option<String>,
}
