//! The article number (SKU) rule.
//!
//! Master Data issues article numbers; every other service treats a SKU as an opaque
//! reference and only checks it against this rule. Contracts use [`PATTERN`].

/// Longest accepted SKU in bytes (all characters are ASCII).
pub const MAX_LEN: usize = 32;

/// The SKU rule as a JSON Schema / OpenAPI pattern.
pub const PATTERN: &str = "^[A-Z0-9-]{1,32}$";

/// Human-readable form of the rule for error messages.
pub const RULE: &str = "SKU must have 1–32 uppercase ASCII letters, digits or hyphens";

/// Whether `sku` is a well-formed article number: 1–32 of `A–Z`, `0–9` and `-`.
#[must_use]
pub fn is_valid(sku: &str) -> bool {
    (1..=MAX_LEN).contains(&sku.len())
        && sku
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

/// Normalize free text typed by a person (any case, surrounding spaces) to a SKU.
#[must_use]
pub fn normalize(text: &str) -> Option<String> {
    let sku = text.trim().to_ascii_uppercase();
    is_valid(&sku).then_some(sku)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_rule_and_nothing_else() {
        for sku in ["A", "PUMP-100", "0", &"X".repeat(MAX_LEN)] {
            assert!(is_valid(sku), "{sku}");
        }
        for sku in [
            "",
            "pump",
            "PUMP_1",
            "PUMP 1",
            "PÜMP",
            &"X".repeat(MAX_LEN + 1),
        ] {
            assert!(!is_valid(sku), "{sku}");
        }
    }

    #[test]
    fn normalizes_typed_text() {
        assert_eq!(normalize(" pump-100 ").as_deref(), Some("PUMP-100"));
        assert_eq!(normalize("pump 100"), None);
    }
}
