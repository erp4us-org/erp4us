use super::{Reject, records};
use crate::netting::{Item, MAX_PIECES, Node, PathDeficit, leaf_path, positive};
use mongodb::bson::{self, Document};
use serde::Serialize;
use uuid::Uuid;

pub(in crate::receipt) enum PathRead {
    Current(PreparedPaths),
    RevisionChanged,
    NoShortage,
}

pub(in crate::receipt) struct PreparedPaths {
    pub root: Item,
    pub pieces: i32,
    frozen: Vec<Node>,
    trace: Vec<PathDeficit>,
    plan_id: Uuid,
    allocation_revision: Uuid,
    sku: String,
}

#[derive(Serialize)]
pub(in crate::receipt) struct ShortagePaths {
    plan_id: Uuid,
    allocation_revision: Uuid,
    sku: String,
    attribution: Attribution,
    paths: Vec<Occurrence>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Attribution {
    SingleAffectedPath,
    ContributingPaths,
}

#[derive(Serialize)]
struct Occurrence {
    reference: String,
    segments: Vec<Item>,
}

impl PreparedPaths {
    pub(super) fn from_record(
        record: Document,
        root: Item,
        plan_id: Uuid,
        allocation_revision: Uuid,
        sku: String,
    ) -> Result<Self, Reject> {
        let plan = record
            .get_document("plan")
            .map_err(|_| Reject::InvalidState)?;
        let pieces = plan
            .get_str("pieces")
            .ok()
            .and_then(positive)
            .filter(|pieces| *pieces <= 1000)
            .ok_or(Reject::InvalidState)?;
        let material = plan
            .get_array("materials")
            .map_err(|_| Reject::InvalidState)?
            .iter()
            .filter_map(|row| row.as_document())
            .find(|row| row.get_str("sku") == Ok(&sku))
            .ok_or(Reject::InvalidState)?;
        let initial_missing = records::material_quantities(material)?.buy;
        let frozen = record
            .get("structure")
            .cloned()
            .ok_or(Reject::InvalidState)?;
        let trace = record
            .get_document("leafShortagePathsV1")
            .ok()
            .and_then(|paths| paths.get(&sku))
            .cloned()
            .ok_or(Reject::InvalidState)?;
        let frozen: Vec<Node> = bson::from_bson(frozen).map_err(|_| Reject::InvalidState)?;
        let trace: Vec<PathDeficit> = bson::from_bson(trace).map_err(|_| Reject::InvalidState)?;
        check_trace(&trace, initial_missing)?;
        Ok(Self {
            root,
            pieces,
            frozen,
            trace,
            plan_id,
            allocation_revision,
            sku,
        })
    }

    /// Use a fresh, same-caller Manufacturing result only if it corroborates
    /// the exact structure under which Inventory committed the netting trace.
    pub(in crate::receipt) fn corroborate(self, pinned: &[Node]) -> Result<ShortagePaths, Reject> {
        if pinned != self.frozen {
            return Err(Reject::InvalidState);
        }
        let paths = self
            .trace
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let mut segments = vec![self.root.clone()];
                segments.extend(
                    leaf_path(pinned, &entry.positions, &self.sku).ok_or(Reject::InvalidState)?,
                );
                Ok(Occurrence {
                    reference: format!("{}-{}", self.sku, index + 1),
                    segments,
                })
            })
            .collect::<Result<Vec<_>, Reject>>()?;
        Ok(ShortagePaths {
            plan_id: self.plan_id,
            allocation_revision: self.allocation_revision,
            sku: self.sku,
            attribution: if paths.len() == 1 {
                Attribution::SingleAffectedPath
            } else {
                Attribution::ContributingPaths
            },
            paths,
        })
    }
}

fn check_trace(trace: &[PathDeficit], initial_missing: i32) -> Result<(), Reject> {
    if !(1..=256).contains(&trace.len())
        || trace
            .windows(2)
            .any(|pair| pair[0].positions >= pair[1].positions)
        || trace.iter().try_fold(0_i32, |sum, path| {
            if !(1..=MAX_PIECES).contains(&path.initial_missing) {
                return None;
            }
            sum.checked_add(path.initial_missing)
        }) != Some(initial_missing)
    {
        return Err(Reject::InvalidState);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netting::GrossPlan;
    use mongodb::bson::doc;
    use serde_json::json;

    fn path(position: u16, initial_missing: i32) -> PathDeficit {
        PathDeficit {
            positions: vec![position, 1],
            initial_missing,
        }
    }

    #[test]
    fn rejects_an_incomplete_or_reordered_initial_shortage_trace() {
        assert!(check_trace(&[path(2, 4), path(3, 8)], 12).is_ok());
        for trace in [
            vec![path(2, 4)],
            vec![path(3, 8), path(2, 4)],
            vec![path(2, 4), path(2, 8)],
            vec![path(2, 0), path(3, 12)],
        ] {
            assert_eq!(check_trace(&trace, 12), Err(Reject::InvalidState));
        }
    }

    #[test]
    fn exact_pinned_tree_returns_shared_paths_without_splitting_holds() {
        let root = Item {
            sku: "ROOT".into(),
            revision: Some("A".into()),
        };
        let tree = |second: &str| {
            let gross: GrossPlan = serde_json::from_value(json!({
                "sku": "ROOT", "revision": "A", "pieces": "10", "tree": [
                    {"sku": "LEFT", "revision": "B", "pieces": "10", "children": [
                        {"sku": "PLATE", "revision": null, "pieces": "10", "children": []}
                    ]},
                    {"sku": second, "revision": "C", "pieces": "10", "children": [
                        {"sku": "PLATE", "revision": null, "pieces": "10", "children": []}
                    ]}
                ]
            }))
            .unwrap();
            gross.checked(&root, 10).unwrap()
        };
        let frozen = tree("RIGHT");
        let record = doc! {
            "plan": {"pieces": "10", "materials": [
                {"sku": "PLATE", "requested": "20", "reserved": "8", "uncovered": "12"}
            ]},
            "structure": bson::to_bson(&frozen).unwrap(),
            "leafShortagePathsV1": {"PLATE": bson::to_bson(&vec![path(1, 2), path(2, 10)]).unwrap()}
        };
        let prepare = || {
            PreparedPaths::from_record(
                record.clone(),
                root.clone(),
                Uuid::from_u128(5),
                Uuid::from_u128(6),
                "PLATE".into(),
            )
            .unwrap()
        };
        assert!(matches!(
            prepare().corroborate(&tree("OTHER")),
            Err(Reject::InvalidState)
        ));
        let evidence = serde_json::to_value(prepare().corroborate(&frozen).unwrap()).unwrap();
        assert_eq!(evidence["attribution"], "contributing_paths");
        assert_eq!(
            evidence["paths"],
            json!([
                {"reference": "PLATE-1", "segments": [
                    {"sku":"ROOT","revision":"A"}, {"sku":"LEFT","revision":"B"}, {"sku":"PLATE","revision":null}
                ]},
                {"reference": "PLATE-2", "segments": [
                    {"sku":"ROOT","revision":"A"}, {"sku":"RIGHT","revision":"C"}, {"sku":"PLATE","revision":null}
                ]}
            ])
        );
    }
}
