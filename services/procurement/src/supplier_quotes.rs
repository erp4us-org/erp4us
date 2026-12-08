//! One non-binding supplier quote with a frozen Article rule and exact net line.
mod decimal;
pub(super) mod review;
pub(super) mod store;

use self::decimal::{Decimal, ExactNet, net};
use crate::{
    Scope, budget_policy::JsonObject, drafts::Status, material_plan::canonical_id, terms::Supplier,
};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Quantity {
    value: String,
    unit: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum Currency {
    #[serde(rename = "EUR")]
    Eur,
    #[serde(rename = "USD")]
    Usd,
    #[serde(rename = "CHF")]
    Chf,
    #[serde(rename = "GBP")]
    Gbp,
    #[serde(rename = "CNY")]
    Cny,
}

impl Currency {
    const fn minor_scale(self) -> u8 {
        match self {
            Self::Eur | Self::Usd | Self::Chf | Self::Gbp | Self::Cny => 2,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct UnitPrice {
    amount: String,
    currency: Currency,
    #[serde(deserialize_with = "object")]
    per: Quantity,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Terms {
    #[serde(with = "canonical_id")]
    pub article_id: Uuid,
    #[serde(with = "canonical_id")]
    pub supplier_id: Uuid,
    quote_reference: String,
    #[serde(deserialize_with = "object")]
    quantity: Quantity,
    #[serde(deserialize_with = "object")]
    unit_price: UnitPrice,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    #[serde(deserialize_with = "object")]
    pub terms: Terms,
    #[serde(with = "canonical_id")]
    pub rule_id: Uuid,
    pub rule_revision: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewedCommand {
    #[serde(deserialize_with = "object")]
    pub terms: Terms,
    #[serde(deserialize_with = "review::deserialize_token")]
    pub review_token: review::Token,
}

pub(super) enum SaveCommand {
    Legacy(Command),
    Reviewed(ReviewedCommand),
}

fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<T, D::Error> {
    JsonObject::deserialize(input).map(|JsonObject(value)| value)
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct PackRule {
    #[serde(with = "canonical_id")]
    pub rule_id: Uuid,
    pub revision: i32,
    #[serde(with = "canonical_id")]
    article_id: Uuid,
    #[serde(with = "canonical_id")]
    tenant_id: Uuid,
    #[serde(with = "canonical_id")]
    organization_id: Uuid,
    purchase_unit: String,
    purchase_scale: u8,
    #[serde(deserialize_with = "object")]
    stock_per_purchase: Quantity,
    stock_scale: u8,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Calculation {
    terms: Terms,
    supplier: Supplier,
    pack_rule: PackRule,
    stock_quantity: Quantity,
    unrounded_net: ExactNet,
    rounded_net: Money,
    rounding: Rounding,
}

#[derive(Debug, Deserialize, Serialize)]
struct Money {
    amount: String,
    currency: Currency,
}

#[derive(Debug, Deserialize, Serialize)]
struct Rounding {
    policy: String,
    revision: i32,
    mode: String,
    scale: u8,
}

const POLICY_ID: &str = "supplier-quote-net-line";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Policy {
    HalfEven,
    HalfUp,
}

impl Policy {
    const fn version(self) -> (i32, &'static str) {
        match self {
            Self::HalfEven => (1, "half-even"),
            Self::HalfUp => (2, "half-up"),
        }
    }

    fn evidence(self, currency: Currency) -> Rounding {
        let (revision, mode) = self.version();
        Rounding {
            policy: POLICY_ID.into(),
            revision,
            mode: mode.into(),
            scale: currency.minor_scale(),
        }
    }
}

impl Calculation {
    fn saved_policy(&self) -> Result<Policy, Failure> {
        let evidence = &self.rounding;
        if evidence.policy != POLICY_ID
            || evidence.scale != self.terms.unit_price.currency.minor_scale()
            || self.terms.unit_price.currency != self.rounded_net.currency
        {
            return Err(Failure::Unavailable);
        }
        [Policy::HalfEven, Policy::HalfUp]
            .into_iter()
            .find(|policy| policy.version() == (evidence.revision, evidence.mode.as_str()))
            .ok_or(Failure::Unavailable)
    }

    fn validate_saved_rounding(&self) -> Result<(), Failure> {
        let policy = self.saved_policy()?;
        if self.unrounded_net.round(self.rounding.scale, policy)? != self.rounded_net.amount {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Draft {
    #[serde(with = "canonical_id")]
    draft_id: Uuid,
    status: Status,
    calculation: Calculation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
}

impl PackRule {
    pub(super) fn validate(&self, scope: Scope, article: Uuid) -> Result<(), Failure> {
        let valid_unit = |unit: &str| {
            (1..=16).contains(&unit.len())
                && unit.as_bytes()[0].is_ascii_uppercase()
                && unit
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
        };
        if self.article_id != article
            || self.tenant_id != scope.tenant_id
            || self.organization_id != scope.organization_id
            || self.revision < 1
            || self.purchase_scale > 6
            || self.stock_scale > 6
            || !valid_unit(&self.purchase_unit)
            || !valid_unit(&self.stock_per_purchase.unit)
            || Decimal::positive(&self.stock_per_purchase.value, self.stock_scale).is_err()
            || (self.purchase_unit == self.stock_per_purchase.unit
                && (self.stock_per_purchase.value != "1"
                    || self.purchase_scale != self.stock_scale))
        {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }
}

impl Terms {
    pub(super) fn calculate(
        self,
        rule: PackRule,
        supplier: Supplier,
        policy: Policy,
    ) -> Result<Calculation, Failure> {
        if self.quote_reference.trim().is_empty()
            || self.quote_reference.chars().count() > 240
            || self.quote_reference.chars().any(char::is_control)
            || self.quantity.unit != rule.purchase_unit
        {
            return Err(Failure::Invalid);
        }
        let quantity = Decimal::positive(&self.quantity.value, rule.purchase_scale)?;
        let ratio = Decimal::positive(&rule.stock_per_purchase.value, rule.stock_scale)?;
        let stock = quantity.multiply(&ratio).at_stock_scale(rule.stock_scale)?;
        let price = &self.unit_price;
        let (priced_quantity, basis_scale) = if price.per.unit == rule.purchase_unit {
            (&quantity, rule.purchase_scale)
        } else if price.per.unit == rule.stock_per_purchase.unit {
            (&stock, rule.stock_scale)
        } else {
            return Err(Failure::Invalid);
        };
        let basis = Decimal::positive(&price.per.value, basis_scale)?;
        let amount = Decimal::parse(&price.amount, 6)?;
        let currency = price.currency;
        let scale = currency.minor_scale();
        let (unrounded_net, rounded) = net(priced_quantity, &amount, &basis, scale, policy)?;
        Ok(Calculation {
            terms: self,
            supplier,
            stock_quantity: Quantity {
                value: stock.canonical(),
                unit: rule.stock_per_purchase.unit.clone(),
            },
            pack_rule: rule,
            unrounded_net,
            rounded_net: Money {
                amount: rounded,
                currency,
            },
            rounding: policy.evidence(currency),
        })
    }
}
