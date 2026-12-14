//! A quotation offer: one customer, 1 to [`MAX_LINES`] priced lines, optional discounts and one
//! currency.
//!
//! Discounts are exact percentages with at most two fractional digits. A line net is
//! `quantity × unit_price / per × (1 − discount / 100)`, rounded once, half-even, to the
//! currency's minor digits. The document discount amount is `subtotal × discount / 100`, rounded
//! once, half-even; `total = subtotal − discount`.
use super::{
    CommercialSnapshot, Customer, EACH, Line, Product, each, price_per_each, sales_values,
    valid_line_quantity, valid_product_revision, valid_sku,
};
use erp4us_values::{
    Currency, Decimal, Money, Quantity, Rounding, UnitPrice, ValueError, line_net,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Sales rule: a quotation has at most 50 lines.
pub(crate) const MAX_LINES: usize = 50;
/// Percentages carry at most two fractional digits.
const PERCENT_SCALE: u8 = 2;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OfferInput {
    #[serde(with = "uuid::serde::hyphenated")]
    pub customer_id: Uuid,
    pub lines: Vec<LineInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discount_percent: Option<Decimal>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LineInput {
    pub sku: String,
    pub product_revision: String,
    pub quantity: Quantity,
    /// Overrides the catalog sales price for this line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_price: Option<UnitPrice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discount_percent: Option<Decimal>,
}

/// A stored single-line quotation input: `quantity` since exact values, `pieces` before.
#[derive(Deserialize)]
pub(crate) struct LegacyOfferInput {
    #[serde(with = "uuid::serde::hyphenated")]
    customer_id: Uuid,
    sku: String,
    product_revision: String,
    #[serde(default)]
    quantity: Option<Quantity>,
    #[serde(default)]
    pieces: Option<String>,
}

impl TryFrom<LegacyOfferInput> for OfferInput {
    type Error = ValueError;

    fn try_from(old: LegacyOfferInput) -> Result<Self, ValueError> {
        let quantity = match (old.quantity, old.pieces) {
            (Some(quantity), None) => quantity,
            (None, Some(pieces)) => each(&pieces)?,
            _ => return Err(ValueError::Syntax("quantity")),
        };
        Ok(Self {
            customer_id: old.customer_id,
            lines: vec![LineInput {
                sku: old.sku,
                product_revision: old.product_revision,
                quantity,
                unit_price: None,
                discount_percent: None,
            }],
            discount_percent: None,
        })
    }
}

fn valid_percent(percent: Option<&Decimal>) -> bool {
    percent.is_none_or(|percent| {
        !percent.is_negative()
            && percent.scale() <= PERCENT_SCALE
            && Decimal::new(100, 0).is_ok_and(|hundred| *percent <= hundred)
    })
}

/// Sales prices are EUR per one EA and never negative.
fn valid_price(price: &UnitPrice) -> bool {
    !price.amount.is_negative()
        && sales_values().is_ok_and(|values| values.check_price(price).is_ok())
        && each("1").is_ok_and(|one| price.per == one)
}

impl OfferInput {
    pub(crate) fn is_valid(&self) -> bool {
        !self.customer_id.is_nil()
            && (1..=MAX_LINES).contains(&self.lines.len())
            && valid_percent(self.discount_percent.as_ref())
            && self.lines.iter().all(LineInput::is_valid)
    }
}

impl LineInput {
    fn is_valid(&self) -> bool {
        valid_sku(&self.sku)
            && valid_product_revision(&self.product_revision)
            && valid_line_quantity(&self.quantity)
            && self.unit_price.as_ref().is_none_or(valid_price)
            && valid_percent(self.discount_percent.as_ref())
    }

    fn price(&self, products: &[Product]) -> Option<(String, UnitPrice)> {
        let product = products
            .iter()
            .find(|product| product.sku == self.sku && product.revision == self.product_revision)?;
        let price = match &self.unit_price {
            Some(price) => price.clone(),
            None => price_per_each(&product.price_eur)?,
        };
        Some((product.name.clone(), price))
    }
}

/// `price × (1 − percent / 100)` written as an exact price on a larger basis, so that
/// [`line_net`] rounds the discounted line once.
fn discounted(price: &UnitPrice, percent: &Decimal) -> Result<UnitPrice, ValueError> {
    let hundred = 100 * 10i128.pow(u32::from(percent.scale()));
    let remaining = hundred - percent.units();
    let amount = price
        .amount
        .units()
        .checked_mul(remaining)
        .ok_or(ValueError::Overflow)?;
    let per = price
        .per
        .value
        .units()
        .checked_mul(hundred)
        .ok_or(ValueError::Overflow)?;
    UnitPrice::new(
        Decimal::new(amount, price.amount.scale())?,
        price.currency,
        Quantity::new(
            Decimal::new(per, price.per.value.scale())?,
            price.per.unit.clone(),
        ),
    )
}

/// `minor × percent / 100`, rounded once, half-even.
fn percent_of(amount: &Money, percent: &Decimal) -> Result<Money, ValueError> {
    let denominator = 100 * 10i128.pow(u32::from(percent.scale()));
    let numerator = amount
        .minor_units()
        .checked_mul(percent.units())
        .ok_or(ValueError::Overflow)?;
    let (quotient, remainder) = (
        numerator.div_euclid(denominator),
        numerator.rem_euclid(denominator),
    );
    let up = match (2 * remainder).cmp(&denominator) {
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Equal => quotient % 2 != 0,
    };
    Money::from_minor(quotient + i128::from(up), amount.currency())
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct QuoteLine {
    #[serde(with = "uuid::serde::hyphenated")]
    id: Uuid,
    sku: String,
    product_revision: String,
    name: String,
    quantity: Quantity,
    unit_price: UnitPrice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discount_percent: Option<Decimal>,
    net: Money,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Discount {
    percent: Decimal,
    amount: Money,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct QuoteOffer {
    customer: Customer,
    lines: Vec<QuoteLine>,
    currency: Currency,
    subtotal: Money,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discount: Option<Discount>,
    total: Money,
}

/// Why an offer cannot be priced.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OfferError {
    /// A line names an article that the catalog does not offer.
    UnknownArticle,
    /// A value is outside what Sales can represent.
    Value(ValueError),
}

impl From<ValueError> for OfferError {
    fn from(error: ValueError) -> Self {
        Self::Value(error)
    }
}

impl QuoteLine {
    fn new(
        id: Uuid,
        input: &LineInput,
        name: String,
        unit_price: UnitPrice,
    ) -> Result<Self, ValueError> {
        let effective = match &input.discount_percent {
            Some(percent) => discounted(&unit_price, percent)?,
            None => unit_price.clone(),
        };
        Ok(Self {
            id,
            sku: input.sku.clone(),
            product_revision: input.product_revision.clone(),
            name,
            net: line_net(&input.quantity, &effective, Rounding::HalfEven)?,
            quantity: input.quantity.clone(),
            unit_price,
            discount_percent: input.discount_percent,
        })
    }
}

impl QuoteOffer {
    /// Prices every line from the catalog snapshot unless the line overrides the price.
    pub(crate) fn new(
        input: &OfferInput,
        customer: Customer,
        products: &[Product],
    ) -> Result<Self, OfferError> {
        let lines = input
            .lines
            .iter()
            .map(|line| {
                let (name, price) = line.price(products).ok_or(OfferError::UnknownArticle)?;
                Ok(QuoteLine::new(Uuid::new_v4(), line, name, price)?)
            })
            .collect::<Result<Vec<_>, OfferError>>()?;
        Ok(Self::total(customer, lines, input.discount_percent)?)
    }

    fn total(
        customer: Customer,
        lines: Vec<QuoteLine>,
        percent: Option<Decimal>,
    ) -> Result<Self, ValueError> {
        let currency = Currency::EUR;
        let subtotal = Money::sum(currency, lines.iter().map(|line| &line.net))?;
        let discount = percent
            .map(|percent| {
                percent_of(&subtotal, &percent).map(|amount| Discount { percent, amount })
            })
            .transpose()?;
        let total = match &discount {
            Some(discount) => Money::from_minor(
                subtotal.minor_units() - discount.amount.minor_units(),
                currency,
            )?,
            None => subtotal,
        };
        Ok(Self {
            customer,
            lines,
            currency,
            subtotal,
            discount,
            total,
        })
    }

    /// The single-line order snapshot for conversion. Multi-line orders and discounts on
    /// orders are not supported yet, so other offers return `None`.
    pub(crate) fn order_snapshot(&self) -> Option<CommercialSnapshot> {
        let no_discount = |percent: &Option<Decimal>| percent.is_none_or(|p| p.is_zero());
        let [line] = self.lines.as_slice() else {
            return None;
        };
        if !no_discount(&line.discount_percent)
            || !no_discount(&self.discount.as_ref().map(|discount| discount.percent))
        {
            return None;
        }
        Some(CommercialSnapshot {
            customer: self.customer.clone(),
            line: Line {
                id: line.id,
                sku: line.sku.clone(),
                product_revision: line.product_revision.clone(),
                name: line.name.clone(),
                quantity: line.quantity.clone(),
                unit_price: line.unit_price.clone(),
                net: line.net,
                shipment_terms: None,
            },
            currency: self.currency,
            total: self.total,
        })
    }

    pub(crate) fn customer(&self) -> &Customer {
        &self.customer
    }

    pub(crate) fn lines(&self) -> &[QuoteLine] {
        &self.lines
    }

    pub(crate) fn subtotal(&self) -> &Money {
        &self.subtotal
    }

    pub(crate) fn discount(&self) -> Option<(&Decimal, &Money)> {
        self.discount
            .as_ref()
            .map(|discount| (&discount.percent, &discount.amount))
    }

    pub(crate) fn total_amount(&self) -> &Money {
        &self.total
    }
}

impl QuoteLine {
    pub(crate) fn sku(&self) -> &str {
        &self.sku
    }

    pub(crate) fn product_revision(&self) -> &str {
        &self.product_revision
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn quantity(&self) -> &Quantity {
        &self.quantity
    }

    pub(crate) fn unit_price(&self) -> &UnitPrice {
        &self.unit_price
    }

    pub(crate) fn discount_percent(&self) -> Option<&Decimal> {
        self.discount_percent.as_ref()
    }

    pub(crate) fn net(&self) -> &Money {
        &self.net
    }
}

/// A quotation stored before multi-line offers had one `line` and its net as `total`.
impl TryFrom<CommercialSnapshot> for QuoteOffer {
    type Error = ValueError;

    fn try_from(old: CommercialSnapshot) -> Result<Self, ValueError> {
        let line = old.line;
        if line.quantity.unit.as_str() != EACH {
            return Err(ValueError::Syntax("quantity"));
        }
        Self::total(
            old.customer,
            vec![QuoteLine {
                id: line.id,
                sku: line.sku,
                product_revision: line.product_revision,
                name: line.name,
                quantity: line.quantity,
                unit_price: line.unit_price,
                discount_percent: None,
                net: line.net,
            }],
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn product(sku: &str, price: &str) -> Product {
        Product {
            sku: sku.into(),
            revision: "A".into(),
            name: format!("Synthetic {sku}"),
            price_eur: price.into(),
        }
    }

    fn customer() -> Customer {
        serde_json::from_value(json!({
            "id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
            "revision": 1,
            "code": "CUS-SYNTH",
            "name": "Synthetic Customer",
            "profile": {
                "contact": "Synthetic Buyer",
                "address": {"street": "Example 1", "postal_code": "10115", "city": "Berlin", "country": "DE"},
                "delivery_address": {"street": "Example 1", "postal_code": "10115", "city": "Berlin", "country": "DE"},
                "payment_days": 30,
                "currency": "EUR",
                "language": "de",
            },
        }))
        .unwrap()
    }

    fn input(value: serde_json::Value) -> OfferInput {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn prices_several_lines_with_exact_discounts() {
        let offer = input(json!({
            "customer_id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
            "lines": [
                {"sku": "NM-1000", "product_revision": "A", "quantity": {"value": "3", "unit": "EA"}},
                {"sku": "NM-2000", "product_revision": "A", "quantity": {"value": "7", "unit": "EA"},
                 "discount_percent": "12.5"},
                {"sku": "NM-2000", "product_revision": "A", "quantity": {"value": "1", "unit": "EA"},
                 "unit_price": {"amount": "0.105", "currency": "EUR", "per": {"value": "1", "unit": "EA"}}},
            ],
            "discount_percent": "2.5",
        }));
        assert!(offer.is_valid());
        let products = [product("NM-1000", "2490.00"), product("NM-2000", "0.07")];
        let priced = QuoteOffer::new(&offer, customer(), &products).unwrap();
        let view = serde_json::to_value(&priced).unwrap();
        let nets: Vec<_> = view["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["net"]["amount"].as_str().unwrap().to_owned())
            .collect();
        // 7 × 0.07 × 0.875 = 0.42875 → 0.43; 0.105 → 0.10 (half-even).
        assert_eq!(nets, ["7470.00", "0.43", "0.10"]);
        assert_eq!(view["lines"][1]["discount_percent"], "12.5");
        assert_eq!(view["lines"][1]["unit_price"]["amount"], "0.07");
        assert_eq!(view["lines"][2]["unit_price"]["amount"], "0.105");
        assert_eq!(
            view["subtotal"],
            json!({"amount": "7470.53", "currency": "EUR"})
        );
        // 7470.53 × 2.5 % = 186.76325 → 186.76.
        assert_eq!(
            view["discount"],
            json!({"percent": "2.5", "amount": {"amount": "186.76", "currency": "EUR"}})
        );
        assert_eq!(
            view["total"],
            json!({"amount": "7283.77", "currency": "EUR"})
        );
        assert_eq!(view["currency"], "EUR");
        assert!(priced.order_snapshot().is_none());

        let stored: QuoteOffer = serde_json::from_value(view.clone()).unwrap();
        assert_eq!(serde_json::to_value(stored).unwrap(), view);
    }

    #[test]
    fn percent_rounding_is_half_even_once() {
        let percent = |text: &str| text.parse::<Decimal>().unwrap();
        let eur = |minor| Money::from_minor(minor, Currency::EUR).unwrap();
        assert_eq!(percent_of(&eur(50), &percent("1")), Ok(eur(0)));
        assert_eq!(percent_of(&eur(150), &percent("1")), Ok(eur(2)));
        assert_eq!(percent_of(&eur(250), &percent("1")), Ok(eur(2)));
        assert_eq!(percent_of(&eur(12345), &percent("100")), Ok(eur(12345)));
        assert_eq!(percent_of(&eur(12345), &percent("0")), Ok(eur(0)));
        let price = price_per_each("0.05").unwrap();
        let line = |quantity: &str, discount: &str| {
            line_net(
                &each(quantity).unwrap(),
                &discounted(&price, &percent(discount)).unwrap(),
                Rounding::HalfEven,
            )
            .unwrap()
        };
        // 1 × 0.05 × 0.5 = 0.025 → 0.02, 3 × 0.05 × 0.5 = 0.075 → 0.08.
        assert_eq!(line("1", "50"), eur(2));
        assert_eq!(line("3", "50"), eur(8));
        assert_eq!(line("3", "100"), eur(0));
        assert_eq!(line("1000", "0.01"), eur(5000));
    }

    #[test]
    fn rejects_offers_outside_the_sales_rules() {
        let line = json!({"sku": "NM-1000", "product_revision": "A", "quantity": {"value": "3", "unit": "EA"}});
        let offer = |lines: Vec<serde_json::Value>, extra: serde_json::Value| {
            let mut value =
                json!({"customer_id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10", "lines": lines});
            for (key, item) in extra.as_object().unwrap() {
                value[key] = item.clone();
            }
            input(value)
        };
        assert!(offer(vec![line.clone(); MAX_LINES], json!({})).is_valid());
        assert!(!offer(vec![line.clone(); MAX_LINES + 1], json!({})).is_valid());
        assert!(!offer(vec![], json!({})).is_valid());
        for percent in ["100.01", "-1", "0.125"] {
            assert!(!offer(vec![line.clone()], json!({"discount_percent": percent})).is_valid());
            let mut discounted = line.clone();
            discounted["discount_percent"] = percent.into();
            assert!(!offer(vec![discounted], json!({})).is_valid());
        }
        for price in [
            json!({"amount": "-1", "currency": "EUR", "per": {"value": "1", "unit": "EA"}}),
            json!({"amount": "1", "currency": "USD", "per": {"value": "1", "unit": "EA"}}),
            json!({"amount": "1", "currency": "EUR", "per": {"value": "10", "unit": "EA"}}),
            json!({"amount": "1", "currency": "EUR", "per": {"value": "1", "unit": "KG"}}),
        ] {
            let mut priced = line.clone();
            priced["unit_price"] = price;
            assert!(!offer(vec![priced], json!({})).is_valid());
        }
        let mut unknown = line.clone();
        unknown["pieces"] = "3".into();
        assert!(
            serde_json::from_value::<OfferInput>(json!({
                "customer_id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10", "lines": [unknown],
            }))
            .is_err()
        );
        let missing = offer(vec![line], json!({}));
        assert_eq!(
            QuoteOffer::new(&missing, customer(), &[product("NM-2000", "1.00")]).err(),
            Some(OfferError::UnknownArticle)
        );
    }

    #[test]
    fn matches_the_published_multi_line_example() {
        let example: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../contracts/examples/sales/quotation-multi-line-v1.json"
        ))
        .unwrap();
        let offer = input(example["create_quotation"]["offer"].clone());
        assert!(offer.is_valid());
        let products = [
            Product {
                sku: "NM-1000".into(),
                revision: "A".into(),
                name: "Synthetic module".into(),
                price_eur: "2490.50".into(),
            },
            Product {
                sku: "NM-2000".into(),
                revision: "A".into(),
                name: "Synthetic frame kit".into(),
                price_eur: "890.00".into(),
            },
        ];
        let expected = &example["quotation"]["offer"];
        let customer: Customer = serde_json::from_value(expected["customer"].clone()).unwrap();
        let mut priced =
            serde_json::to_value(QuoteOffer::new(&offer, customer, &products).unwrap()).unwrap();
        for (line, published) in priced["lines"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .zip(expected["lines"].as_array().unwrap())
        {
            line["id"] = published["id"].clone();
        }
        assert_eq!(&priced, expected);
        let stored: QuoteOffer = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(&serde_json::to_value(stored).unwrap(), expected);
    }

    #[test]
    fn a_plain_single_line_offer_converts_to_an_order_snapshot() {
        let offer = input(json!({
            "customer_id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
            "lines": [{"sku": "NM-1000", "product_revision": "A",
                       "quantity": {"value": "3", "unit": "EA"}, "discount_percent": "0"}],
        }));
        let priced = QuoteOffer::new(&offer, customer(), &[product("NM-1000", "0.07")]).unwrap();
        let order = serde_json::to_value(priced.order_snapshot().unwrap()).unwrap();
        assert_eq!(
            order["line"]["net"],
            json!({"amount": "0.21", "currency": "EUR"})
        );
        assert_eq!(order["total"], order["line"]["net"]);
        assert_eq!(
            order["line"]["id"],
            serde_json::to_value(&priced).unwrap()["lines"][0]["id"]
        );
    }
}
