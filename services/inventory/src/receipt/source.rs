//! Validate the proposed non-commercial Procurement receipt source.
//! This test-gated boundary does not register a runtime route or a receiver grant.

use super::{IssuedLine, Organization, PurchaseLine, Reject};
use crate::netting::Item;
use crate::values::count_unit;
use erp4us_identity::Scope;
use erp4us_procurement::{PurchaseLineKey, PurchaseReceiptSource};
use uuid::Uuid;

pub(crate) use owner::Receiver;
#[cfg(test)]
pub(crate) use owner::tests::{fixture_auth, fixture_headers};
pub(super) use owner::{READ_PERMISSION, verified_scope};
mod owner;

#[derive(Debug)]
pub(super) struct Selected {
    scope: Organization,
    actor: Uuid,
    plan: Uuid,
    purchase: PurchaseLine,
    item: Item,
    ordered: i32,
}

impl Selected {
    pub(super) fn as_issued(&self) -> IssuedLine<'_> {
        IssuedLine {
            scope: self.scope,
            actor: self.actor,
            plan: self.plan,
            purchase: self.purchase,
            item: &self.item,
            unit: count_unit(),
            ordered: self.ordered,
        }
    }
}

/// Call only for an authenticated Procurement response obtained with the
/// same verified actor and organization. Shape is not proof of origin.
fn select(
    scope: Scope,
    requested: PurchaseLine,
    source: &PurchaseReceiptSource,
) -> Result<Selected, Reject> {
    let line = source
        .line(PurchaseLineKey {
            purchase_order_id: requested.order,
            purchase_line_id: requested.line,
        })
        .ok_or(Reject::NotFound)?;
    let ordered = i32::try_from(line.ordered_pieces.get()).map_err(|_| Reject::InvalidSource)?;
    Ok(Selected {
        scope: Organization {
            tenant: scope.tenant,
            organization: scope.organization,
        },
        actor: scope.actor,
        plan: source.plan_id(),
        purchase: requested,
        item: Item {
            sku: line.sku.clone(),
            revision: line.revision.clone(),
        },
        ordered,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use erp4us_procurement::{RECEIPT_SOURCE_MAX_BYTES, Response};
    use serde_json::{Value, json};

    const SCOPE: Scope = Scope {
        tenant: Uuid::from_u128(1),
        organization: Uuid::from_u128(2),
        actor: Uuid::from_u128(3),
    };
    const PLAN: Uuid = Uuid::from_u128(4);
    const PURCHASE: PurchaseLine = PurchaseLine {
        order: Uuid::from_u128(5),
        line: Uuid::from_u128(6),
    };

    fn source() -> Value {
        json!({
            "plan_id": PLAN,
            "lines": [
                {"purchase_order_id": PURCHASE.order, "purchase_line_id": PURCHASE.line,
                    "sku":"NM-ENDPLATE", "revision":null, "unit":"EA", "ordered_pieces":"12"},
                {"purchase_order_id": Uuid::from_u128(7), "purchase_line_id": Uuid::from_u128(8),
                    "sku":"NM-CABLE", "revision":"A", "unit":"EA", "ordered_pieces":"10"},
            ]
        })
    }

    fn read(body: &Value, line: PurchaseLine) -> Result<Selected, Reject> {
        let source = decode(serde_json::to_vec(body).unwrap())?;
        select(SCOPE, line, &source)
    }

    fn decode(body: Vec<u8>) -> Result<PurchaseReceiptSource, Reject> {
        PurchaseReceiptSource::decode(
            PLAN,
            &Response {
                status: 200,
                location: None,
                body,
            },
        )
        .map_err(|_| Reject::InvalidSource)
    }

    #[test]
    fn chooses_only_the_exact_tuple_and_carries_verified_scope_not_response_claims() {
        let source = source();
        let line = read(&source, PURCHASE).unwrap();
        let issued = line.as_issued();
        assert_eq!(issued.plan, PLAN);
        assert_eq!(issued.scope.tenant, SCOPE.tenant);
        assert_eq!(issued.scope.organization, SCOPE.organization);
        assert_eq!(issued.actor, SCOPE.actor);
        assert_eq!(issued.ordered, 12);
        assert_eq!(issued.item.sku, "NM-ENDPLATE");
        assert_eq!(issued.item.revision, None);
        assert_eq!(issued.unit, "EA");
        assert_eq!(
            read(
                &source,
                PurchaseLine {
                    order: Uuid::from_u128(7),
                    ..PURCHASE
                }
            )
            .unwrap_err(),
            Reject::NotFound
        );
    }

    #[test]
    fn rejects_invalid_pin_bounds_and_any_ambiguous_or_commercial_data() {
        for (key, value) in [
            ("unit", json!("KG")),
            ("ordered_pieces", json!("012")),
            ("sku", json!("nm-endplate")),
            ("revision", json!("A/B")),
            ("supplier", json!("not part of the source")),
            ("unit_price", json!("30.10")),
            ("purchase_line_id", json!(Uuid::nil())),
        ] {
            let mut invalid = source();
            invalid["lines"][0][key] = value;
            assert_eq!(read(&invalid, PURCHASE).unwrap_err(), Reject::InvalidSource);
        }
        let mut invalid = source();
        invalid["lines"][0]
            .as_object_mut()
            .unwrap()
            .remove("revision");
        assert_eq!(read(&invalid, PURCHASE).unwrap_err(), Reject::InvalidSource);
        let mut invalid = source();
        invalid["lines"][1] = invalid["lines"][0].clone();
        assert_eq!(read(&invalid, PURCHASE).unwrap_err(), Reject::InvalidSource);
        let mut invalid = source();
        invalid["lines"].as_array_mut().unwrap().reverse();
        assert_eq!(read(&invalid, PURCHASE).unwrap_err(), Reject::InvalidSource);
        let mut invalid = source();
        invalid["plan_id"] = json!(Uuid::from_u128(9));
        assert_eq!(read(&invalid, PURCHASE).unwrap_err(), Reject::InvalidSource);
        let mut invalid = serde_json::to_vec(&source()).unwrap();
        invalid.resize(RECEIPT_SOURCE_MAX_BYTES + 1, b' ');
        assert_eq!(decode(invalid).unwrap_err(), Reject::InvalidSource);
    }
}
