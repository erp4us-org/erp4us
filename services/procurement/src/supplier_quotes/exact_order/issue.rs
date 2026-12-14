//! Single-allocation commercial binding for the internal owner rehearsal.

use super::*;
use crate::{Scope, supplier_quotes::Draft};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Allocation {
    #[serde(with = "canonical_id")]
    pub plan_id: Uuid,
    #[serde(with = "canonical_id")]
    pub allocation_id: Uuid,
    #[serde(with = "canonical_id")]
    pub(crate) demand_id: Uuid,
    #[serde(with = "canonical_id")]
    supplier_id: Uuid,
    sku: String,
    #[serde(deserialize_with = "required_revision")]
    revision: Option<String>,
    #[serde(deserialize_with = "object")]
    ordered_purchase: Quantity,
    #[serde(deserialize_with = "object")]
    ordered_stock: Quantity,
    #[serde(deserialize_with = "object")]
    conversion: Conversion,
}

impl Allocation {
    pub(crate) fn check(&self) -> Result<(), InvalidEvidence> {
        if !sku(&self.sku) || self.revision.as_deref().is_some_and(|pin| !revision(pin)) {
            return Err(InvalidEvidence);
        }
        self.conversion
            .check(&self.ordered_purchase, &self.ordered_stock)
    }

    pub(crate) fn matches_demand(
        &self,
        item: (&str, Option<&str>),
        article_id: Uuid,
        unit_roles_revision: i32,
        increment: &Quantity,
        shortage: &Quantity,
    ) -> bool {
        (self.sku.as_str(), self.revision.as_deref()) == item
            && self.conversion.article_id == article_id
            && self.conversion.unit_roles_revision == unit_roles_revision
            && self.conversion.stock_increment == *increment
            && positive(shortage, self.ordered_stock.unit.as_str()).is_ok_and(|shortage| {
                positive(&self.ordered_stock, increment.unit.as_str())
                    .is_ok_and(|allocated| shortage >= allocated)
            })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SelectedQuote {
    pub draft: Draft,
    pub offer: Offer,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    #[serde(with = "canonical_id")]
    pub command_id: Uuid,
    #[serde(with = "canonical_id")]
    pub plan_id: Uuid,
    #[serde(with = "canonical_id")]
    pub allocation_id: Uuid,
    #[serde(with = "canonical_id")]
    pub draft_id: Uuid,
    pub terms_revision: i32,
}

impl SelectedQuote {
    pub(crate) fn check(
        &self,
        allocation: &Allocation,
        scope: Scope,
        now: Timestamp,
    ) -> Result<(), InvalidEvidence> {
        allocation.check()?;
        let saved = self.draft.calculation();
        saved
            .validate_configured(scope)
            .map_err(|_| InvalidEvidence)?;
        let roles = saved.unit_roles.as_ref().ok_or(InvalidEvidence)?;
        let conversion = &allocation.conversion;
        if saved.article_id() != conversion.article_id
            || saved.supplier_id() != allocation.supplier_id
            || saved.terms.quantity != allocation.ordered_purchase
            || saved.stock_quantity != allocation.ordered_stock
            || roles.pins()
                != (
                    conversion.unit_roles_revision,
                    conversion.rule_id.zip(conversion.rule_revision),
                )
            || roles.purchase.increment != conversion.purchase_increment.value.to_string()
            || roles.stock.increment != conversion.stock_increment.value.to_string()
            || roles.purchase.stock_per_unit != conversion.to.value.to_string()
            || !self.offer_matches(now)
        {
            return Err(InvalidEvidence);
        }
        Ok(())
    }

    pub(crate) fn offer_matches(&self, now: Timestamp) -> bool {
        let saved = self.draft.calculation();
        self.offer.tier.unit_price == saved.terms.unit_price
            && self
                .offer
                .computed_net(&saved.terms.quantity, &saved.stock_quantity, now)
                .is_ok_and(|(exact, amount)| {
                    exact == saved.unrounded_net && amount == saved.rounded_net
                })
    }

    pub(crate) fn budget_amount(&self) -> Result<(&'static str, u64, String), InvalidEvidence> {
        let net = &self.draft.calculation().rounded_net;
        let cents = u64::try_from(posted_minor_units(net)?).map_err(|_| InvalidEvidence)?;
        let currency = procurement::values::currency_code(net.currency()).ok_or(InvalidEvidence)?;
        Ok((currency, cents, net.amount()))
    }

    pub(crate) fn issue(
        self,
        command: Command,
        allocation: Allocation,
        (policy_id, policy_revision): (Uuid, i32),
        now: Timestamp,
    ) -> Result<Order, InvalidEvidence> {
        let order = self
            .issued_snapshot(
                command,
                allocation,
                (policy_id, policy_revision),
                now,
                (Uuid::new_v4(), Uuid::new_v4()),
            )
            .checked()?;
        order.receipt_source()?;
        Ok(order)
    }

    pub(crate) fn check_issued(
        self,
        command: Command,
        allocation: Allocation,
        policy: (Uuid, i32),
        scope: Scope,
        order: &Order,
    ) -> Result<(), InvalidEvidence> {
        let [line] = order.lines.as_slice() else {
            return Err(InvalidEvidence);
        };
        let issued = order.issued_at.parse().map_err(|_| InvalidEvidence)?;
        self.check(&allocation, scope, issued)?;
        let expected = self.issued_snapshot(
            command,
            allocation,
            policy,
            issued,
            (order.purchase_order_id, line.purchase_line_id),
        );
        (expected == *order).then_some(()).ok_or(InvalidEvidence)
    }

    fn issued_snapshot(
        self,
        command: Command,
        allocation: Allocation,
        (policy_id, policy_revision): (Uuid, i32),
        now: Timestamp,
        (purchase_order_id, purchase_line_id): (Uuid, Uuid),
    ) -> Order {
        let saved = self.draft.calculation();
        let (numerator, denominator) = saved.unrounded_net.ratio();
        let net: PostedMoney = saved.rounded_net;
        Order {
            draft_id: command.draft_id,
            plan_id: allocation.plan_id,
            purchase_order_id,
            supplier_id: allocation.supplier_id,
            approved_terms_revision: command.terms_revision,
            policy_id,
            policy_revision,
            issued_at: now.to_string(),
            rounding: Rounding {
                revision: 2,
                mode: "half-up".to_owned(),
                scope: "line-net".to_owned(),
            },
            document_net: net,
            lines: vec![Line {
                purchase_line_id,
                demand_id: allocation.demand_id,
                allocation_id: allocation.allocation_id,
                sku: allocation.sku,
                revision: allocation.revision,
                ordered_purchase: allocation.ordered_purchase,
                ordered_stock: allocation.ordered_stock,
                conversion: allocation.conversion,
                quote_draft_id: self.draft.id(),
                selected_offer: self.offer,
                unrounded_net: Ratio {
                    numerator: numerator.to_owned(),
                    denominator: denominator.to_owned(),
                },
                line_net: net,
            }],
        }
    }
}
