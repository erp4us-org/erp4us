use crate::{InputError, Unit, WholeEa};
use serde::{Deserialize, Serialize};

pub const GROSS_REQUIREMENTS_PATH: &str = "/v1/manufacturing/requirements:preview";

/// Body for the v1 `previewGrossRequirements` POST. The owner resolves the
/// exact SKU and revision under `manufacturing.plan.read`.
#[derive(Serialize)]
pub struct GrossRequirementsDemand<'a> {
    sku: &'a str,
    revision: &'a str,
    pieces: WholeEa,
}

impl<'a> GrossRequirementsDemand<'a> {
    pub fn new(sku: &'a str, revision: &'a str, pieces: WholeEa) -> Result<Self, InputError> {
        if pieces.get() > 1000 {
            return Err(InputError::Quantity);
        }
        Ok(Self {
            sku,
            revision,
            pieces,
        })
    }
}

/// Successful v1 preview body. Quantities are gross planning evidence only.
/// A consumer still checks the echoed demand and its own planning invariants.
#[derive(Debug, Deserialize)]
pub struct GrossRequirements {
    pub sku: String,
    pub revision: String,
    pub pieces: WholeEa,
    pub tree: Vec<GrossNode>,
    pub materials: Vec<GrossMaterial>,
}

#[derive(Debug, Deserialize)]
pub struct GrossNode {
    pub requirement: Option<crate::VersionRequirement>,
    pub sku: String,
    pub name: String,
    pub pieces: WholeEa,
    #[serde(deserialize_with = "Option::deserialize")]
    pub revision: Option<String>,
    pub children: Vec<Self>,
}

#[derive(Debug, Deserialize)]
pub struct GrossMaterial {
    pub requirement: Option<crate::VersionRequirement>,
    pub sku: String,
    pub name: String,
    pub pieces: WholeEa,
    pub unit: Unit,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn preview_preserves_pins_and_whole_ea_from_the_owner_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/manufacturing-bom-revision.json"
        ))
        .unwrap();
        let pieces = serde_json::from_value(json!("3")).unwrap();
        let previews = fixture["previews"].as_array().unwrap();
        assert_eq!(previews.len(), 2);
        for (fixture, (revision, expected)) in previews.iter().zip([("A", 24), ("B", 12)]) {
            let demand = GrossRequirementsDemand::new("FIELD-KIT", revision, pieces).unwrap();
            assert_eq!(serde_json::to_value(demand).unwrap(), fixture["request"]);
            let preview: GrossRequirements =
                serde_json::from_value(fixture["response"].clone()).unwrap();
            assert_eq!(preview.revision, revision);
            assert_eq!(preview.pieces.get(), 3);
            assert_eq!(preview.materials[0].pieces.get(), expected);
            assert_eq!(preview.materials[0].unit, Unit::Each);
            if revision == "A" {
                assert_eq!(preview.tree[0].revision.as_deref(), Some("A"));
                assert_eq!(preview.tree[0].children[0].revision, None);
            }
        }
        assert!(matches!(
            GrossRequirementsDemand::new(
                "FIELD-KIT",
                "A",
                serde_json::from_value(json!("1001")).unwrap()
            ),
            Err(InputError::Quantity)
        ));
        let mut malformed = fixture["previews"][1]["response"].clone();
        malformed["tree"][0]
            .as_object_mut()
            .unwrap()
            .remove("revision");
        assert!(serde_json::from_value::<GrossRequirements>(malformed).is_err());
        let mut malformed = fixture["previews"][1]["response"].clone();
        malformed["pieces"] = json!(3);
        assert!(serde_json::from_value::<GrossRequirements>(malformed).is_err());
    }
}
