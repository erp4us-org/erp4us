use erp4us_values::{
    Currency, Decimal, Money, Quantity, Rounding, UnitPrice, ValueContext, ValueError, line_net,
};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use uuid::Uuid;

mod document;
mod offer;

pub(crate) use document::{Heading, render as render_quotation};
pub(crate) use offer::{LegacyOfferInput, OfferInput, QuoteOffer};

/// Sales prices and counts whole pieces only.
const EACH: &str = "EA";
/// Sales rule: one line has at most 1000 EA.
const MAX_EACH: i128 = 1000;

/// What Sales accepts on the wire: whole `EA` priced in `EUR`.
fn sales_values() -> Result<ValueContext, ValueError> {
    ValueContext::new()
        .with_unit(EACH.parse()?, 0)
        .with_currency(Currency::EUR)
}

/// Sales rule for an order or quotation line: 1 to 1000 whole EA.
pub(crate) fn valid_line_quantity(quantity: &Quantity) -> bool {
    sales_values().is_ok_and(|values| values.check_positive(quantity).is_ok())
        && Decimal::new(MAX_EACH, 0).is_ok_and(|max| quantity.value <= max)
}

fn each(value: &str) -> Result<Quantity, ValueError> {
    Quantity::parse(value, EACH)
}

/// The v1 order event and dispatch wire still carry whole EA as `unit` plus `pieces` text
/// until Inventory migrates (#631). These two functions are the only conversions between
/// that shape and [`Quantity`].
pub(crate) fn v1_pieces(quantity: &Quantity) -> Option<String> {
    valid_line_quantity(quantity).then(|| quantity.value.to_string())
}

pub(crate) fn from_v1_pieces(pieces: &str) -> Option<Quantity> {
    each(pieces).ok().filter(valid_line_quantity)
}

/// The product owner publishes `price_eur` as EUR text per one EA. This is the only place
/// Sales turns it into a [`UnitPrice`].
fn price_per_each(price_eur: &str) -> Option<UnitPrice> {
    let money = Money::parse(price_eur, "EUR")
        .ok()
        .filter(|price| price.minor_units() >= 0)?;
    let amount = Decimal::new(money.minor_units(), 2).ok()?;
    let price = UnitPrice::new(amount, money.currency(), each("1").ok()?).ok()?;
    sales_values().ok()?.check_price(&price).ok()?;
    Some(price)
}

/// A value MongoDB holds either in the current shape or in the one written before Sales
/// used exact values (`pieces` text, `unit_price` and `total` as EUR text).
#[derive(Deserialize)]
#[serde(untagged)]
enum Stored<T, L> {
    Current(T),
    Legacy(L),
}

impl<T, L: TryInto<T, Error = ValueError>> Stored<T, L> {
    fn current(self) -> Result<T, ValueError> {
        match self {
            Self::Current(value) => Ok(value),
            Self::Legacy(old) => old.try_into(),
        }
    }
}

pub(crate) fn stored<'de, D, T, L>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
    L: Deserialize<'de> + TryInto<T, Error = ValueError>,
{
    Stored::<T, L>::deserialize(deserializer)?
        .current()
        .map_err(D::Error::custom)
}

pub(crate) fn stored_all<'de, D, T, L>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
    L: Deserialize<'de> + TryInto<T, Error = ValueError>,
{
    Vec::<Stored<T, L>>::deserialize(deserializer)?
        .into_iter()
        .map(Stored::current)
        .collect::<Result<_, _>>()
        .map_err(D::Error::custom)
}

/// A stored EUR amount written as text before Sales used [`Money`].
#[derive(Deserialize)]
pub(crate) struct LegacyEur(String);

impl TryFrom<LegacyEur> for Money {
    type Error = ValueError;

    fn try_from(old: LegacyEur) -> Result<Self, ValueError> {
        Money::parse(&old.0, "EUR")
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateDraft {
    #[serde(with = "uuid::serde::hyphenated")]
    pub id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    pub customer_id: Uuid,
    pub sku: String,
    pub product_revision: String,
    pub quantity: Quantity,
    #[serde(
        default,
        deserialize_with = "explicit_shipment_terms",
        skip_serializing_if = "Option::is_none"
    )]
    pub shipment_terms: Option<ShipmentTerms>,
}

/// A stored order command from before Sales used exact values.
#[derive(Deserialize)]
pub(crate) struct LegacyCreateDraft {
    #[serde(with = "uuid::serde::hyphenated")]
    id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    customer_id: Uuid,
    sku: String,
    product_revision: String,
    pieces: String,
    #[serde(default)]
    shipment_terms: Option<ShipmentTerms>,
}

impl TryFrom<LegacyCreateDraft> for CreateDraft {
    type Error = ValueError;

    fn try_from(old: LegacyCreateDraft) -> Result<Self, ValueError> {
        Ok(Self {
            id: old.id,
            customer_id: old.customer_id,
            sku: old.sku,
            product_revision: old.product_revision,
            quantity: each(&old.pieces)?,
            shipment_terms: old.shipment_terms,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ShipmentTerms {
    ShipComplete,
}

fn explicit_shipment_terms<'de, D>(value: D) -> Result<Option<ShipmentTerms>, D::Error>
where
    D: Deserializer<'de>,
{
    ShipmentTerms::deserialize(value).map(Some)
}

impl CreateDraft {
    pub(crate) fn is_valid(&self) -> bool {
        !self.id.is_nil()
            && !self.customer_id.is_nil()
            && valid_sku(&self.sku)
            && valid_product_revision(&self.product_revision)
            && valid_line_quantity(&self.quantity)
    }
}

pub(crate) fn valid_sku(value: &str) -> bool {
    erp4us_article_code::is_valid(value)
}

pub(crate) fn valid_product_revision(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Address {
    street: String,
    postal_code: String,
    city: String,
    country: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Profile {
    contact: String,
    address: Address,
    delivery_address: Address,
    payment_days: u16,
    currency: String,
    language: String,
}

impl From<erp4us_partner_catalog::Address> for Address {
    fn from(address: erp4us_partner_catalog::Address) -> Self {
        Self {
            street: address.street,
            postal_code: address.postal_code,
            city: address.city,
            country: address.country,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Customer {
    #[serde(with = "uuid::serde::hyphenated")]
    id: Uuid,
    revision: u32,
    code: String,
    name: String,
    profile: Profile,
}

impl Customer {
    pub(crate) fn from_partner(
        partner: erp4us_partner_catalog::Partner,
        expected: Uuid,
    ) -> Option<Self> {
        let profile = partner
            .profile
            .filter(|profile| profile.details.currency == "EUR")?;
        (partner.id == expected
            && partner.revision > 0
            && partner
                .roles
                .contains(&erp4us_partner_catalog::Role::Customer))
        .then_some(Self {
            id: partner.id,
            revision: partner.revision,
            code: partner.code,
            name: partner.name,
            profile: Profile {
                contact: profile.details.contact,
                address: profile.address.into(),
                delivery_address: profile.delivery_address.into(),
                payment_days: profile.details.payment_days,
                currency: profile.details.currency,
                language: profile.details.language,
            },
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Product {
    pub sku: String,
    pub revision: String,
    name: String,
    price_eur: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Line {
    #[serde(with = "uuid::serde::hyphenated")]
    pub(crate) id: Uuid,
    sku: String,
    product_revision: String,
    name: String,
    quantity: Quantity,
    unit_price: UnitPrice,
    net: Money,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shipment_terms: Option<ShipmentTerms>,
}

/// A stored line from before Sales used exact values.
#[derive(Deserialize)]
pub(crate) struct LegacyLine {
    #[serde(with = "uuid::serde::hyphenated")]
    id: Uuid,
    sku: String,
    product_revision: String,
    name: String,
    unit: Unit,
    pieces: String,
    unit_price: String,
    #[serde(default)]
    shipment_terms: Option<ShipmentTerms>,
}

impl TryFrom<LegacyLine> for Line {
    type Error = ValueError;

    fn try_from(old: LegacyLine) -> Result<Self, ValueError> {
        let Unit::Each = old.unit;
        let price = price_per_each(&old.unit_price).ok_or(ValueError::Syntax("unit price"))?;
        let mut line = Self::new(
            old.id,
            old.sku,
            old.product_revision,
            old.name,
            each(&old.pieces)?,
            price,
        )?;
        line.shipment_terms = old.shipment_terms;
        Ok(line)
    }
}

/// The v1 wire unit. Lines carry a [`Quantity`] instead.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) enum Unit {
    #[serde(rename = "EA")]
    Each,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Draft,
    Confirmed,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Draft {
    #[serde(with = "uuid::serde::hyphenated")]
    pub id: Uuid,
    status: Status,
    revision: u32,
    created_at: String,
    #[serde(flatten)]
    offer: CommercialSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmation_event_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_quotation: Option<QuotationSource>,
}

/// One document: one customer, one line and one currency.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct CommercialSnapshot {
    customer: Customer,
    #[serde(deserialize_with = "stored::<_, Line, LegacyLine>")]
    line: Line,
    currency: Currency,
    #[serde(deserialize_with = "stored::<_, Money, LegacyEur>")]
    total: Money,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct QuotationSource {
    #[serde(with = "uuid::serde::hyphenated")]
    pub id: Uuid,
    pub quotation_number: String,
    pub accepted_revision: u32,
}

impl CommercialSnapshot {
    pub(crate) fn order_input(&self, id: Uuid) -> CreateDraft {
        CreateDraft {
            id,
            customer_id: self.customer.id,
            sku: self.line.sku.clone(),
            product_revision: self.line.product_revision.clone(),
            quantity: self.line.quantity.clone(),
            shipment_terms: self.line.shipment_terms,
        }
    }

    pub(crate) fn new(input: &CreateDraft, customer: Customer, product: Product) -> Option<Self> {
        let line = Line::priced(product, input.quantity.clone())?;
        let total = Money::sum(Currency::EUR, [&line.net]).ok()?;
        Some(Self {
            customer,
            line,
            currency: Currency::EUR,
            total,
        })
    }
}

impl Line {
    fn new(
        id: Uuid,
        sku: String,
        product_revision: String,
        name: String,
        quantity: Quantity,
        unit_price: UnitPrice,
    ) -> Result<Self, ValueError> {
        let net = line_net(&quantity, &unit_price, Rounding::HalfEven)?;
        Ok(Self {
            id,
            sku,
            product_revision,
            name,
            quantity,
            unit_price,
            net,
            shipment_terms: None,
        })
    }

    pub(crate) fn priced(product: Product, quantity: Quantity) -> Option<Self> {
        let price = price_per_each(&product.price_eur)?;
        Self::new(
            Uuid::new_v4(),
            product.sku,
            product.revision,
            product.name,
            quantity,
            price,
        )
        .ok()
    }

    pub(crate) fn net(&self) -> &Money {
        &self.net
    }

    pub(crate) fn confirmation_payload(
        &self,
        order_id: Uuid,
    ) -> Option<crate::delivery::ConfirmedOrder> {
        Some(crate::delivery::ConfirmedOrder {
            order_id,
            revision: 2,
            line_id: self.id,
            sku: self.sku.clone(),
            product_revision: self.product_revision.clone(),
            unit: Unit::Each,
            pieces: v1_pieces(&self.quantity)?,
        })
    }
}

impl Draft {
    pub(crate) fn new(
        input: &CreateDraft,
        customer: Customer,
        product: Product,
        created_at: String,
    ) -> Option<Self> {
        let offer = CommercialSnapshot::new(input, customer, product)?;
        Some(Self::from_snapshot(input.id, offer, created_at))
    }

    fn from_snapshot(id: Uuid, offer: CommercialSnapshot, created_at: String) -> Self {
        Self {
            id,
            status: Status::Draft,
            revision: 1,
            created_at,
            offer,
            confirmed_at: None,
            confirmation_event_id: None,
            source_quotation: None,
        }
    }

    pub(crate) fn from_quotation(
        id: Uuid,
        mut offer: CommercialSnapshot,
        created_at: String,
        source: QuotationSource,
    ) -> Self {
        offer.line.id = Uuid::new_v4();
        let mut order = Self::from_snapshot(id, offer, created_at);
        order.source_quotation = Some(source);
        order
    }

    pub(crate) fn has_quotation_source(&self) -> bool {
        self.source_quotation.is_some()
    }

    pub(crate) fn confirmation_payload(&self) -> Option<crate::delivery::ConfirmedOrder> {
        self.offer.line.confirmation_payload(self.id)
    }

    pub(crate) fn with_shipment_terms(mut self, terms: Option<ShipmentTerms>) -> Self {
        self.offer.line.shipment_terms = terms;
        self
    }

    #[cfg(feature = "preview-execution-proof")]
    pub(crate) fn matches_dispatch_snapshot(
        &self,
        input: &CreateDraft,
        customer_code: &str,
    ) -> bool {
        self.id == input.id
            && self.offer.customer.id == input.customer_id
            && self.offer.customer.code == customer_code
            && self.offer.line.sku == input.sku
            && self.offer.line.product_revision == input.product_revision
            && self.offer.line.quantity == input.quantity
    }

    pub(crate) fn confirmed(mut self, timestamp: String, message_id: Uuid) -> Self {
        self.status = Status::Confirmed;
        self.revision = 2;
        self.confirmed_at = Some(timestamp);
        self.confirmation_event_id = Some(message_id);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{self, doc};
    use serde_json::json;

    #[test]
    fn product_price_is_eur_per_one_each() {
        let price = price_per_each("2490.00").unwrap();
        assert_eq!(
            serde_json::to_value(&price).unwrap(),
            json!({"amount": "2490", "currency": "EUR", "per": {"value": "1", "unit": "EA"}})
        );
        assert_eq!(
            serde_json::to_value(price_per_each("0.07").unwrap()).unwrap()["amount"],
            "0.07"
        );
        for invalid in ["2490", "02.00", "2.999", "-1.00", "+1.00", "2.5"] {
            assert_eq!(price_per_each(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn line_quantity_is_one_to_a_thousand_whole_each() {
        for valid in ["1", "10", "1000"] {
            assert!(valid_line_quantity(&each(valid).unwrap()), "{valid}");
        }
        for (value, unit) in [("0", "EA"), ("1001", "EA"), ("1.5", "EA"), ("-1", "EA")] {
            let quantity = Quantity::parse(value, unit).unwrap();
            assert!(!valid_line_quantity(&quantity), "{value} {unit}");
        }
        assert!(!valid_line_quantity(&Quantity::parse("10", "KG").unwrap()));
        assert_eq!(from_v1_pieces("10"), Some(each("10").unwrap()));
        for invalid in ["0", "010", "1001", "+10", "10.0", "1e1", " 10"] {
            assert_eq!(from_v1_pieces(invalid), None, "{invalid}");
        }
        assert_eq!(v1_pieces(&each("10").unwrap()).as_deref(), Some("10"));
        assert_eq!(v1_pieces(&Quantity::parse("10", "KG").unwrap()), None);
    }

    #[test]
    fn line_net_and_total_are_exact_money() {
        let product = Product {
            sku: "NM-1000".into(),
            revision: "A".into(),
            name: "Module".into(),
            price_eur: "0.07".into(),
        };
        let line = Line::priced(product, each("3").unwrap()).unwrap();
        let view = serde_json::to_value(&line).unwrap();
        assert_eq!(view["quantity"], json!({"value": "3", "unit": "EA"}));
        assert_eq!(view["net"], json!({"amount": "0.21", "currency": "EUR"}));
        assert_eq!(
            line.confirmation_payload(Uuid::new_v4()).unwrap().pieces,
            "3"
        );
    }

    #[test]
    fn draft_input_uses_quantity_and_requires_explicit_terms_when_present() {
        let mut body = json!({
            "id": Uuid::new_v4(),
            "customer_id": Uuid::new_v4(),
            "sku": "NM-1000",
            "product_revision": "A",
            "quantity": {"value": "10", "unit": "EA"},
        });
        let draft: CreateDraft = serde_json::from_value(body.clone()).unwrap();
        assert!(draft.is_valid());
        assert_eq!(draft.shipment_terms, None);
        assert_eq!(serde_json::to_value(draft).unwrap(), body);

        body["shipment_terms"] = "ship-complete".into();
        let draft: CreateDraft = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(draft.shipment_terms, Some(ShipmentTerms::ShipComplete));
        assert_eq!(serde_json::to_value(draft).unwrap(), body);

        for invalid in [serde_json::Value::Null, "partial".into(), true.into()] {
            body["shipment_terms"] = invalid;
            assert!(serde_json::from_value::<CreateDraft>(body.clone()).is_err());
        }
        body.as_object_mut().unwrap().remove("shipment_terms");
        for quantity in [
            json!("10"),
            json!({"value": 10, "unit": "EA"}),
            json!({"value": "10.0", "unit": "EA"}),
        ] {
            body["quantity"] = quantity;
            assert!(serde_json::from_value::<CreateDraft>(body.clone()).is_err());
        }
        body["quantity"] = json!({"value": "10", "unit": "KG"});
        assert!(
            !serde_json::from_value::<CreateDraft>(body.clone())
                .unwrap()
                .is_valid()
        );
        let mut legacy = body.clone();
        legacy.as_object_mut().unwrap().remove("quantity");
        legacy["pieces"] = "10".into();
        assert!(serde_json::from_value::<CreateDraft>(legacy).is_err());
    }

    #[test]
    fn matches_the_published_exact_value_example() {
        let example: serde_json::Value = serde_json::from_str(include_str!(
            "../../../contracts/examples/sales/order-exact-values-v1.json"
        ))
        .unwrap();
        let input: CreateDraft = serde_json::from_value(example["create_draft"].clone()).unwrap();
        assert!(input.is_valid());
        let order: Draft = serde_json::from_value(example["order"].clone()).unwrap();
        assert_eq!(serde_json::to_value(order).unwrap(), example["order"]);
        let product = Product {
            sku: "NM-1000".into(),
            revision: "A".into(),
            name: "Synthetic module".into(),
            price_eur: "2490.50".into(),
        };
        let line = serde_json::to_value(Line::priced(product, input.quantity).unwrap()).unwrap();
        for field in ["quantity", "unit_price", "net"] {
            assert_eq!(line[field], example["order"]["line"][field], "{field}");
        }
    }

    #[derive(Deserialize)]
    struct StoredOrder {
        #[serde(deserialize_with = "stored::<_, CreateDraft, LegacyCreateDraft>")]
        input: CreateDraft,
        draft: Draft,
    }

    fn customer() -> bson::Document {
        let address =
            doc! {"street": "Example 1", "postal_code": "10115", "city": "Berlin", "country": "DE"};
        doc! {
            "id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
            "revision": 1,
            "code": "CUS-SYNTH",
            "name": "Synthetic Customer",
            "profile": {
                "contact": "Synthetic Buyer",
                "address": address.clone(),
                "delivery_address": address,
                "payment_days": 30,
                "currency": "EUR",
                "language": "de",
            },
        }
    }

    #[test]
    fn reads_orders_stored_before_exact_values() {
        let old = doc! {
            "input": {
                "id": "6f0a3c58-2f7f-4a43-a3b0-2a4c5c2f1e01",
                "customer_id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
                "sku": "NM-1000",
                "product_revision": "A",
                "pieces": "10",
            },
            "draft": {
                "id": "6f0a3c58-2f7f-4a43-a3b0-2a4c5c2f1e01",
                "status": "draft",
                "revision": 1,
                "created_at": "2026-12-01T09:00:00Z",
                "customer": customer(),
                "line": {
                    "id": "9b2e6c1d-0a4f-4c3e-8d2b-7e5f1a9c3d20",
                    "sku": "NM-1000",
                    "product_revision": "A",
                    "name": "Module",
                    "unit": "EA",
                    "pieces": "10",
                    "unit_price": "2490.00",
                    "shipment_terms": "ship-complete",
                },
                "currency": "EUR",
                "total": "24900.00",
            },
        };
        // MongoDB decodes collections from raw BSON bytes.
        let read: StoredOrder = bson::from_slice(&bson::to_vec(&old).unwrap()).unwrap();
        assert_eq!(read.input.quantity, each("10").unwrap());
        let view = serde_json::to_value(&read.draft).unwrap();
        assert_eq!(
            view["line"],
            json!({
                "id": "9b2e6c1d-0a4f-4c3e-8d2b-7e5f1a9c3d20",
                "sku": "NM-1000",
                "product_revision": "A",
                "name": "Module",
                "quantity": {"value": "10", "unit": "EA"},
                "unit_price": {"amount": "2490", "currency": "EUR", "per": {"value": "1", "unit": "EA"}},
                "net": {"amount": "24900.00", "currency": "EUR"},
                "shipment_terms": "ship-complete",
            })
        );
        assert_eq!(view["currency"], "EUR");
        assert_eq!(
            view["total"],
            json!({"amount": "24900.00", "currency": "EUR"})
        );

        // A rewritten document uses the new shapes and reads back unchanged.
        let current = bson::to_vec(&doc! {
            "input": bson::to_bson(&read.input).unwrap(),
            "draft": bson::to_bson(&read.draft).unwrap(),
        })
        .unwrap();
        let again: StoredOrder = bson::from_slice(&current).unwrap();
        assert_eq!(again.input, read.input);
        assert_eq!(serde_json::to_value(&again.draft).unwrap(), view);
    }
}
