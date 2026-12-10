//! Frozen Procurement v3 order evidence for the internal owner rehearsal.

use super::{
    Currency, Policy, Quantity, UnitPrice,
    decimal::{Decimal, net},
    object,
};
use crate::{
    budget_policy::JsonObject,
    material_plan::{canonical_id, required_revision, revision, sku},
};
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

pub(crate) mod issue;
#[cfg(test)]
pub(crate) mod receipt;

#[cfg(test)]
pub(crate) mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct InvalidEvidence;

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Order {
    #[serde(with = "canonical_id")]
    draft_id: Uuid,
    #[serde(with = "canonical_id")]
    pub(crate) plan_id: Uuid,
    #[serde(with = "canonical_id")]
    pub(crate) purchase_order_id: Uuid,
    #[serde(with = "canonical_id")]
    supplier_id: Uuid,
    approved_terms_revision: i32,
    #[serde(with = "canonical_id")]
    policy_id: Uuid,
    policy_revision: i32,
    issued_at: String,
    #[serde(deserialize_with = "object")]
    rounding: Rounding,
    #[serde(deserialize_with = "object")]
    document_net: PostedMoney,
    #[serde(deserialize_with = "lines")]
    lines: Vec<Line>,
}

fn lines<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<Line>, D::Error> {
    Vec::<JsonObject<Line>>::deserialize(input)
        .map(|lines| lines.into_iter().map(|JsonObject(line)| line).collect())
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Rounding {
    revision: i32,
    mode: String,
    scope: String,
}

// Exact-order subset of SDK Money: one supported currency, two minor digits.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PostedMoney {
    amount: String,
    currency: Currency,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Line {
    #[serde(with = "canonical_id")]
    purchase_line_id: Uuid,
    #[serde(with = "canonical_id")]
    demand_id: Uuid,
    #[serde(with = "canonical_id")]
    allocation_id: Uuid,
    sku: String,
    #[serde(deserialize_with = "required_revision")]
    revision: Option<String>,
    #[serde(deserialize_with = "object")]
    ordered_purchase: Quantity,
    #[serde(deserialize_with = "object")]
    ordered_stock: Quantity,
    #[serde(deserialize_with = "object")]
    conversion: Conversion,
    #[serde(with = "canonical_id")]
    quote_draft_id: Uuid,
    #[serde(deserialize_with = "object")]
    selected_offer: Offer,
    #[serde(deserialize_with = "object")]
    unrounded_net: Ratio,
    #[serde(deserialize_with = "object")]
    line_net: PostedMoney,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Conversion {
    kind: ConversionKind,
    #[serde(with = "canonical_id")]
    article_id: Uuid,
    unit_roles_revision: i32,
    #[serde(deserialize_with = "object")]
    purchase_increment: Quantity,
    #[serde(deserialize_with = "object")]
    stock_increment: Quantity,
    #[serde(deserialize_with = "object")]
    from: Quantity,
    #[serde(deserialize_with = "object")]
    to: Quantity,
    #[serde(
        default,
        deserialize_with = "present_id",
        skip_serializing_if = "Option::is_none"
    )]
    rule_id: Option<Uuid>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    rule_revision: Option<i32>,
}

fn present_id<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Uuid>, D::Error> {
    canonical_id::deserialize(input).map(Some)
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ConversionKind {
    Inherited,
    FixedPack,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Offer {
    #[serde(with = "canonical_id")]
    offer_id: Uuid,
    offer_revision: i32,
    #[serde(deserialize_with = "object")]
    minimum_order: Quantity,
    #[serde(deserialize_with = "object")]
    order_increment: Quantity,
    pricing: Pricing,
    #[serde(deserialize_with = "object")]
    tier: Tier,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OfferPin {
    #[serde(with = "canonical_id")]
    offer_id: Uuid,
    offer_revision: i32,
    #[serde(with = "canonical_id")]
    tier_id: Uuid,
    tier_revision: i32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Pricing {
    Volume,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Tier {
    #[serde(with = "canonical_id")]
    tier_id: Uuid,
    tier_revision: i32,
    #[serde(deserialize_with = "object")]
    threshold: Quantity,
    #[serde(deserialize_with = "object")]
    unit_price: UnitPrice,
    valid_from: String,
    valid_until: String,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Ratio {
    numerator: String,
    denominator: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct ReceiptSource {
    plan_id: Uuid,
    purchase_order_id: Uuid,
    lines: Vec<SourceLine>,
}

#[derive(Debug, Serialize)]
struct SourceLine {
    purchase_line_id: Uuid,
    demand_id: Uuid,
    allocation_id: Uuid,
    sku: String,
    revision: Option<String>,
    ordered_purchase: Quantity,
    ordered_stock: Quantity,
    conversion: Conversion,
}

fn positive(quantity: &Quantity, unit: &str) -> Result<Decimal, InvalidEvidence> {
    quantity.positive_in(unit).ok_or(InvalidEvidence)
}

impl Conversion {
    fn check(&self, purchase: &Quantity, stock: &Quantity) -> Result<(), InvalidEvidence> {
        let purchase_step = positive(&self.purchase_increment, &purchase.unit)?;
        let stock_step = positive(&self.stock_increment, &stock.unit)?;
        let ordered = positive(purchase, &purchase.unit)?;
        let received = positive(stock, &stock.unit)?;
        positive(&self.from, &purchase.unit)?;
        let factor = positive(&self.to, &stock.unit)?;
        let pin_valid = match self.kind {
            ConversionKind::Inherited => {
                purchase.unit == stock.unit
                    && self.to.value == "1"
                    && self.purchase_increment == self.stock_increment
                    && self.rule_id.is_none()
                    && self.rule_revision.is_none()
            }
            ConversionKind::FixedPack => {
                purchase.unit != stock.unit
                    && self.rule_id.is_some()
                    && self.rule_revision.is_some_and(|revision| revision > 0)
                    && factor.is_multiple_of(&stock_step)
            }
        };
        if !pin_valid
            || self.unit_roles_revision < 1
            || self.from.value != "1"
            || !ordered.is_multiple_of(&purchase_step)
            || !received.is_multiple_of(&stock_step)
            || ordered.multiply(&factor).canonical() != stock.value
        {
            return Err(InvalidEvidence);
        }
        Ok(())
    }
}

impl Offer {
    pub(crate) fn pin(&self) -> OfferPin {
        OfferPin {
            offer_id: self.offer_id,
            offer_revision: self.offer_revision,
            tier_id: self.tier.tier_id,
            tier_revision: self.tier.tier_revision,
        }
    }

    fn computed_net(
        &self,
        purchase: &Quantity,
        stock: &Quantity,
        issued: Timestamp,
    ) -> Result<(super::decimal::ExactNet, String), InvalidEvidence> {
        let on_basis = |basis: &Quantity| match basis.unit.as_str() {
            unit if unit == purchase.unit => positive(purchase, unit),
            unit if unit == stock.unit => positive(stock, unit),
            _ => Err(InvalidEvidence),
        };
        let tier = &self.tier;
        let unit = &purchase.unit;
        let ordered = positive(purchase, unit)?;
        let minimum = positive(&self.minimum_order, unit)?;
        let increment = positive(&self.order_increment, unit)?;
        let threshold = positive(&tier.threshold, &tier.threshold.unit)?;
        let priced = &tier.unit_price;
        let start = tier
            .valid_from
            .parse::<Timestamp>()
            .map_err(|_| InvalidEvidence)?;
        let end = tier
            .valid_until
            .parse::<Timestamp>()
            .map_err(|_| InvalidEvidence)?;
        if self.offer_revision < 1
            || tier.tier_revision < 1
            || !(start <= issued && issued < end)
            || !ordered.at_least(&minimum)
            || !ordered.is_multiple_of(&increment)
            || !on_basis(&tier.threshold)?.at_least(&threshold)
        {
            return Err(InvalidEvidence);
        }
        let amount = Decimal::parse(&priced.amount, 6).map_err(|_| InvalidEvidence)?;
        let basis = positive(&priced.per, &priced.per.unit)?;
        net(&on_basis(&priced.per)?, &amount, &basis, 2, Policy::HalfUp)
            .map_err(|_| InvalidEvidence)
    }
}

impl Line {
    fn checked_net(&self, currency: Currency, issued: Timestamp) -> Result<u128, InvalidEvidence> {
        if !sku(&self.sku)
            || self
                .revision
                .as_deref()
                .is_some_and(|value| !revision(value))
        {
            return Err(InvalidEvidence);
        }
        self.conversion
            .check(&self.ordered_purchase, &self.ordered_stock)?;
        let (ratio, rounded) = self.selected_offer.computed_net(
            &self.ordered_purchase,
            &self.ordered_stock,
            issued,
        )?;
        if ratio.ratio()
            != (
                self.unrounded_net.numerator.as_str(),
                self.unrounded_net.denominator.as_str(),
            )
            || self.line_net.amount != rounded
            || self.line_net.currency != currency
            || self.selected_offer.tier.unit_price.currency != currency
        {
            return Err(InvalidEvidence);
        }
        posted_minor_units(&rounded)
    }
}

fn posted_minor_units(amount: &str) -> Result<u128, InvalidEvidence> {
    let (whole, fraction) = amount.split_once('.').ok_or(InvalidEvidence)?;
    if !(1..=18).contains(&whole.len())
        || (whole != "0" && whole.starts_with('0'))
        || fraction.len() != 2
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(InvalidEvidence);
    }
    format!("{whole}{fraction}")
        .parse()
        .map_err(|_| InvalidEvidence)
}

impl Order {
    pub(crate) fn checked(self) -> Result<Self, InvalidEvidence> {
        let issued = self
            .issued_at
            .parse::<Timestamp>()
            .map_err(|_| InvalidEvidence)?;
        if self.approved_terms_revision < 1
            || self.policy_revision < 1
            || self.rounding.revision != 2
            || self.rounding.mode != "half-up"
            || self.rounding.scope != "line-net"
            || !(1..=32).contains(&self.lines.len())
        {
            return Err(InvalidEvidence);
        }
        let mut previous = None;
        let mut lines = BTreeSet::new();
        let mut total = 0u128;
        for line in &self.lines {
            if previous.is_some_and(|id| id >= line.allocation_id)
                || !lines.insert(line.purchase_line_id)
            {
                return Err(InvalidEvidence);
            }
            previous = Some(line.allocation_id);
            // At most 32 amounts with 18 integer digits and two minor digits.
            total += line.checked_net(self.document_net.currency, issued)?;
        }
        if total != posted_minor_units(&self.document_net.amount)? {
            return Err(InvalidEvidence);
        }
        Ok(self)
    }

    pub(crate) fn receipt_source(&self) -> Result<ReceiptSource, InvalidEvidence> {
        let source = ReceiptSource {
            plan_id: self.plan_id,
            purchase_order_id: self.purchase_order_id,
            lines: self
                .lines
                .iter()
                .map(|line| SourceLine {
                    purchase_line_id: line.purchase_line_id,
                    demand_id: line.demand_id,
                    allocation_id: line.allocation_id,
                    sku: line.sku.clone(),
                    revision: line.revision.clone(),
                    ordered_purchase: line.ordered_purchase.clone(),
                    ordered_stock: line.ordered_stock.clone(),
                    conversion: line.conversion.clone(),
                })
                .collect(),
        };
        let bytes = serde_json::to_vec(&source).map_err(|_| InvalidEvidence)?;
        if bytes.len() > 16 * 1024 {
            return Err(InvalidEvidence);
        }
        Ok(source)
    }
}
