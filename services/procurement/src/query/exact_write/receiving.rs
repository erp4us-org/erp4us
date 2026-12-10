//! Test-only receipt source for orders committed by exact issuance.

use super::{super::exact_read, *};
use crate::{
    material_plan::canonical_uuid, query::receipt_source_request,
    supplier_quotes::exact_order::ReceiptSource,
};

pub(super) async fn receipt_source(
    db: &Database,
    auth: &Auth,
    headers: &HeaderMap,
    order_id: &str,
) -> Result<ReceiptSource, StatusCode> {
    let (identity, order_id) = receipt_source_request(auth, headers, order_id)?;
    let record = exact_read::find(db, ORDERS, identity, order_id).await?;
    let order = checked_order(&record, order_id)?;
    let terms: Terms = decode(&record, "commercialTerms").map_err(|_| UNAVAILABLE)?;
    let command: Command = decode(&record, "command").map_err(|_| UNAVAILABLE)?;
    let decisions = decisions(&record).map_err(|_| UNAVAILABLE)?;
    let issuer = record
        .get_str("issuer")
        .ok()
        .and_then(canonical_uuid)
        .ok_or(UNAVAILABLE)?;
    if !terms.matches(command)
        || terms.allocation.plan_id != command.plan_id
        || terms.allocation.allocation_id != command.allocation_id
        || terms.quote.draft.id() != terms.selection.quote_id
        || terms.quote.offer.pin() != terms.selection.offer_pin
        || terms.has_participant(&decisions, issuer)
    {
        return Err(UNAVAILABLE);
    }
    let (currency, _, _) = terms.quote.budget_amount().map_err(|_| UNAVAILABLE)?;
    let scope = identity.into();
    let policy = Policy::from_exact_snapshot(
        scope,
        terms.policy_id,
        terms.policy_revision,
        &terms.policy_snapshot,
        currency,
    )
    .map_err(|_| UNAVAILABLE)?;
    terms
        .review(scope, &policy)
        .and_then(|review| review.require_complete(&decisions).map_err(approval_error))
        .map_err(|_| UNAVAILABLE)?;
    if issuer == identity.actor || terms.has_participant(&decisions, identity.actor) {
        return Err(StatusCode::FORBIDDEN);
    }
    terms
        .quote
        .check_issued(
            command,
            terms.allocation,
            (terms.policy_id, terms.policy_revision),
            scope,
            &order,
        )
        .map_err(|_| UNAVAILABLE)?;
    order.receipt_source().map_err(|_| UNAVAILABLE)
}
