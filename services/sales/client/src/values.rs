use crate::ValidationError;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A business number allocated by Sales in one tenant and organization.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct OrderNumber(String);

/// An issued quotation number allocated independently of the order sequence.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct QuotationNumber(String);

/// Exact EUR amount with two fractional digits, in Sales v1 wire form.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Money(String);

/// Whole-piece quantity in Sales v1 wire form.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Pieces(String);

impl OrderNumber {
    fn valid(value: &str) -> bool {
        business_number(value, "SO-")
    }
}

impl QuotationNumber {
    fn valid(value: &str) -> bool {
        business_number(value, "SQ-")
    }
}

fn business_number(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|digits| {
        (8..=19).contains(&digits.len())
            && digits.bytes().all(|byte| byte.is_ascii_digit())
            && digits != "00000000"
            && (digits.len() == 8 || !digits.starts_with('0'))
    })
}

impl Money {
    fn valid(value: &str) -> bool {
        valid_money(value, 10)
    }
}

pub(crate) fn valid_money(value: &str, max_whole_digits: usize) -> bool {
    value.split_once('.').is_some_and(|(whole, fraction)| {
        (1..=max_whole_digits).contains(&whole.len())
            && (whole.len() == 1 || !whole.starts_with('0'))
            && whole.bytes().all(|byte| byte.is_ascii_digit())
            && fraction.len() == 2
            && fraction.bytes().all(|byte| byte.is_ascii_digit())
    })
}

impl Pieces {
    fn valid(value: &str) -> bool {
        value == "1000"
            || ((1..=3).contains(&value.len())
                && !value.starts_with('0')
                && value.bytes().all(|byte| byte.is_ascii_digit()))
    }
}

macro_rules! wire_string {
    ($name:ident) => {
        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ValidationError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                if Self::valid(&value) {
                    Ok(Self(value))
                } else {
                    Err(ValidationError::$name)
                }
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl FromStr for $name {
            type Err = ValidationError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::try_from(value.to_owned())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

wire_string!(OrderNumber);
wire_string!(QuotationNumber);
wire_string!(Money);
wire_string!(Pieces);
