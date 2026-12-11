use super::localization::{self, Localizations};
use crate::{
    article_pack_rules::valid_positive_decimal, domain::validate_article_name, units::valid_code,
};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomData,
};
use uuid::Uuid;

const MAX_ATTRIBUTES: usize = 16;
const MAX_ENUM_CHOICES: usize = 16;

// Derived structs also accept positional sequences. The contract only admits
// named fields, including inside the attribute and value arrays.
pub(super) struct Object<T>(pub(super) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with named fields")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

fn object_items<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    Vec::<Object<T>>::deserialize(deserializer)
        .map(|items| items.into_iter().map(|item| item.0).collect())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attribute {
    pub(super) name: String,
    constraint: Constraint,
    // The command accepts localization; Record stores it beside the legacy body.
    #[serde(
        default,
        skip_serializing,
        deserialize_with = "localization::deserialize"
    )]
    pub(super) localizations: Localizations,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Constraint {
    Text {},
    Integer {},
    Boolean {},
    Decimal { unit: String },
    Enum { allowed_values: Vec<String> },
}

impl Attribute {
    pub(super) fn is_boolean(&self) -> bool {
        matches!(self.constraint, Constraint::Boolean {})
    }

    pub(super) fn validate(&self) -> Result<(), &'static str> {
        validate_article_name(&self.name)?;
        self.localizations.validate()?;
        match &self.constraint {
            Constraint::Decimal { unit } if !valid_code(unit) => Err("Invalid unit code"),
            Constraint::Enum { allowed_values }
                if !(1..=MAX_ENUM_CHOICES).contains(&allowed_values.len())
                    || allowed_values
                        .iter()
                        .any(|value| validate_article_name(value).is_err())
                    || allowed_values.iter().collect::<BTreeSet<_>>().len()
                        != allowed_values.len() =>
            {
                Err("Enum requires 1–16 distinct nonblank choices")
            }
            _ => Ok(()),
        }
    }

    pub(super) fn unit(&self) -> Option<&str> {
        match &self.constraint {
            Constraint::Decimal { unit } => Some(unit),
            _ => None,
        }
    }

    pub(super) fn accepts(&self, nominal: &Nominal) -> bool {
        match (&self.constraint, nominal) {
            (Constraint::Text {}, Nominal::Text { value }) => validate_article_name(value).is_ok(),
            (Constraint::Integer {}, Nominal::Integer { .. })
            | (Constraint::Boolean {}, Nominal::Boolean { .. }) => true,
            (
                Constraint::Decimal { unit },
                Nominal::Decimal {
                    value,
                    unit: actual,
                },
            ) => unit == actual && (value == "0" || valid_positive_decimal(value, 6)),
            (Constraint::Enum { allowed_values }, Nominal::Enum { value }) => {
                allowed_values.contains(value)
            }
            _ => false,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Class {
    pub(super) name: String,
    #[serde(deserialize_with = "object_items")]
    attributes: Vec<Slot>,
    #[serde(
        default,
        skip_serializing,
        deserialize_with = "localization::deserialize"
    )]
    pub(super) localizations: Localizations,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    #[serde(with = "uuid::serde::hyphenated")]
    attribute_id: Uuid,
    required: bool,
}

impl Class {
    pub(super) fn attribute_ids(&self) -> impl Iterator<Item = Uuid> {
        self.attributes.iter().map(|slot| slot.attribute_id)
    }

    pub(super) fn validate(&self) -> Result<(), &'static str> {
        validate_article_name(&self.name)?;
        self.localizations.validate()?;
        if !(1..=MAX_ATTRIBUTES).contains(&self.attributes.len()) {
            return Err("Class requires 1–16 attributes");
        }
        let ids: BTreeSet<_> = self.attribute_ids().collect();
        if ids.len() != self.attributes.len() || ids.contains(&Uuid::nil()) {
            return Err("Invalid or duplicate attribute ID in class");
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assignment {
    #[serde(with = "uuid::serde::hyphenated")]
    pub(super) class_id: Uuid,
    pub(super) class_revision: i32,
    #[serde(deserialize_with = "object_items")]
    values: Vec<Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Value {
    #[serde(with = "uuid::serde::hyphenated")]
    attribute_id: Uuid,
    nominal: Nominal,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Nominal {
    Text { value: String },
    Integer { value: i32 },
    Boolean { value: bool },
    Decimal { value: String, unit: String },
    Enum { value: String },
}

impl Assignment {
    pub(super) fn has_boolean(&self) -> bool {
        self.values
            .iter()
            .any(|value| matches!(value.nominal, Nominal::Boolean { .. }))
    }

    pub(super) fn validate_reference(&self) -> Result<(), &'static str> {
        if self.class_id.is_nil() || self.class_revision < 1 || self.values.len() > MAX_ATTRIBUTES {
            return Err("Invalid class reference or too many values");
        }
        Ok(())
    }

    pub(super) fn follows(&self, previous: &Self) -> bool {
        self.class_id == previous.class_id && self.class_revision >= previous.class_revision
    }

    pub(super) fn validate_values(
        &self,
        class: &Class,
        definitions: &BTreeMap<Uuid, Attribute>,
    ) -> Result<(), &'static str> {
        let mut values: BTreeMap<_, _> = self
            .values
            .iter()
            .map(|value| (value.attribute_id, &value.nominal))
            .collect();
        if values.len() != self.values.len() {
            return Err("Duplicate nominal attribute value");
        }
        for slot in &class.attributes {
            match values.remove(&slot.attribute_id) {
                Some(nominal)
                    if definitions
                        .get(&slot.attribute_id)
                        .is_some_and(|definition| definition.accepts(nominal)) => {}
                Some(_) => return Err("Incompatible nominal value, type or unit"),
                None if slot.required => return Err("Required nominal attribute is missing"),
                None => {}
            }
        }
        if !values.is_empty() {
            return Err("Attribute does not belong to this class revision");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{doc, to_document};

    #[test]
    fn booleans_are_exact_nominal_values_in_json_and_bson() {
        let definition = Attribute {
            name: "Galvanized".into(),
            constraint: Constraint::Boolean {},
            localizations: Localizations::default(),
        };
        for value in [false, true] {
            let json = format!(r#"{{"type":"boolean","value":{value}}}"#);
            let nominal = serde_json::from_str::<Nominal>(&json).unwrap();
            assert!(definition.accepts(&nominal));
            assert_eq!(
                to_document(&nominal).unwrap(),
                doc! { "type": "boolean", "value": value }
            );
        }
        assert!(!definition.accepts(&Nominal::Integer { value: 0 }));
        for invalid in [r#""false""#, r#""unknown""#, "0", "1", "null"] {
            let json = format!(r#"{{"type":"boolean","value":{invalid}}}"#);
            assert!(serde_json::from_str::<Nominal>(&json).is_err(), "{json}");
        }
    }

    #[test]
    fn decimal_values_are_exact_canonical_strings_in_the_defined_unit() {
        let attribute = Attribute {
            name: "Mass".into(),
            constraint: Constraint::Decimal { unit: "G".into() },
            localizations: Localizations::default(),
        };
        let accepts = |value: &str, unit: &str| {
            attribute.accepts(&Nominal::Decimal {
                value: value.into(),
                unit: unit.into(),
            })
        };
        for value in ["0", "0.000001", "999999999999999999.999999"] {
            assert!(accepts(value, "G"), "{value}");
            assert!(!accepts(value, "KG"), "{value}");
        }
        for value in ["-0", "00", "1.0", "1e2", "0.0000001", "1000000000000000000"] {
            assert!(!accepts(value, "G"), "{value}");
        }
    }

    #[test]
    fn definitions_reject_positional_unknown_and_duplicate_fields() {
        for payload in [
            r#"["Thread",{"type":"text"}]"#,
            r#"{"name":"Thread","constraint":{"type":"text","unit":"G"}}"#,
            r#"{"name":"Thread","name":"Other","constraint":{"type":"text"}}"#,
        ] {
            assert!(
                serde_json::from_str::<Object<Attribute>>(payload).is_err(),
                "{payload}"
            );
        }
    }
}
