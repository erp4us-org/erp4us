use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateDraft {
    #[serde(with = "uuid::serde::hyphenated")]
    pub id: Uuid,
    #[serde(with = "uuid::serde::hyphenated")]
    pub customer_id: Uuid,
    pub sku: String,
    pub product_revision: String,
    pub pieces: String,
    #[serde(
        default,
        deserialize_with = "explicit_shipment_terms",
        skip_serializing_if = "Option::is_none"
    )]
    pub shipment_terms: Option<ShipmentTerms>,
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
    pub(crate) fn quantity(&self) -> Option<u16> {
        if self.id.is_nil()
            || self.customer_id.is_nil()
            || !valid_sku(&self.sku)
            || !valid_product_revision(&self.product_revision)
        {
            return None;
        }
        pieces(&self.pieces)
    }
}

pub(crate) fn valid_sku(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn valid_product_revision(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(crate) fn pieces(value: &str) -> Option<u16> {
    if !(1..=4).contains(&value.len())
        || value.starts_with('0')
        || !value.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    value.parse().ok().filter(|n| (1..=1000).contains(n))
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
    unit: Unit,
    pieces: String,
    unit_price: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shipment_terms: Option<ShipmentTerms>,
}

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

#[derive(Clone, Deserialize, Serialize)]
enum Currency {
    #[serde(rename = "EUR")]
    Eur,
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

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct CommercialSnapshot {
    customer: Customer,
    line: Line,
    currency: Currency,
    total: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct QuotationSource {
    #[serde(with = "uuid::serde::hyphenated")]
    pub id: Uuid,
    pub quotation_number: String,
    pub accepted_revision: u32,
}

// Unit prices are capped at 9,999,999.99 EUR and at most 1000 EA, so totals
// fit the public ten-digit euro limit. No binary floating point or rounding.
fn unit_cents(decimal: &str) -> Option<u64> {
    let (euros, cents) = decimal.split_once('.')?;
    if !(1..=7).contains(&euros.len())
        || (euros.len() > 1 && euros.starts_with('0'))
        || cents.len() != 2
        || !euros
            .bytes()
            .chain(cents.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(euros.parse::<u64>().ok()? * 100 + cents.parse::<u64>().ok()?)
}

impl CommercialSnapshot {
    pub(crate) fn order_input(&self, id: Uuid) -> CreateDraft {
        CreateDraft {
            id,
            customer_id: self.customer.id,
            sku: self.line.sku.clone(),
            product_revision: self.line.product_revision.clone(),
            pieces: self.line.pieces.clone(),
            shipment_terms: self.line.shipment_terms,
        }
    }

    pub(crate) fn new(
        input: &CreateDraft,
        quantity: u16,
        customer: Customer,
        product: Product,
    ) -> Option<Self> {
        let (line, total) = Line::priced(product, input.pieces.clone(), quantity)?;
        Some(Self {
            customer,
            line,
            currency: Currency::Eur,
            total: format_eur(total),
        })
    }
}

pub(crate) fn format_eur(cents: u64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

impl Line {
    pub(crate) fn priced(product: Product, pieces: String, quantity: u16) -> Option<(Self, u64)> {
        let total = unit_cents(&product.price_eur)?.checked_mul(u64::from(quantity))?;
        Some((
            Self {
                id: Uuid::new_v4(),
                sku: product.sku,
                product_revision: product.revision,
                name: product.name,
                unit: Unit::Each,
                pieces,
                unit_price: product.price_eur,
                shipment_terms: None,
            },
            total,
        ))
    }

    pub(crate) fn confirmation_payload(&self, order_id: Uuid) -> crate::delivery::ConfirmedOrder {
        crate::delivery::ConfirmedOrder {
            order_id,
            revision: 2,
            line_id: self.id,
            sku: self.sku.clone(),
            product_revision: self.product_revision.clone(),
            unit: self.unit,
            pieces: self.pieces.clone(),
        }
    }
}

impl Draft {
    pub(crate) fn new(
        input: &CreateDraft,
        quantity: u16,
        customer: Customer,
        product: Product,
        created_at: String,
    ) -> Option<Self> {
        let offer = CommercialSnapshot::new(input, quantity, customer, product)?;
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

    pub(crate) fn confirmation_payload(&self) -> crate::delivery::ConfirmedOrder {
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
            && self.offer.line.pieces == input.pieces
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

    #[test]
    fn unit_price_uses_exact_bounded_cents() {
        assert_eq!(unit_cents("2490.00"), Some(249_000));
        assert_eq!(unit_cents("0.07"), Some(7));
        for invalid in ["2490", "02.00", "2.999", "-1.00", "+1.00", "10000000.00"] {
            assert_eq!(unit_cents(invalid), None);
        }
    }

    #[test]
    fn quantity_requires_canonical_whole_pieces() {
        let mut draft = CreateDraft {
            id: Uuid::new_v4(),
            customer_id: Uuid::new_v4(),
            sku: "NM-1000".into(),
            product_revision: "A".into(),
            pieces: "10".into(),
            shipment_terms: None,
        };
        assert_eq!(draft.quantity(), Some(10));
        for invalid in ["0", "010", "1001", "+10", "10.0", "1e1", " 10"] {
            draft.pieces = invalid.into();
            assert_eq!(draft.quantity(), None);
        }
    }

    #[test]
    fn draft_terms_are_optional_but_require_the_exact_explicit_value_when_present() {
        let mut body = serde_json::json!({
            "id": Uuid::new_v4(),
            "customer_id": Uuid::new_v4(),
            "sku": "NM-1000",
            "product_revision": "A",
            "pieces": "10",
        });
        let draft: CreateDraft = serde_json::from_value(body.clone()).unwrap();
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
    }
}
