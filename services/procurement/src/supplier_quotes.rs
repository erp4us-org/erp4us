//! One non-binding supplier quote with a frozen Article rule and exact net line.
mod decimal;
#[cfg(test)]
pub(super) mod exact_order;
pub(super) mod review;
pub(super) mod store;
mod unit_roles;

use self::decimal::{Decimal, ExactNet, net};
use crate::{
    Scope, budget_policy::JsonObject, drafts::Status, material_plan::canonical_id, terms::Supplier,
};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

pub(super) use self::unit_roles::UnitRoles;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Quantity {
    pub(super) value: String,
    pub(super) unit: String,
}

impl Quantity {
    fn positive_in(&self, unit: &str) -> Option<Decimal> {
        if self.unit != unit
            || !(1..=16).contains(&unit.len())
            || !unit.starts_with(|c: char| c.is_ascii_uppercase())
            || !unit
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b"_-".contains(&b))
        {
            return None;
        }
        Decimal::positive(&self.value, 6).ok()
    }
}

pub(super) fn stock_shortage_valid(shortage: &Quantity, increment: &Quantity) -> bool {
    increment.positive_in(&increment.unit).is_some_and(|step| {
        shortage
            .positive_in(&increment.unit)
            .is_some_and(|stock| stock.is_multiple_of(&step))
    })
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum Currency {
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
    #[cfg(test)]
    pub(super) const fn code(self) -> &'static str {
        match self {
            Self::Eur => "EUR",
            Self::Usd => "USD",
            Self::Chf => "CHF",
            Self::Gbp => "GBP",
            Self::Cny => "CNY",
        }
    }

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

pub(super) fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<T, D::Error> {
    JsonObject::deserialize(input).map(|JsonObject(value)| value)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Calculation {
    terms: Terms,
    supplier: Supplier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pack_rule: Option<PackRule>,
    stock_quantity: Quantity,
    unrounded_net: ExactNet,
    rounded_net: Money,
    rounding: Rounding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit_roles: Option<UnitRoles>,
}

pub(super) enum Evidence {
    PackRule(PackRule),
    UnitRoles(UnitRoles),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Money {
    amount: String,
    currency: Currency,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Draft {
    #[serde(with = "canonical_id")]
    draft_id: Uuid,
    status: Status,
    calculation: Calculation,
}

impl Draft {
    pub(super) fn id(&self) -> Uuid {
        self.draft_id
    }

    pub(super) fn calculation(&self) -> &Calculation {
        &self.calculation
    }
}

impl Calculation {
    pub(super) fn article_id(&self) -> Uuid {
        self.terms.article_id
    }

    pub(super) fn supplier_id(&self) -> Uuid {
        self.terms.supplier_id
    }

    pub(super) fn matches_stock_pieces(&self, pieces: u64) -> bool {
        self.stock_quantity.unit == "EA" && self.stock_quantity.value == pieces.to_string()
    }

    pub(super) fn matches_legacy_price(
        &self,
        price: crate::terms::Cents,
        total: crate::terms::Cents,
    ) -> bool {
        let basis = &self.terms.unit_price;
        basis.currency == Currency::Eur
            && basis.per.unit == "EA"
            && basis.per.value == "1"
            && price.canonical_decimal() == basis.amount
            && total.to_string() == self.rounded_net.amount
    }

    pub(super) fn validate_configured(&self, scope: Scope) -> Result<(), Failure> {
        let roles = self.unit_roles.as_ref().ok_or(Failure::Unavailable)?;
        roles.validate(scope, self.article_id())?;
        if self.supplier.id != self.supplier_id() {
            return Err(Failure::Unavailable);
        }
        let expected = self
            .terms
            .clone()
            .calculate(
                Evidence::UnitRoles(roles.clone()),
                self.supplier.clone(),
                Policy::HalfUp,
            )
            .map_err(|_| Failure::Unavailable)?;
        if *self != expected {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }

    pub(super) fn matches_roles(&self, roles: &UnitRoles) -> bool {
        self.unit_roles.as_ref() == Some(roles)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Invalid,
    NotFound,
    Conflict,
    Unavailable,
}

fn valid_unit(unit: &str) -> bool {
    (1..=16).contains(&unit.len())
        && unit.starts_with(|c: char| c.is_ascii_uppercase())
        && unit
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

impl PackRule {
    pub(super) fn validate(&self, scope: Scope, article: Uuid) -> Result<(), Failure> {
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

struct Conversion<'a> {
    purchase_unit: &'a str,
    stock_unit: &'a str,
    purchase_scale: u8,
    stock_scale: u8,
    ratio: Decimal,
    increments: Option<(Decimal, Decimal)>,
}

impl Evidence {
    fn conversion(&self) -> Result<Conversion<'_>, Failure> {
        match self {
            Self::PackRule(rule) => Ok(Conversion {
                purchase_unit: &rule.purchase_unit,
                stock_unit: &rule.stock_per_purchase.unit,
                purchase_scale: rule.purchase_scale,
                stock_scale: rule.stock_scale,
                ratio: Decimal::positive(&rule.stock_per_purchase.value, rule.stock_scale)?,
                increments: None,
            }),
            Self::UnitRoles(roles) => {
                let ratio = Decimal::positive(&roles.purchase.stock_per_unit, 6)
                    .map_err(|_| Failure::Unavailable)?;
                let increments = roles.increments(&ratio)?;
                Ok(Conversion {
                    purchase_unit: &roles.purchase.unit,
                    stock_unit: &roles.stock.unit,
                    purchase_scale: 6,
                    stock_scale: 6,
                    ratio,
                    increments: Some(increments),
                })
            }
        }
    }
}

impl Terms {
    pub(super) fn calculate(
        self,
        evidence: Evidence,
        supplier: Supplier,
        policy: Policy,
    ) -> Result<Calculation, Failure> {
        let conversion = evidence.conversion()?;
        if self.quote_reference.trim().is_empty()
            || self.quote_reference.chars().count() > 240
            || self.quote_reference.chars().any(char::is_control)
            || self.quantity.unit != conversion.purchase_unit
        {
            return Err(Failure::Invalid);
        }
        let quantity = Decimal::positive(&self.quantity.value, conversion.purchase_scale)?;
        let stock = quantity
            .multiply(&conversion.ratio)
            .at_stock_scale(conversion.stock_scale)?;
        let price = &self.unit_price;
        let purchase_basis = price.per.unit == conversion.purchase_unit;
        let (priced_quantity, basis_scale) = if purchase_basis {
            (&quantity, conversion.purchase_scale)
        } else if price.per.unit == conversion.stock_unit {
            (&stock, conversion.stock_scale)
        } else {
            return Err(Failure::Invalid);
        };
        let basis = Decimal::positive(&price.per.value, basis_scale)?;
        if let Some((purchase_step, stock_step)) = &conversion.increments {
            let basis_step = if purchase_basis {
                purchase_step
            } else {
                stock_step
            };
            if !quantity.is_multiple_of(purchase_step)
                || !stock.is_multiple_of(stock_step)
                || !basis.is_multiple_of(basis_step)
            {
                return Err(Failure::Invalid);
            }
        }
        let amount = Decimal::parse(&price.amount, 6)?;
        let currency = price.currency;
        let scale = currency.minor_scale();
        let (unrounded_net, rounded) = net(priced_quantity, &amount, &basis, scale, policy)?;
        let stock_quantity = Quantity {
            value: stock.canonical(),
            unit: conversion.stock_unit.into(),
        };
        let (pack_rule, unit_roles) = match evidence {
            Evidence::PackRule(rule) => (Some(rule), None),
            Evidence::UnitRoles(roles) => (None, Some(roles)),
        };
        Ok(Calculation {
            terms: self,
            supplier,
            stock_quantity,
            pack_rule,
            unrounded_net,
            rounded_net: Money {
                amount: rounded,
                currency,
            },
            rounding: policy.evidence(currency),
            unit_roles,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn example() -> Value {
        let draft: Value = serde_json::from_str(include_str!(
            "../../../contracts/examples/procurement/supplier-quote-configured-units.json"
        ))
        .unwrap();
        draft["calculation"].clone()
    }

    fn calculate(snapshot: &Value) -> Result<Value, Failure> {
        let terms: Terms = serde_json::from_value(snapshot["terms"].clone()).unwrap();
        let supplier = serde_json::from_value(snapshot["supplier"].clone()).unwrap();
        let roles = serde_json::from_value(snapshot["unit_roles"].clone()).unwrap();
        let calculated = terms.calculate(Evidence::UnitRoles(roles), supplier, Policy::HalfUp)?;
        Ok(serde_json::to_value(calculated).unwrap())
    }

    #[test]
    fn configured_pack_matches_wire_example_and_checks_terms() {
        let calculation = example();
        assert_eq!(calculate(&calculation).unwrap(), calculation);
        for (field, invalid) in [
            ("/terms/quantity/value", "0.5"),
            ("/terms/quantity/value", "999999999999999999"),
            ("/terms/unit_price/per/value", "0.5"),
        ] {
            let mut change = calculation.clone();
            *change.pointer_mut(field).unwrap() = json!(invalid);
            assert_eq!(calculate(&change), Err(Failure::Invalid), "{field}");
        }
        let mut overflow = calculation;
        overflow["terms"]["unit_price"]["amount"] = json!("999999999999999999");
        overflow["terms"]["unit_price"]["per"]["value"] = json!("1");
        assert_eq!(calculate(&overflow), Err(Failure::Invalid));
    }

    #[test]
    fn validates_actual_quantities_for_inherited_purchase_units() {
        let mut calculation = example();
        calculation["unit_roles"]["stock"] = json!({"unit": "KG", "increment": "0.005"});
        calculation["unit_roles"]["purchase"] =
            json!({"unit": "KG", "increment": "0.005", "stock_per_unit": "1"});
        calculation["unit_roles"]
            .as_object_mut()
            .unwrap()
            .remove("purchase_pack_rule");
        calculation["terms"]["quantity"] = json!({"value": "0.125", "unit": "KG"});
        calculation["terms"]["unit_price"]["per"] = json!({"value": "0.005", "unit": "KG"});
        assert_eq!(
            calculate(&calculation).unwrap()["stock_quantity"],
            json!({"value": "0.125", "unit": "KG"})
        );
        calculation["terms"]["quantity"]["value"] = json!("0.127");
        assert_eq!(calculate(&calculation), Err(Failure::Invalid));
        calculation["unit_roles"]["stock"] = json!({"unit": "EA", "increment": "1"});
        calculation["unit_roles"]["purchase"] =
            json!({"unit": "EA", "increment": "1", "stock_per_unit": "1"});
        calculation["terms"]["quantity"] = json!({"value": "0.5", "unit": "EA"});
        calculation["terms"]["unit_price"]["per"] = json!({"value": "1", "unit": "EA"});
        assert_eq!(calculate(&calculation), Err(Failure::Invalid));
    }
}
