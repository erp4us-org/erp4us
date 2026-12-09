//! Single-allocation issuance for the internal owner rehearsal. The approved
//! terms and saved quote are synthetic owner records until their real owners
//! can supply these bindings. A command only references those records.

use super::*;
use crate::{
    Scope,
    budget_policy::{CompletedStage, Policy as BudgetPolicy, PolicySnapshot},
};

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
            && positive(shortage, &self.ordered_stock.unit).is_ok_and(|shortage| {
                positive(&self.ordered_stock, &increment.unit)
                    .is_ok_and(|allocated| shortage.at_least(&allocated))
            })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SyntheticQuote {
    #[serde(with = "canonical_id")]
    pub quote_id: Uuid,
    #[serde(deserialize_with = "object")]
    allocation: Allocation,
    #[serde(deserialize_with = "object")]
    offer: Offer,
}

impl SyntheticQuote {
    pub(crate) fn check(
        &self,
        allocation: &Allocation,
        now: Timestamp,
    ) -> Result<(), InvalidEvidence> {
        if self.allocation != *allocation {
            return Err(InvalidEvidence);
        }
        self.offer
            .computed_net(&allocation.ordered_purchase, &allocation.ordered_stock, now)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SyntheticApproval {
    #[serde(with = "canonical_id")]
    pub draft_id: Uuid,
    pub terms_revision: i32,
    #[serde(deserialize_with = "object")]
    pub quote: SyntheticQuote,
    #[serde(with = "canonical_id")]
    pub editor: Uuid,
    #[serde(with = "canonical_id")]
    policy_id: Uuid,
    policy_revision: i32,
    #[serde(deserialize_with = "object")]
    policy_snapshot: PolicySnapshot,
    decisions: Vec<Decision>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    stage: String,
    #[serde(with = "canonical_id")]
    actor: Uuid,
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

impl SyntheticApproval {
    pub(crate) fn issue(
        &self,
        command: Command,
        allocation: Allocation,
        quote: SyntheticQuote,
        scope: Scope,
        policy: &BudgetPolicy,
        now: Timestamp,
    ) -> Result<Order, InvalidEvidence> {
        allocation.check()?;
        if self.draft_id != command.draft_id
            || self.terms_revision != command.terms_revision
            || command.plan_id != allocation.plan_id
            || command.allocation_id != allocation.allocation_id
            || self.quote != quote
            || quote.allocation != allocation
            || self.policy_snapshot != policy.snapshot()
        {
            return Err(InvalidEvidence);
        }

        let (unrounded, amount) = quote.offer.computed_net(
            &allocation.ordered_purchase,
            &allocation.ordered_stock,
            now,
        )?;
        let currency = quote.offer.tier.unit_price.currency;
        let cents = posted_minor_units(&amount)?
            .try_into()
            .map_err(|_| InvalidEvidence)?;
        let requirements = policy
            .requirements(scope, currency.code(), cents)
            .map_err(|_| InvalidEvidence)?;
        if (self.policy_id, self.policy_revision)
            != (requirements.policy_id(), requirements.policy_revision())
            || self.decisions.len() != requirements.stages().len()
        {
            return Err(InvalidEvidence);
        }
        let decisions: Vec<_> = self
            .decisions
            .iter()
            .map(|decision| CompletedStage {
                key: &decision.stage,
                actor_id: decision.actor,
            })
            .collect();
        if requirements
            .next_stage(self.editor, &decisions)
            .map_err(|_| InvalidEvidence)?
            .is_some()
        {
            return Err(InvalidEvidence);
        }

        let (numerator, denominator) = unrounded.ratio();
        let net = PostedMoney { amount, currency };
        let order = Order {
            draft_id: command.draft_id,
            plan_id: allocation.plan_id,
            purchase_order_id: Uuid::new_v4(),
            supplier_id: allocation.supplier_id,
            approved_terms_revision: command.terms_revision,
            policy_id: self.policy_id,
            policy_revision: self.policy_revision,
            issued_at: now.to_string(),
            rounding: Rounding {
                revision: 2,
                mode: "half-up".to_owned(),
                scope: "line-net".to_owned(),
            },
            document_net: net.clone(),
            lines: vec![Line {
                purchase_line_id: Uuid::new_v4(),
                demand_id: allocation.demand_id,
                allocation_id: allocation.allocation_id,
                sku: allocation.sku,
                revision: allocation.revision,
                ordered_purchase: allocation.ordered_purchase,
                ordered_stock: allocation.ordered_stock,
                conversion: allocation.conversion,
                quote_draft_id: quote.quote_id,
                selected_offer: quote.offer,
                unrounded_net: Ratio {
                    numerator: numerator.to_owned(),
                    denominator: denominator.to_owned(),
                },
                line_net: net,
            }],
        }
        .checked()?;
        order.receipt_source()?;
        Ok(order)
    }
}
