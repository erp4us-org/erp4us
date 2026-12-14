//! Explain the committed net plan, without querying live stock or purchases.

use super::{PathError, Plan, READ, UNAVAILABLE, key, require_legacy};
use crate::values::count_unit;
use crate::{
    netting::{self, Item, NetRow, Node},
    query::{Inventory, authorize},
};
use axum::{
    Json,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderMap, StatusCode},
};
use erp4us_identity::Scope;
use mongodb::{
    Database,
    bson::{Bson, Document, doc, from_document},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::timeout;
use uuid::Uuid;

pub(crate) const PATH: &str =
    "/v1/inventory/reservations/{order_id}/{line_id}/material-plan/{plan_id}/shortages";

type Selection = Path<(String, String, String)>;

#[derive(Debug, Serialize)]
pub(crate) struct Explanation {
    basis: &'static str,
    plan_id: Uuid,
    order_id: Uuid,
    line_id: Uuid,
    sku: String,
    product_revision: String,
    created_at: String,
    source_event_id: Uuid,
    material_plan_path: String,
    unit: &'static str,
    current_allocation: &'static str,
    expected_open_purchase_supply: &'static str,
    shortages: Vec<Shortage>,
}

#[derive(Debug, Serialize)]
struct Shortage {
    sku: String,
    requested: String,
    reserved: String,
    uncovered: String,
    parent_paths: Option<BTreeSet<Vec<Item>>>,
}

pub(crate) async fn get(
    State(state): State<Inventory>,
    headers: HeaderMap,
    path: Result<Selection, PathRejection>,
) -> Result<Json<Explanation>, StatusCode> {
    let scope = authorize(&state.auth, &headers, READ)?;
    authorize(&state.auth, &headers, "manufacturing.plan.read")?;
    let Path((order, line, plan)) = path.map_err(|_| StatusCode::BAD_REQUEST)?;
    let parse_id = |raw: String| {
        Uuid::parse_str(&raw)
            .ok()
            .filter(|id| !id.is_nil() && id.to_string() == raw)
            .ok_or(StatusCode::BAD_REQUEST)
    };
    read(
        &state.db,
        scope,
        parse_id(order)?,
        parse_id(line)?,
        parse_id(plan)?,
    )
    .await
    .map(Json)
}

pub(crate) async fn read(
    db: &Database,
    scope: Scope,
    order: Uuid,
    line: Uuid,
    selected_plan: Uuid,
) -> Result<Explanation, StatusCode> {
    let id = key(scope, order, line)?;
    let saved = timeout(Duration::from_secs(3), async {
        db.collection::<Document>("material_plans")
            .find_one(doc! {"_id": id})
            .await
    })
    .await
    .map_err(|_| UNAVAILABLE)?
    .map_err(|_| UNAVAILABLE)?
    .ok_or(StatusCode::NOT_FOUND)?;
    explain(&saved, order, line, selected_plan)
}

fn explain(
    saved: &Document,
    order: Uuid,
    line: Uuid,
    selected_plan: Uuid,
) -> Result<Explanation, StatusCode> {
    let Frozen {
        plan,
        rows,
        mut paths,
    } = decode(saved, order, line, selected_plan).map_err(|error| match error {
        FrozenError::Changed => StatusCode::CONFLICT,
        FrozenError::Unsupported => StatusCode::NOT_FOUND,
        FrozenError::Invalid => UNAVAILABLE,
    })?;
    let shortages = rows
        .into_iter()
        .filter(|(item, row)| item.revision.is_none() && row.uncovered() > 0)
        .map(|(item, row)| {
            let parent_paths = match &mut paths {
                None => None,
                Some(paths) => Some(paths.remove(&item).ok_or(UNAVAILABLE)?),
            };
            Ok(Shortage {
                sku: item.sku,
                requested: row.requested.to_string(),
                reserved: row.reserved.to_string(),
                uncovered: row.uncovered().to_string(),
                parent_paths,
            })
        })
        .collect::<Result<_, StatusCode>>()?;
    Ok(Explanation {
        basis: "frozen_net_plan",
        plan_id: plan.id,
        order_id: order,
        line_id: line,
        sku: plan.sku,
        product_revision: plan.product_revision,
        created_at: plan.created_at,
        source_event_id: plan.source_event_id,
        material_plan_path: format!("/v1/inventory/reservations/{order}/{line}/material-plan"),
        unit: count_unit(),
        current_allocation: "not_evaluated",
        expected_open_purchase_supply: "not_evaluated",
        shortages,
    })
}

pub(crate) struct Frozen {
    pub(crate) plan: Plan,
    pub(crate) rows: BTreeMap<Item, NetRow>,
    pub(crate) paths: Option<ParentPaths>,
}

pub(crate) enum FrozenError {
    Changed,
    Unsupported,
    Invalid,
}

pub(crate) fn decode(
    saved: &Document,
    order: Uuid,
    line: Uuid,
    selected_plan: Uuid,
) -> Result<Frozen, FrozenError> {
    use FrozenError::{Changed, Invalid};

    require_legacy(saved).map_err(|error| match error {
        PathError::OtherMajor => FrozenError::Unsupported,
        PathError::Invalid => Invalid,
    })?;
    let plan: Plan = from_document(saved.get_document("plan").map_err(|_| Invalid)?.clone())
        .map_err(|_| Invalid)?;
    if saved.get_i32("schemaVersion") != Ok(1)
        || plan.order_id != order
        || plan.line_id != line
        || plan.id.is_nil()
        || plan.source_event_id.is_nil()
        || plan.warehouse_id.is_nil()
        || plan.unit != count_unit()
        || OffsetDateTime::parse(&plan.created_at, &Rfc3339).is_err()
    {
        return Err(Invalid);
    }
    if plan.id != selected_plan {
        return Err(Changed);
    }
    let root = Item {
        sku: plan.sku.clone(),
        revision: Some(plan.product_revision.clone()),
    };
    let pieces = netting::positive(&plan.pieces)
        .filter(|n| *n <= 1000)
        .ok_or(Invalid)?;
    let mut rows = frozen_rows(&plan).ok_or(Invalid)?;
    if rows.remove(&root)
        != Some(NetRow {
            requested: pieces,
            reserved: 0,
        })
    {
        return Err(Invalid);
    }
    let paths = match saved.get("structure") {
        None => None,
        Some(Bson::Array(raw)) => {
            let tree = netting::frozen::decode(raw, &root).map_err(|_| Invalid)?;
            Some(shortage_paths(&tree, &root, pieces, &rows).ok_or(Invalid)?)
        }
        Some(_) => return Err(Invalid),
    };
    Ok(Frozen { plan, rows, paths })
}

fn frozen_rows(plan: &Plan) -> Option<BTreeMap<Item, NetRow>> {
    if plan.production.len().saturating_add(plan.materials.len()) > 257 {
        return None;
    }
    let mut rows = BTreeMap::new();
    for (assembly, group) in [(true, &plan.production), (false, &plan.materials)] {
        for row in group {
            if assembly != row.item.revision.is_some()
                || rows.insert(row.item.clone(), row.checked()?).is_some()
            {
                return None;
            }
        }
    }
    Some(rows)
}

type ParentPaths = BTreeMap<Item, BTreeSet<Vec<Item>>>;

fn shortage_paths(
    tree: &[Node],
    root: &Item,
    pieces: i32,
    saved: &BTreeMap<Item, NetRow>,
) -> Option<ParentPaths> {
    // Replaying the same greedy traversal with only the stock it actually consumed
    // reproduces the original per-branch netting, including stocked subassemblies.
    let available = netting::items(tree)
        .into_iter()
        .map(|item| {
            let held = saved.get(&item).map_or(0, |row| row.reserved);
            (item, held)
        })
        .collect();
    let mut paths = ParentPaths::new();
    let replayed = netting::allocate_with_paths(tree, pieces, available, |item, path| {
        paths.entry(item.clone()).or_default().insert(
            std::iter::once(root.clone())
                .chain(path.iter().map(|assembly| (*assembly).clone()))
                .collect(),
        );
    })
    .ok()?;
    (replayed == *saved).then_some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson;
    use serde_json::{json, to_value};

    fn plan(available: i32) -> Document {
        let branches = ["FIRST", "SECOND", "STOCKED"].map(|sku| {
            json!({
                "sku": sku, "name": sku, "revision": "A", "pieces": "10",
                "children": [{"sku": "LEAF", "name": "Leaf", "revision": null, "pieces": "20", "children": []}]
            })
        });
        let gross = serde_json::from_value(json!({
            "sku": "ROOT", "revision": "A", "pieces": "10", "tree": branches, "materials": [],
        }))
        .unwrap();
        let tree = netting::checked(
            gross,
            &Item {
                sku: "ROOT".into(),
                revision: Some("A".into()),
            },
            10,
        )
        .unwrap();
        let available = netting::items(&tree)
            .into_iter()
            .map(|item| {
                let stock = match item.sku.as_str() {
                    "STOCKED" => 10,
                    "LEAF" => available,
                    _ => 0,
                };
                (item, stock)
            })
            .collect();
        let mut production = vec![doc! {
            "sku": "ROOT", "revision": "A", "requested": "10", "reserved": "0", "uncovered": "10"
        }];
        let mut materials = Vec::new();
        for (item, row) in netting::allocate(&tree, 10, available).unwrap() {
            let assembly = item.revision.is_some();
            let row = super::super::PlanRow::new(item, row);
            let target = if assembly {
                &mut production
            } else {
                &mut materials
            };
            target.push(bson::to_document(&row).unwrap());
        }
        let id = Uuid::from_u128(1).to_string();
        doc! {
            "schemaVersion": 1, "structure": bson::to_bson(&tree).unwrap(),
            "plan": {
                "id": &id, "order_id": &id, "line_id": &id, "source_event_id": &id,
                "warehouse_id": &id, "sku": "ROOT", "product_revision": "A", "pieces": "10",
                "unit": "EA", "created_at": "2026-11-28T08:00:00Z",
                "production": production, "materials": materials,
            },
        }
    }

    fn result(saved: &Document) -> Result<Explanation, StatusCode> {
        let id = Uuid::from_u128(1);
        explain(saved, id, id, id)
    }

    #[test]
    fn shared_leaf_is_counted_once_and_only_uncovered_branches_are_returned() {
        let root = json!({"sku": "ROOT", "revision": "A"});
        let first = json!({"sku": "FIRST", "revision": "A"});
        let second = json!({"sku": "SECOND", "revision": "A"});
        let shortage =
            |stock| to_value(result(&plan(stock)).unwrap()).unwrap()["shortages"].clone();
        assert_eq!(
            shortage(8),
            json!([{
                "sku": "LEAF", "requested": "40", "reserved": "8", "uncovered": "32",
                "parent_paths": [[root, first], [root, second]],
            }])
        );
        assert_eq!(
            shortage(22),
            json!([{
                "sku": "LEAF", "requested": "40", "reserved": "22", "uncovered": "18",
                "parent_paths": [[root, second]],
            }])
        );
        assert_eq!(shortage(40), json!([]));
    }

    #[test]
    fn reports_missing_paths_and_refuses_stale_or_ambiguous_evidence() {
        let mut saved = plan(8);
        let id = Uuid::from_u128(1);
        assert_eq!(
            explain(&saved, id, id, Uuid::from_u128(2)).unwrap_err(),
            StatusCode::CONFLICT
        );
        saved.remove("structure");
        let legacy = result(&saved).unwrap();
        assert!(legacy.shortages[0].parent_paths.is_none());
        assert_eq!(legacy.shortages[0].uncovered, "32");
        saved.insert("structure", Bson::Null);
        assert_eq!(result(&saved).unwrap_err(), UNAVAILABLE);

        let mut inconsistent = plan(8);
        let rows = inconsistent
            .get_document_mut("plan")
            .unwrap()
            .get_array_mut("materials")
            .unwrap();
        rows[0]
            .as_document_mut()
            .unwrap()
            .extend(doc! {"requested": "41", "uncovered": "33"});
        assert_eq!(result(&inconsistent).unwrap_err(), UNAVAILABLE);

        let mut duplicate = plan(8);
        let rows = duplicate
            .get_document_mut("plan")
            .unwrap()
            .get_array_mut("materials")
            .unwrap();
        rows.push(rows[0].clone());
        assert_eq!(result(&duplicate).unwrap_err(), UNAVAILABLE);
    }
}
