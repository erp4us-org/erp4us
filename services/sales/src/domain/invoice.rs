//! Bill whole delivery notes. Order terms and delivered quantities come only from Sales.
use super::{Customer, Line, MAX_LINES, Offer, Shipment, each, offer};
use erp4us_values::{Currency, Decimal, Money, Quantity, Rounding, UnitPrice, percent_of};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use time::{Date, Duration};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Issue {
    #[serde(with = "uuid::serde::hyphenated")]
    pub command_id: Uuid,
    pub expected_revision: u32,
    pub shipment_ids: Vec<Uuid>,
    pub vat_rates: Vec<Rate>,
    pub payment_days: Option<u16>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rate {
    #[serde(with = "uuid::serde::hyphenated")]
    pub line_id: Uuid,
    pub percent: Decimal,
}

impl Issue {
    pub fn valid(&self) -> bool {
        let mut lines = HashSet::new();
        let mut notes = HashSet::new();
        !self.command_id.is_nil()
            && self.expected_revision > 0
            && self.payment_days.is_none_or(|days| days <= 365)
            && (1..=50).contains(&self.shipment_ids.len())
            && self
                .shipment_ids
                .iter()
                .all(|id| !id.is_nil() && notes.insert(id))
            && (1..=MAX_LINES).contains(&self.vat_rates.len())
            && self.vat_rates.iter().all(|rate| {
                !rate.line_id.is_nil()
                    && lines.insert(rate.line_id)
                    && offer::valid_percent(Some(&rate.percent))
            })
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Invoice {
    #[serde(with = "uuid::serde::hyphenated")]
    pub id: Uuid,
    pub invoice_number: String,
    #[serde(with = "uuid::serde::hyphenated")]
    pub order_id: Uuid,
    pub order_number: String,
    pub issued_at: String,
    #[serde(with = "uuid::serde::hyphenated")]
    pub issued_by: Uuid,
    pub letterhead_revision: Option<u32>,
    pub customer: Customer,
    pub payment_days: u16,
    pub due_date: String,
    pub final_invoice: bool,
    pub delivery_notes: Vec<Note>,
    pub lines: Vec<InvoiceLine>,
    pub taxes: Vec<Tax>,
    pub net: Money,
    pub vat: Money,
    pub total: Money,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Note {
    #[serde(with = "uuid::serde::hyphenated")]
    pub shipment_id: Uuid,
    pub delivery_note_number: String,
    pub shipped_at: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct InvoiceLine {
    #[serde(with = "uuid::serde::hyphenated")]
    pub line_id: Uuid,
    pub sku: String,
    pub name: String,
    pub quantity: Quantity,
    pub unit_price: UnitPrice,
    pub discount_percent: Option<Decimal>,
    pub order_discount: Money,
    pub net: Money,
    pub vat_percent: Decimal,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Tax {
    pub percent: Decimal,
    pub taxable: Money,
    pub amount: Money,
}

// Price the cumulative quantity, then subtract what was priced before. Rounding each
// shipment independently could charge an extra cent for each split of a price per 100.
fn priced(line: &Line, count: i128) -> Option<i128> {
    if count == 0 {
        return Some(0);
    }
    let quantity = each(&count.to_string()).ok()?;
    if quantity.value > line.quantity.value {
        return None;
    }
    Some(line.with_quantity(quantity).ok()?.net.minor_units())
}

fn eur(minor: i128) -> Option<Money> {
    Money::from_minor(minor, Currency::EUR).ok()
}

pub(crate) struct Billing<'a> {
    pub order_id: Uuid,
    pub order_number: String,
    pub offer: &'a Offer,
    pub shipments: &'a [Shipment],
    pub billed: &'a [String],
}

impl Billing<'_> {
    pub fn issue(
        &self,
        input: &Issue,
        today: Date,
        actor: Uuid,
        issued_at: String,
        letterhead_revision: Option<u32>,
    ) -> Option<Invoice> {
        let mut counts = BTreeMap::<Uuid, (i128, i128)>::new();
        let mut notes = Vec::new();
        let billed: HashSet<_> = self.billed.iter().map(String::as_str).collect();
        for shipment in self.shipments {
            let old = billed.contains(shipment.shipment_id.to_string().as_str());
            if input.shipment_ids.contains(&shipment.shipment_id) {
                if old {
                    return None;
                }
                notes.push(Note {
                    shipment_id: shipment.shipment_id,
                    delivery_note_number: shipment.delivery_note_number.clone(),
                    shipped_at: shipment.shipped_at.clone(),
                });
            } else if !old {
                continue;
            }
            if !shipment.valid() {
                return None;
            }
            for item in &shipment.lines {
                let line = self
                    .offer
                    .lines()
                    .iter()
                    .find(|line| line.id == item.line_id)?;
                if line.is_service()
                    || item.sku != line.sku
                    || item.product_revision != line.product_revision
                {
                    return None;
                }
                let (before, now) = counts.entry(item.line_id).or_default();
                if old {
                    *before += item.quantity.value.units();
                } else {
                    *now += item.quantity.value.units();
                }
            }
        }
        if notes.len() != input.shipment_ids.len() || notes.is_empty() {
            return None;
        }
        let goods = self.offer.lines().iter().filter(|l| !l.is_service());
        let mut subtotal = 0;
        for line in goods.clone() {
            subtotal += priced(line, counts.entry(line.id).or_default().0)?;
        }
        let discount = |cents| match self.offer.discount() {
            Some((rate, _)) => Some(
                percent_of(&eur(cents)?, rate, Rounding::COMMERCIAL)
                    .ok()?
                    .minor_units(),
            ),
            None => Some(0),
        };
        let mut final_invoice = true;
        let mut groups = BTreeMap::<Decimal, i128>::new();
        let mut lines = Vec::new();
        for line in goods {
            let &(before, now) = counts.get(&line.id)?;
            final_invoice &= before + now == line.quantity.value.units();
            if now == 0 {
                continue;
            }
            let rate = input
                .vat_rates
                .iter()
                .find(|r| r.line_id == line.id)?
                .percent;
            let increment = priced(line, before + now)? - priced(line, before)?;
            let allowance = discount(subtotal + increment)? - discount(subtotal)?;
            subtotal += increment;
            let net = eur(increment - allowance)?;
            *groups.entry(rate).or_default() += net.minor_units();
            lines.push(InvoiceLine {
                line_id: line.id,
                sku: line.sku.clone(),
                name: line.name.clone(),
                quantity: each(&now.to_string()).ok()?,
                unit_price: line.unit_price.clone(),
                discount_percent: line.discount_percent,
                order_discount: eur(allowance)?,
                net,
                vat_percent: rate,
            });
        }
        if lines.len() != input.vat_rates.len() {
            return None;
        }
        let mut taxes = Vec::new();
        for (percent, cents) in groups {
            let taxable = eur(cents)?;
            let amount = percent_of(&taxable, &percent, Rounding::COMMERCIAL).ok()?;
            taxes.push(Tax {
                percent,
                taxable,
                amount,
            });
        }
        let net = Money::sum(Currency::EUR, lines.iter().map(|l| &l.net)).ok()?;
        let vat = Money::sum(Currency::EUR, taxes.iter().map(|t| &t.amount)).ok()?;
        let total = net.checked_add(&vat).ok()?;
        let customer = self.offer.customer().clone();
        let payment_days = input.payment_days.unwrap_or(customer.profile.payment_days);
        Some(Invoice {
            id: input.command_id,
            invoice_number: String::new(),
            order_id: self.order_id,
            order_number: self.order_number.clone(),
            issued_by: actor,
            issued_at,
            letterhead_revision,
            customer,
            payment_days,
            due_date: today
                .checked_add(Duration::days(payment_days.into()))?
                .to_string(),
            final_invoice,
            delivery_notes: notes,
            lines,
            taxes,
            net,
            vat,
            total,
        })
    }
}

#[test]
fn split_deliveries_reconcile_discounts_and_cannot_be_billed_twice() {
    use super::shipment::tests::shipment;
    use serde_json::{Value, from_value, to_value};
    let example: Value = serde_json::from_str(include_str!(
        "../../../../contracts/examples/sales/invoice-v1.json"
    ))
    .unwrap();
    let expected = &example["invoice"];
    let mut input: Issue = from_value(example["issue"].clone()).unwrap();
    let id = input.vat_rates[0].line_id;
    let line = Line::new(
        id,
        "NM-1000".into(),
        Some("A".into()),
        "Motor".into(),
        each("2").unwrap(),
        from_value(expected["lines"][0]["unit_price"].clone()).unwrap(),
        Some("10".parse().unwrap()),
    )
    .unwrap();
    let offer = Offer::total(
        from_value(expected["customer"].clone()).unwrap(),
        vec![line],
        Some("10".parse().unwrap()),
    )
    .unwrap();
    let first = input.shipment_ids[0];
    let second = Uuid::from_u128(2);
    let shipments = [
        shipment(first.as_u128(), "DN-00000001", &[(id, "1", "1")]),
        shipment(second.as_u128(), "DN-00000002", &[(id, "1", "2")]),
    ];
    let mut billing = Billing {
        order_id: from_value(expected["order_id"].clone()).unwrap(),
        order_number: "SO-00000001".into(),
        offer: &offer,
        shipments: &shipments,
        billed: &[],
    };
    let issue = |b: &Billing<'_>, i: &Issue| {
        b.issue(
            i,
            super::parse_date("2026-12-17").unwrap(),
            from_value(expected["issued_by"].clone()).unwrap(),
            "2026-12-17T09:00:00Z".into(),
            Some(1),
        )
    };
    let mut partial = issue(&billing, &input).unwrap();
    partial.invoice_number = "INV-00000001".into();
    assert_eq!(&to_value(&partial).unwrap(), expected);
    input.shipment_ids.push(second);
    let all = issue(&billing, &input).unwrap();
    assert!(all.final_invoice);
    assert_eq!(&all.net, offer.total_amount());
    let billed = [first.to_string()];
    billing.billed = &billed;
    assert!(issue(&billing, &input).is_none());
    input.shipment_ids = vec![second];
    let last = issue(&billing, &input).unwrap();
    assert!(last.final_invoice);
    assert_eq!(partial.net.checked_add(&last.net).unwrap(), all.net);
    input.shipment_ids.push(second);
    assert!(!input.valid());
}
