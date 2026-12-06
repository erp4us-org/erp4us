use mongodb::bson::DateTime;
use serde::{Deserialize, Deserializer, Serialize, de};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(super) struct DeliveryDate(String);

impl DeliveryDate {
    pub(super) fn parse(value: &str) -> Option<Self> {
        let (year, remainder) = value.split_once('-')?;
        let (month, day) = remainder.split_once('-')?;
        if year == "0000"
            || [(year, 4), (month, 2), (day, 2)]
                .iter()
                .any(|(part, width)| {
                    part.len() != *width || !part.bytes().all(|b| b.is_ascii_digit())
                })
        {
            return None;
        }
        // Validate the calendar with the existing parser; retain only the date.
        DateTime::parse_rfc3339_str(format!("{value}T00:00:00Z"))
            .ok()
            .map(|_| Self(value.to_owned()))
    }

    pub(super) fn into_string(self) -> String {
        self.0
    }
}

impl<'de> Deserialize<'de> for DeliveryDate {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(input)?)
            .ok_or_else(|| de::Error::custom("expected a YYYY-MM-DD calendar date"))
    }
}
