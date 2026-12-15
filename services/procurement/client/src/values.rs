use crate::{ReadError, id};
use serde::{Deserialize, Deserializer, Serialize, de};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
pub struct PurchaseLineKey {
    #[serde(deserialize_with = "id")]
    pub purchase_order_id: Uuid,
    #[serde(deserialize_with = "id")]
    pub purchase_line_id: Uuid,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum Unit {
    #[serde(rename = "EA")]
    Each,
}

/// Procurement v1 positive whole EA, encoded as a canonical decimal string.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pieces(u32);

impl Pieces {
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl std::str::FromStr for Pieces {
    type Err = ReadError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse_pieces(text)
            .filter(|pieces| *pieces > 0)
            .map(Self)
            .ok_or(ReadError::InvalidInput)
    }
}

impl Serialize for Pieces {
    fn serialize<S: serde::Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        output.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Pieces {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let text = String::deserialize(input)?;
        text.parse()
            .map_err(|_| de::Error::custom("expected 1 to 1000000 whole pieces"))
    }
}

pub(crate) fn parse_pieces(text: &str) -> Option<u32> {
    if (text.len() > 1 && text.starts_with('0')) || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|pieces| *pieces <= 1_000_000)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum Currency {
    #[serde(rename = "EUR")]
    Eur,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssuedState {
    Issued,
}

/// An immutable display reference; use UUIDs for addressing orders and lines.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String")]
pub struct PurchaseOrderNumber(String);

impl PurchaseOrderNumber {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PurchaseOrderNumber {
    type Error = ReadError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.strip_prefix("PO-").is_some_and(|digits| {
            (8..=19).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
        }) {
            Ok(Self(value))
        } else {
            Err(ReadError::InvalidInput)
        }
    }
}

impl std::str::FromStr for PurchaseOrderNumber {
    type Err = ReadError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.to_owned().try_into()
    }
}

/// Exact EUR in the owner's canonical two-place decimal format.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct EurAmount(String);

impl EurAmount {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for EurAmount {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        amount(input, 15)
    }
}

pub(crate) fn unit_price<'de, D: Deserializer<'de>>(input: D) -> Result<EurAmount, D::Error> {
    amount(input, 7)
}

fn amount<'de, D: Deserializer<'de>>(input: D, max_whole: usize) -> Result<EurAmount, D::Error> {
    let text = String::deserialize(input)?;
    if !text.split_once('.').is_some_and(|(whole, fraction)| {
        (1..=max_whole).contains(&whole.len())
            && (whole.len() == 1 || !whole.starts_with('0'))
            && whole.bytes().all(|b| b.is_ascii_digit())
            && fraction.len() == 2
            && fraction.bytes().all(|b| b.is_ascii_digit())
    }) {
        return Err(de::Error::custom("expected a canonical EUR amount"));
    }
    Ok(EurAmount(text))
}

pub(crate) fn timestamp<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let value = String::deserialize(input)?;
    if !valid_timestamp(&value) {
        return Err(de::Error::custom("expected an RFC 3339 timestamp"));
    }
    Ok(value)
}

pub(crate) fn valid_timestamp(value: &str) -> bool {
    OffsetDateTime::parse(value, &Rfc3339).is_ok()
}
