//! Test-only decision proof. The runtime adapter must still select one verified
//! plan, exclude already posted runs and load eligible holds in one scoped
//! Inventory snapshot. Derive input ownership from the original make rows.

use super::{Item, MAX_DEPTH, MAX_NODES, MAX_PIECES, Node};
use mongodb::bson::{Bson, Document};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unavailable {
    MakeRowNotFound,
    Ineligible,
    InvalidEvidence,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Requirements {
    pub(crate) output_pieces: i32,
    pub(crate) inputs: BTreeMap<Item, i32>,
    pub(crate) destination: Destination,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Destination {
    SalesLine,
    ParentRun { item: Item, required: i32 },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InputEvidence {
    pub(crate) required: i32,
    pub(crate) held: i32,
    pub(crate) missing: i32,
}

/// Read only the previously committed normalized tree. No current catalog,
/// browser-provided structure, or inference from aggregated plan rows.
pub(crate) fn decode_frozen(raw: &[Bson]) -> Result<Vec<Node>, Unavailable> {
    fn read(raw: &[Bson], depth: usize, seen: &mut usize) -> Result<Vec<Node>, Unavailable> {
        let bad = Unavailable::InvalidEvidence;
        if depth > MAX_DEPTH || raw.is_empty() || raw.len() > MAX_NODES.saturating_sub(*seen) {
            return Err(bad);
        }
        *seen += raw.len();
        raw.iter()
            .map(|entry| {
                let row = entry.as_document().ok_or(Unavailable::InvalidEvidence)?;
                let key = row
                    .get_document("item")
                    .map_err(|_| Unavailable::InvalidEvidence)?;
                let item = read_item(key)?;
                let per_parent = row
                    .get_i32("per_parent")
                    .ok()
                    .filter(|r| (1..=MAX_PIECES).contains(r))
                    .ok_or(Unavailable::InvalidEvidence)?;
                let children = row
                    .get_array("children")
                    .map_err(|_| Unavailable::InvalidEvidence)?;
                let children = if item.revision.is_some() {
                    read(children, depth + 1, seen)?
                } else if children.is_empty() {
                    Vec::new()
                } else {
                    return Err(Unavailable::InvalidEvidence);
                };
                Ok(Node {
                    item,
                    per_parent,
                    children,
                })
            })
            .collect()
    }
    read(raw, 1, &mut 0)
}

fn read_item(key: &Document) -> Result<Item, Unavailable> {
    let sku = key
        .get_str("sku")
        .map_err(|_| Unavailable::InvalidEvidence)?;
    let revision = match key.get("revision") {
        Some(Bson::Null) => None,
        Some(Bson::String(value)) => Some(value.clone()),
        _ => return Err(Unavailable::InvalidEvidence),
    };
    let item = Item {
        sku: sku.into(),
        revision,
    };
    if !item.valid() {
        return Err(Unavailable::InvalidEvidence);
    }
    Ok(item)
}

pub(crate) fn select(
    root: &Item,
    frozen: &[Node],
    original_make: &BTreeMap<Item, i32>,
    output: &Item,
) -> Result<Requirements, Unavailable> {
    if !original_make.contains_key(root) {
        return Err(Unavailable::InvalidEvidence);
    }
    let pieces = *original_make
        .get(output)
        .ok_or(Unavailable::MakeRowNotFound)?;

    fn index<'a>(
        tree: &'a [Node],
        result: &mut BTreeMap<&'a Item, &'a [Node]>,
    ) -> Result<(), Unavailable> {
        for node in tree.iter().filter(|node| node.item.revision.is_some()) {
            if result.insert(&node.item, &node.children).is_some() {
                return Err(Unavailable::Ineligible);
            }
            index(&node.children, result)?;
        }
        Ok(())
    }

    let mut recipes = BTreeMap::from([(root, frozen)]);
    index(frozen, &mut recipes)?;
    let mut assigned = BTreeMap::new();
    for (assembly, quantity) in original_make {
        let inputs = recipes.get(assembly).ok_or(Unavailable::InvalidEvidence)?;
        if !(1..=MAX_PIECES).contains(quantity) || inputs.is_empty() {
            return Err(Unavailable::InvalidEvidence);
        }
        if inputs.len() > 32 {
            return Err(Unavailable::Ineligible);
        }
        for node in *inputs {
            // This slice does not split a shared plan hold between two runs.
            let (owner, required) = assigned.entry(&node.item).or_insert((assembly, 0_i32));
            if *owner != assembly {
                return Err(Unavailable::Ineligible);
            }
            if &node.item == root || &node.item == assembly {
                return Err(Unavailable::InvalidEvidence);
            }
            let need = node
                .per_parent
                .checked_mul(*quantity)
                .filter(|value| *value > 0)
                .ok_or(Unavailable::InvalidEvidence)?;
            *required = required
                .checked_add(need)
                .filter(|value| *value <= MAX_PIECES)
                .ok_or(Unavailable::InvalidEvidence)?;
        }
    }
    let destination = if output == root {
        Destination::SalesLine
    } else {
        let (parent, required) = assigned.get(output).ok_or(Unavailable::InvalidEvidence)?;
        if *required < pieces {
            return Err(Unavailable::InvalidEvidence);
        }
        Destination::ParentRun {
            item: (*parent).clone(),
            required: *required,
        }
    };
    Ok(Requirements {
        output_pieces: pieces,
        inputs: assigned
            .into_iter()
            .filter(|(_, (owner, _))| *owner == output)
            .map(|(item, (_, required))| (item.clone(), required))
            .collect(),
        destination,
    })
}

impl Requirements {
    pub(crate) fn observe(
        &self,
        eligible_holds: &BTreeMap<Item, i32>,
    ) -> Result<BTreeMap<Item, InputEvidence>, Unavailable> {
        if eligible_holds.len() != self.inputs.len() {
            return Err(Unavailable::InvalidEvidence);
        }
        self.inputs
            .iter()
            .map(|(item, &required)| {
                let held = eligible_holds
                    .get(item)
                    .copied()
                    .filter(|value| (0..=required).contains(value))
                    .ok_or(Unavailable::InvalidEvidence)?;
                Ok((
                    item.clone(),
                    InputEvidence {
                        required,
                        held,
                        missing: required - held,
                    },
                ))
            })
            .collect()
    }
}

#[cfg(test)]
fn item(sku: &str, revision: Option<&str>) -> Item {
    Item {
        sku: sku.into(),
        revision: revision.map(Into::into),
    }
}

#[cfg(test)]
fn edge(item: Item, per_parent: i32, children: Vec<Node>) -> Node {
    Node {
        item,
        per_parent,
        children,
    }
}

#[test]
fn uses_each_pinned_run_direct_inputs_and_distinguishes_zero_from_unknown() {
    let root = item("NM-1000", Some("A"));
    let frame = item("NM-1100", Some("A"));
    let plate = item("NM-ENDPLATE", None);
    let pending = BTreeMap::from([(root.clone(), 10), (frame.clone(), 10)]);
    let frozen = vec![edge(frame.clone(), 1, vec![edge(plate.clone(), 2, vec![])])];
    let requirements = select(&root, &frozen, &pending, &frame).unwrap();
    assert_eq!(
        requirements.destination,
        Destination::ParentRun {
            item: root.clone(),
            required: 10
        }
    );
    assert_eq!(requirements.output_pieces, 10);
    let evidence = requirements
        .observe(&BTreeMap::from([(plate.clone(), 14)]))
        .unwrap();
    assert_eq!(
        evidence[&plate],
        InputEvidence {
            required: 20,
            held: 14,
            missing: 6,
        }
    );
    assert_eq!(
        requirements.observe(&BTreeMap::new()),
        Err(Unavailable::InvalidEvidence)
    );
    let final_run = select(&root, &frozen, &pending, &root).unwrap();
    assert_eq!(final_run.destination, Destination::SalesLine);
    assert_eq!(final_run.inputs, BTreeMap::from([(frame.clone(), 10)]));
    for (held, missing) in [(0, 10), (10, 0)] {
        assert_eq!(
            final_run
                .observe(&BTreeMap::from([(frame.clone(), held)]))
                .unwrap()[&frame]
                .missing,
            missing
        );
    }
    assert_eq!(
        final_run.observe(&BTreeMap::from([(frame, 11)])),
        Err(Unavailable::InvalidEvidence)
    );
}

#[test]
fn refuses_unallocated_shared_demand_and_absent_or_inconsistent_make_rows() {
    let root = item("NM-1000", Some("A"));
    let frame = item("NM-1100", Some("A"));
    let screw = item("NM-SCREW", None);
    let tree = vec![
        edge(screw.clone(), 1, vec![]),
        edge(frame.clone(), 1, vec![edge(screw, 2, vec![])]),
    ];
    let pending = BTreeMap::from([(root.clone(), 10), (frame.clone(), 10)]);
    assert_eq!(
        select(&root, &tree, &pending, &frame),
        Err(Unavailable::Ineligible)
    );
    let only_root = BTreeMap::from([(root.clone(), 10)]);
    assert_eq!(
        select(&root, &tree, &only_root, &frame),
        Err(Unavailable::MakeRowNotFound)
    );
    let invalid = BTreeMap::from([(root.clone(), 10), (frame, 0)]);
    assert_eq!(
        select(&root, &tree, &invalid, &root),
        Err(Unavailable::InvalidEvidence)
    );
}

#[test]
fn refuses_a_child_make_without_parent_demand_or_more_than_parent_needs() {
    let root = item("NM-1000", Some("A"));
    let frame = item("NM-1100", Some("A"));
    let drive = item("NM-1200", Some("A"));
    let tree = vec![edge(
        frame.clone(),
        1,
        vec![edge(
            drive.clone(),
            1,
            vec![edge(item("NM-MOTOR", None), 1, vec![])],
        )],
    )];
    let parent_stocked = BTreeMap::from([(root.clone(), 10), (drive.clone(), 10)]);
    assert_eq!(
        select(&root, &tree, &parent_stocked, &drive),
        Err(Unavailable::InvalidEvidence)
    );
    let too_many_frames = BTreeMap::from([(root.clone(), 10), (frame.clone(), 11)]);
    assert_eq!(
        select(&root, &tree, &too_many_frames, &frame),
        Err(Unavailable::InvalidEvidence)
    );
}
