//! Decode the normalized Manufacturing tree committed with an Inventory plan.

use super::{BTreeSet, Item, MAX_DEPTH, MAX_NODES, MAX_PIECES, NetError, Node};
use mongodb::bson::{Bson, Document};

pub(crate) fn decode(raw: &[Bson], root: &Item) -> Result<Vec<Node>, NetError> {
    fn read(
        raw: &[Bson],
        path: &mut BTreeSet<Item>,
        seen: &mut usize,
    ) -> Result<Vec<Node>, NetError> {
        let invalid = NetError::InvalidStructure;
        if path.len() > MAX_DEPTH || raw.is_empty() || raw.len() > MAX_NODES.saturating_sub(*seen) {
            return Err(invalid);
        }
        *seen += raw.len();
        raw.iter()
            .map(|entry| {
                let invalid = NetError::InvalidStructure;
                let row = entry.as_document().ok_or(invalid)?;
                let item = read_item(
                    row.get_document("item")
                        .map_err(|_| NetError::InvalidStructure)?,
                )?;
                let per_parent = row
                    .get_i32("per_parent")
                    .ok()
                    .filter(|ratio| (1..=MAX_PIECES).contains(ratio))
                    .ok_or(NetError::InvalidStructure)?;
                let children = row
                    .get_array("children")
                    .map_err(|_| NetError::InvalidStructure)?;
                let children = if item.revision.is_some() {
                    if !path.insert(item.clone()) {
                        return Err(NetError::InvalidStructure);
                    }
                    let nested = read(children, path, seen)?;
                    path.remove(&item);
                    nested
                } else if children.is_empty() {
                    Vec::new()
                } else {
                    return Err(NetError::InvalidStructure);
                };
                Ok(Node {
                    item,
                    per_parent,
                    children,
                })
            })
            .collect()
    }
    read(raw, &mut BTreeSet::from([root.clone()]), &mut 0)
}

fn read_item(key: &Document) -> Result<Item, NetError> {
    let revision = match key.get("revision") {
        Some(Bson::Null) => None,
        Some(Bson::String(value)) => Some(value.clone()),
        _ => return Err(NetError::InvalidStructure),
    };
    let item = Item {
        sku: key
            .get_str("sku")
            .map_err(|_| NetError::InvalidStructure)?
            .into(),
        revision,
    };
    item.valid()
        .then_some(item)
        .ok_or(NetError::InvalidStructure)
}
