//! Stored evidence of the exact, unrounded line net (ADR 0009).
use erp4us_values::ExactRatio;
use num_bigint::BigUint;
use num_integer::Integer;
use serde::{Deserialize, Serialize};

/// `numerator / denominator` of `quantity × price / basis`, reduced, plus its decimal
/// expansion when it terminates.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct ExactNet {
    numerator: String,
    denominator: String,
    decimal: Option<String>,
}

impl ExactNet {
    #[cfg(test)]
    pub(super) fn ratio(&self) -> (&str, &str) {
        (&self.numerator, &self.denominator)
    }

    /// Supplier nets are nonnegative; a negative ratio is not evidence.
    pub(super) fn from_ratio(ratio: &ExactRatio) -> Option<Self> {
        let text = ratio.to_string();
        let (numerator, denominator) = text.split_once('/').unwrap_or((&text, "1"));
        let numerator: BigUint = numerator.parse().ok()?;
        let denominator: BigUint = denominator.parse().ok()?;
        Some(Self {
            decimal: terminating_decimal(&numerator, &denominator),
            numerator: numerator.to_string(),
            denominator: denominator.to_string(),
        })
    }
}

/// The canonical decimal text of a reduced fraction whose denominator is `2^a·5^b`.
fn terminating_decimal(numerator: &BigUint, denominator: &BigUint) -> Option<String> {
    let twos = u32::try_from(denominator.trailing_zeros()?).ok()?;
    let mut remaining = denominator >> twos;
    let mut fives = 0;
    let five = BigUint::from(5u8);
    while remaining.is_multiple_of(&five) {
        remaining /= &five;
        fives += 1;
    }
    if remaining != BigUint::from(1u8) {
        return None;
    }
    let scale = usize::try_from(twos.max(fives)).ok()?;
    let units = numerator * BigUint::from(10u8).pow(twos.max(fives)) / denominator;
    let digits = format!("{units:0>width$}", width = scale + 1);
    if scale == 0 {
        return Some(digits);
    }
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    Some(
        format!("{whole}.{fraction}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use erp4us_values::{Quantity, UnitPrice, line_ratio};

    fn net(quantity: &str, amount: &str, basis: &str) -> ExactNet {
        let price = UnitPrice::new(
            amount.parse().unwrap(),
            erp4us_values::Currency::EUR,
            Quantity::parse(basis, "EA").unwrap(),
        )
        .unwrap();
        ExactNet::from_ratio(
            &line_ratio(&Quantity::parse(quantity, "EA").unwrap(), &price).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn keeps_reduced_ratios_and_terminating_decimals() {
        for (price, basis, decimal) in [
            ("0.45", "100", Some("0.108")),
            ("0.025", "24", Some("0.025")),
            ("0", "24", Some("0")),
            ("0.1", "72", None),
        ] {
            assert_eq!(net("24", price, basis).decimal.as_deref(), decimal);
        }
        assert_eq!(net("24", "0.1", "72").ratio(), ("1", "30"));
        assert_eq!(net("1", "0.044999", "3").ratio(), ("44999", "3000000"));
        assert_eq!(net("3", "2", "1").ratio(), ("6", "1"));
    }
}
