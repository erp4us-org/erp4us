//! Whole-EA balance compatibility for legacy reservation and netting.
//! Unmarked fixture rows predate schemaVersion; explicitly versioned rows
//! cannot fall back to their legacy-shaped fields.

use mongodb::bson::{Bson, Document};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BalanceError {
    UnsupportedVersion,
    InvalidAvailable,
}

pub(crate) fn available(row: &Document) -> Result<i32, BalanceError> {
    if row.contains_key("versionBalances") {
        return Err(BalanceError::UnsupportedVersion);
    }
    aggregate(row)
}

pub(crate) fn aggregate(row: &Document) -> Result<i32, BalanceError> {
    if !matches!(row.get("schemaVersion"), None | Some(Bson::Int32(1))) {
        return Err(BalanceError::UnsupportedVersion);
    }
    row.get_i32("available")
        .ok()
        .filter(|value| *value >= 0)
        .ok_or(BalanceError::InvalidAvailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    #[test]
    fn only_reads_whole_ea_from_known_legacy_shapes() {
        for row in [
            doc! {"available": 8, "expected": 4},
            doc! {"schemaVersion": 1, "available": 8, "onHand": 10},
        ] {
            assert_eq!(available(&row), Ok(8));
        }
        for version in [
            Bson::Int32(2),
            Bson::Int64(1),
            Bson::Null,
            Bson::Array(vec![1.into()]),
        ] {
            assert_eq!(
                available(&doc! {"schemaVersion": version, "available": 8}),
                Err(BalanceError::UnsupportedVersion)
            );
        }
        assert_eq!(
            available(&doc! {"schemaVersion": 1, "available": {"value": "0.05", "unit": "KG"}}),
            Err(BalanceError::InvalidAvailable)
        );
    }
}
