//! Test-only bridge between a stored Inventory plan and run requirements.
//! Callers must read the plan and holds within the same authorized snapshot.

use super::{Plan, PlanRow, key};
use crate::netting::{
    Item, positive,
    readiness::{Destination, Requirements, Unavailable, decode_frozen, select},
};
use erp4us_identity::Scope;
use mongodb::bson::{self, Document};
use std::collections::BTreeMap;
use uuid::Uuid;

fn reconcile(row: &PlanRow) -> Result<(i32, i32, i32), Unavailable> {
    let pieces = |s: &str| {
        if s == "0" { Some(0) } else { positive(s) }
    };
    let requested = positive(&row.requested).ok_or(Unavailable::InvalidEvidence)?;
    let reserved = pieces(&row.reserved).ok_or(Unavailable::InvalidEvidence)?;
    let uncovered = pieces(&row.uncovered).ok_or(Unavailable::InvalidEvidence)?;
    if reserved.checked_add(uncovered) != Some(requested) || !row.item.valid() {
        return Err(Unavailable::InvalidEvidence);
    }
    Ok((requested, reserved, uncovered))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Basis {
    pub(crate) plan: Uuid,
    pub(crate) warehouse: Uuid,
    pub(crate) requirements: Requirements,
    pub(crate) original_holds: BTreeMap<Item, i32>,
}

pub(crate) fn decode(
    record: &Document,
    scope: Scope,
    order: Uuid,
    line: Uuid,
    output: &Item,
) -> Result<Basis, Unavailable> {
    let invalid = Unavailable::InvalidEvidence;
    let expected = key(scope, order, line).map_err(|_| Unavailable::InvalidEvidence)?;
    if record.get_i32("schemaVersion") != Ok(1)
        || record.get_document("_id") != Ok(&expected)
        || scope.tenant.is_nil()
        || scope.organization.is_nil()
    {
        return Err(invalid);
    }
    let plan: Plan = record
        .get_document("plan")
        .ok()
        .and_then(|value| bson::from_document(value.clone()).ok())
        .ok_or(Unavailable::InvalidEvidence)?;
    if plan.order_id != order
        || plan.line_id != line
        || plan.id.is_nil()
        || plan.warehouse_id.is_nil()
        || plan.source_event_id.is_nil()
        || plan.unit != "EA"
    {
        return Err(invalid);
    }
    let tree = decode_frozen(
        record
            .get_array("structure")
            .map_err(|_| Unavailable::InvalidEvidence)?,
    )?;
    let root = Item {
        sku: plan.sku,
        revision: Some(plan.product_revision),
    };
    let mut original_make = BTreeMap::new();
    let mut original_rows = BTreeMap::new();
    for (is_assembly, rows) in [(true, plan.production), (false, plan.materials)] {
        for row in &rows {
            let (requested, reserved, uncovered) = reconcile(row)?;
            if is_assembly != row.item.revision.is_some()
                || original_rows
                    .insert(row.item.clone(), (requested, reserved))
                    .is_some()
                || (row.item == root
                    && (Some(requested) != positive(&plan.pieces) || reserved != 0))
            {
                return Err(Unavailable::InvalidEvidence);
            }
            if is_assembly && uncovered > 0 {
                original_make.insert(row.item.clone(), uncovered);
            }
        }
    }
    let requirements = select(&root, &tree, &original_make, output)?;
    if let Destination::ParentRun { required, .. } = &requirements.destination
        && !original_rows
            .get(output)
            .is_some_and(|(requested, reserved)| {
                requested == required
                    && reserved.checked_add(requirements.output_pieces) == Some(*required)
            })
    {
        return Err(invalid);
    }
    let original_holds = requirements
        .inputs
        .iter()
        .map(|(item, required)| match original_rows.get(item) {
            Some((requested, reserved)) if requested == required => Ok((item.clone(), *reserved)),
            _ => Err(Unavailable::InvalidEvidence),
        })
        .collect::<Result<_, _>>()?;
    Ok(Basis {
        plan: plan.id,
        warehouse: plan.warehouse_id,
        requirements,
        original_holds,
    })
}

#[test]
fn binds_frozen_requirements_to_one_scoped_plan_and_refuses_inconsistent_rows() {
    use mongodb::bson::{Bson, doc};
    let id = Uuid::from_u128(1);
    let line = Uuid::from_u128(2);
    let scope = Scope {
        tenant: Uuid::from_u128(3),
        organization: Uuid::from_u128(4),
        actor: Uuid::from_u128(5),
    };
    let frame = Item {
        sku: "NM-1100".into(),
        revision: Some("A".into()),
    };
    let plan = doc! {
        "id": id.to_string(), "order_id": id.to_string(), "line_id": line.to_string(),
        "warehouse_id": id.to_string(), "source_event_id": id.to_string(),
        "sku": "NM-1000", "product_revision": "A", "pieces": "10", "unit": "EA",
        "created_at": "2026-11-28T08:00:00Z",
        "production": [
            {"sku": "NM-1000", "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"},
            {"sku": "NM-1100", "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"},
        ],
        "materials": [
            {"sku": "NM-ENDPLATE", "revision": Bson::Null, "requested": "20", "reserved": "8", "uncovered": "12"},
        ],
    };
    let structure = doc! {
        "item": {"sku": "NM-1100", "revision": "A"}, "per_parent": 1,
        "children": [{"item": {"sku": "NM-ENDPLATE", "revision": Bson::Null}, "per_parent": 2, "children": []}],
    };
    let record = doc! {"_id": key(scope, id, line).unwrap(), "schemaVersion": 1, "plan": plan, "structure": [structure]};
    let proof = decode(&record, scope, id, line, &frame).unwrap();
    let plate = Item {
        sku: "NM-ENDPLATE".into(),
        revision: None,
    };
    assert_eq!(proof.plan, id);
    assert_eq!(proof.warehouse, id);
    assert_eq!(proof.requirements.output_pieces, 10);
    assert_eq!(
        proof.requirements.inputs,
        BTreeMap::from([(plate.clone(), 20)])
    );
    assert_eq!(proof.original_holds, BTreeMap::from([(plate, 8)]));
    assert_eq!(
        decode(
            &record,
            Scope {
                organization: id,
                ..scope
            },
            id,
            line,
            &frame
        ),
        Err(Unavailable::InvalidEvidence)
    );
    let mut missing = record.clone();
    missing.remove("structure");
    assert_eq!(
        decode(&missing, scope, id, line, &frame),
        Err(Unavailable::InvalidEvidence)
    );
    let mut conflict = record;
    let materials = conflict
        .get_document_mut("plan")
        .unwrap()
        .get_array_mut("materials")
        .unwrap();
    materials[0]
        .as_document_mut()
        .unwrap()
        .extend(doc! {"requested": "21", "uncovered": "13"});
    assert_eq!(
        decode(&conflict, scope, id, line, &frame),
        Err(Unavailable::InvalidEvidence)
    );
}
