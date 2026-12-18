//! Amounts as the answer's language writes them: German `5.380,00 €`, English
//! `EUR 5,380.00`. One formatter for every answer sentence, so a German answer never shows
//! `5380.00 EUR`. The exact decimal is kept; only grouping and separators change.
use super::process::Language;
use erp4us_values::Money;
use serde_json::Value;

/// `amount` is a plain decimal such as `5380.00` or `-12.5`; anything else is shown as given.
pub(super) fn money(amount: &str, currency: &str, language: Language) -> String {
    let Some(number) = grouped(amount, language) else {
        return format!("{amount} {currency}").trim_end().to_owned();
    };
    match (language, currency) {
        (_, "") => number,
        (Language::German, "EUR") => format!("{number} €"),
        (Language::German, _) => format!("{number} {currency}"),
        (Language::English, _) => format!("{currency} {number}"),
    }
}

pub(super) fn of(money_value: &Money, language: Language) -> String {
    money(
        &money_value.amount(),
        money_value.currency().as_str(),
        language,
    )
}

/// A `{amount, currency}` value from an owner's API; `?` when it has no amount.
pub(super) fn of_value(value: &Value, language: Language) -> String {
    money(
        value["amount"].as_str().unwrap_or("?"),
        value["currency"].as_str().unwrap_or_default(),
        language,
    )
}

fn grouped(amount: &str, language: Language) -> Option<String> {
    let (sign, digits) = match amount.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", amount),
    };
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (digits, None),
    };
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !numeric(whole) || fraction.is_some_and(|fraction| !numeric(fraction)) {
        return None;
    }
    let (thousands, decimal) = match language {
        Language::German => ('.', ','),
        Language::English => (',', '.'),
    };
    let mut text = String::from(sign);
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            text.push(thousands);
        }
        text.push(digit);
    }
    if let Some(fraction) = fraction {
        text.push(decimal);
        text.push_str(fraction);
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn german_and_english_amounts() {
        use Language::{English, German};
        assert_eq!(money("5380.00", "EUR", German), "5.380,00 €");
        assert_eq!(money("5380.00", "EUR", English), "EUR 5,380.00");
        assert_eq!(money("1234567.5", "USD", German), "1.234.567,5 USD");
        assert_eq!(money("-999.99", "EUR", English), "EUR -999.99");
        assert_eq!(money("100", "", German), "100");
        assert_eq!(money("?", "EUR", German), "? EUR");
        assert_eq!(money("0.000120", "EUR", German), "0,000120 €");
        let total = Money::parse("2400.00", "EUR").unwrap();
        assert_eq!(of(&total, German), "2.400,00 €");
    }
}
