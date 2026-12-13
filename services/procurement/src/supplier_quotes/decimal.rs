//! Nonnegative ADR 0009 amounts and quantities. Only the final net is rounded.
use super::{Failure, Policy};
use num_bigint::{BigInt, BigUint};
use num_integer::Integer;
use serde::{Deserialize, Serialize};

const INTEGER_DIGITS: usize = 18;
// Two operands of up to 24 digits and a scale adjustment of up to six.
const MAX_RATIO_DIGITS: usize = 54;

#[derive(Debug)]
pub(super) struct Decimal {
    units: BigUint,
    scale: u8,
}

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

    fn from_ratio(numerator: &BigUint, denominator: &BigUint) -> Self {
        let gcd = numerator.gcd(denominator);
        let numerator = numerator / &gcd;
        let denominator = denominator / gcd;
        Self {
            decimal: terminating_decimal(&numerator, &denominator),
            numerator: numerator.to_string(),
            denominator: denominator.to_string(),
        }
    }

    pub(super) fn round(&self, scale: u8, policy: Policy) -> Result<String, Failure> {
        let parse = |text: &str| {
            if text.len() > MAX_RATIO_DIGITS {
                return Err(Failure::Unavailable);
            }
            text.parse::<BigUint>().map_err(|_| Failure::Unavailable)
        };
        let numerator = parse(&self.numerator)?;
        let denominator = parse(&self.denominator)?;
        if denominator.bits() == 0 || *self != Self::from_ratio(&numerator, &denominator) {
            return Err(Failure::Unavailable);
        }
        round_net(numerator, &denominator, scale, policy).map_err(|_| Failure::Unavailable)
    }
}

impl Decimal {
    #[cfg(test)]
    pub(super) fn least_common_multiple(&self, other: &Self) -> Self {
        let scale = self.scale.max(other.scale);
        let at_scale =
            |decimal: &Self| &decimal.units * power_of_ten(u32::from(scale - decimal.scale));
        Self {
            units: at_scale(self).lcm(&at_scale(other)),
            scale,
        }
    }

    #[cfg(test)]
    pub(super) fn microunits(self) -> Result<u128, Failure> {
        let value = self.at_stock_scale(6)?;
        (&value.units * power_of_ten(u32::from(6 - value.scale)))
            .try_into()
            .map_err(|_| Failure::Invalid)
    }

    #[cfg(test)]
    pub(super) fn at_least(&self, minimum: &Self) -> bool {
        let scale = self.scale.max(minimum.scale);
        let at_scale =
            |decimal: &Self| &decimal.units * power_of_ten(u32::from(scale - decimal.scale));
        at_scale(self) >= at_scale(minimum)
    }

    pub(super) fn parse(text: &str, max_scale: u8) -> Result<Self, Failure> {
        let (whole, fraction) = match text.split_once('.') {
            Some((whole, fraction)) if !fraction.is_empty() && !fraction.ends_with('0') => {
                (whole, fraction)
            }
            Some(_) => return Err(Failure::Invalid),
            None => (text, ""),
        };
        if !(1..=INTEGER_DIGITS).contains(&whole.len())
            || (whole != "0" && whole.starts_with('0'))
            || fraction.len() > usize::from(max_scale)
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return Err(Failure::Invalid);
        }
        let scale = u8::try_from(fraction.len()).map_err(|_| Failure::Invalid)?;
        let units = format!("{whole}{fraction}")
            .parse()
            .map_err(|_| Failure::Invalid)?;
        Ok(Self { units, scale })
    }

    pub(super) fn positive(text: &str, max_scale: u8) -> Result<Self, Failure> {
        let value = Self::parse(text, max_scale)?;
        if value.units.bits() == 0 {
            return Err(Failure::Invalid);
        }
        Ok(value)
    }

    pub(super) fn multiply(&self, other: &Self) -> Self {
        Self {
            units: &self.units * &other.units,
            scale: self.scale + other.scale,
        }
    }

    pub(super) fn is_multiple_of(&self, increment: &Self) -> bool {
        let scale = self.scale.max(increment.scale);
        let at_scale =
            |decimal: &Self| &decimal.units * power_of_ten(u32::from(scale - decimal.scale));
        at_scale(self).is_multiple_of(&at_scale(increment))
    }

    pub(super) fn at_stock_scale(mut self, max_scale: u8) -> Result<Self, Failure> {
        if self.scale > max_scale {
            let divisor = power_of_ten(u32::from(self.scale - max_scale));
            let (units, remainder) = self.units.div_rem(&divisor);
            if remainder.bits() != 0 {
                return Err(Failure::Invalid);
            }
            self.units = units;
            self.scale = max_scale;
        }
        if self.units >= amount_ceiling(self.scale) {
            return Err(Failure::Invalid);
        }
        Ok(self)
    }

    pub(super) fn canonical(&self) -> String {
        canonical(&self.units, usize::from(self.scale))
    }
}

fn power_of_ten(scale: u32) -> BigUint {
    BigUint::from(10u8).pow(scale)
}

fn amount_ceiling(scale: u8) -> BigUint {
    power_of_ten(18 + u32::from(scale))
}

fn fixed(units: &BigUint, scale: usize) -> String {
    let digits = format!("{:0width$}", units, width = scale + 1);
    if scale == 0 {
        return digits;
    }
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    format!("{whole}.{fraction}")
}

fn canonical(units: &BigUint, scale: usize) -> String {
    let text = fixed(units, scale);
    if scale == 0 {
        return text;
    }
    text.trim_end_matches('0').trim_end_matches('.').into()
}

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
    let scale = twos.max(fives);
    let units = numerator * power_of_ten(scale) / denominator;
    Some(canonical(&units, usize::try_from(scale).ok()?))
}

pub(super) fn net(
    quantity: &Decimal,
    amount: &Decimal,
    basis: &Decimal,
    minor_scale: u8,
    policy: Policy,
) -> Result<(ExactNet, String), Failure> {
    // All operands are bounded on entry; intermediate precision may need more
    // than 128 bits even when both the exact and rounded amounts are in range.
    let numerator = &quantity.units * &amount.units * power_of_ten(u32::from(basis.scale));
    let denominator =
        &basis.units * power_of_ten(u32::from(quantity.scale) + u32::from(amount.scale));
    let exact = ExactNet::from_ratio(&numerator, &denominator);
    let rounded = round_net(numerator, &denominator, minor_scale, policy)?;
    Ok((exact, rounded))
}

fn round_net(
    numerator: BigUint,
    denominator: &BigUint,
    minor_scale: u8,
    policy: Policy,
) -> Result<String, Failure> {
    if numerator >= denominator * amount_ceiling(0) {
        return Err(Failure::Invalid);
    }
    let rounded = round_ratio(&numerator.into(), denominator, minor_scale, policy);
    if rounded.magnitude() >= &amount_ceiling(minor_scale) {
        return Err(Failure::Invalid);
    }
    Ok(fixed(rounded.magnitude(), usize::from(minor_scale)))
}

fn round_ratio(numerator: &BigInt, denominator: &BigUint, scale: u8, policy: Policy) -> BigInt {
    let minor_units = numerator.magnitude() * power_of_ten(u32::from(scale));
    let (mut rounded, remainder) = minor_units.div_rem(denominator);
    let twice_remainder = remainder * 2u8;
    if twice_remainder > *denominator
        || (twice_remainder == *denominator && (policy == Policy::HalfUp || rounded.is_odd()))
    {
        rounded += 1u8;
    }
    BigInt::from_biguint(numerator.sign(), rounded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_once_to_even_and_retains_nonterminating_ratios() {
        let parse = |value| Decimal::parse(value, 6).unwrap();
        for (price, basis, rounded, decimal) in [
            ("0.45", "100", "0.11", Some("0.108")),
            ("0.025", "24", "0.02", Some("0.025")),
            ("0.035", "24", "0.04", Some("0.035")),
            ("0", "24", "0.00", Some("0")),
            ("0.1", "72", "0.03", None),
        ] {
            let (exact, result) = net(
                &parse("24"),
                &parse(price),
                &parse(basis),
                2,
                Policy::HalfEven,
            )
            .unwrap();
            assert_eq!(rounded, result);
            assert_eq!(exact.decimal.as_deref(), decimal);
            if decimal.is_none() {
                assert_eq!((&*exact.numerator, &*exact.denominator), ("1", "30"));
            }
        }
    }

    #[test]
    fn rounds_signed_ties_symmetrically_at_the_currency_scale() {
        let denominator = BigUint::from(1000u32);
        for (numerator, even, up) in [
            (1005, 100, 101),
            (-1005, -100, -101),
            (25, 2, 3),
            (-25, -2, -3),
            (-4, 0, 0),
        ] {
            for (policy, expected) in [(Policy::HalfEven, even), (Policy::HalfUp, up)] {
                assert_eq!(
                    round_ratio(&BigInt::from(numerator), &denominator, 2, policy),
                    BigInt::from(expected)
                );
            }
        }
    }

    #[test]
    fn rounds_the_sdk_nonterminating_ratio_without_intermediate_quantization() {
        let (exact, rounded) = net(
            &Decimal::positive("1", 0).unwrap(),
            &Decimal::parse("0.044999", 6).unwrap(),
            &Decimal::positive("3", 0).unwrap(),
            2,
            Policy::HalfUp,
        )
        .unwrap();
        assert_eq!(
            (&*exact.numerator, &*exact.denominator),
            ("44999", "3000000")
        );
        assert_eq!(exact.decimal, None);
        assert_eq!(rounded, "0.01");
    }

    #[test]
    fn preserves_large_valid_operands_and_rejects_exact_and_rounded_overflow() {
        let parse = |value| Decimal::parse(value, 6).unwrap();
        let quantity = parse("999999999999999999.999999");
        let amount = parse("999999999999999999.99");
        assert_eq!(
            net(&quantity, &amount, &quantity, 2, Policy::HalfEven)
                .unwrap()
                .1,
            "999999999999999999.99"
        );
        assert!(net(&quantity, &parse("2"), &parse("1"), 2, Policy::HalfEven).is_err());
        assert!(net(&quantity, &parse("1"), &parse("1"), 2, Policy::HalfEven).is_err());
        assert!(quantity.multiply(&parse("2")).at_stock_scale(6).is_err());
        assert!(parse("1.1").at_stock_scale(0).is_err());
        assert_eq!(
            parse("0.5")
                .multiply(&parse("12"))
                .at_stock_scale(0)
                .unwrap()
                .canonical(),
            "6"
        );
    }

    #[test]
    fn rejects_noncanonical_values_and_nonpositive_quantities() {
        for text in [
            "",
            "-1",
            "-0",
            "01",
            ".1",
            "1.",
            "1.20",
            "1e2",
            "1\n",
            "1000000000000000000",
            "0.0000001",
            "1,5",
        ] {
            assert!(Decimal::parse(text, 6).is_err(), "{text}");
        }
        assert!(Decimal::positive("0", 6).is_err());
        assert!(Decimal::positive("0.5", 0).is_err());
        assert!(Decimal::positive("0.000001", 6).is_ok());
    }
}
