//! Read a forwarded confirmation from the existing inbox. Message content is data,
//! never a goal, a URL, or an instruction to a model.
use super::{
    Answer, Outcome, Owners, Step,
    process::{Language, Run},
};
use crate::workspace::{Grants, owner::Owner};
use axum::http::{HeaderValue, StatusCode};
use erp4us_values::{Quantity, UnitPrice};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::Date;
use uuid::Uuid;

pub(in crate::workspace) struct Review {
    number: String,
    language: Language,
}

fn po(s: &str) -> bool {
    s.strip_prefix("PO-")
        .is_some_and(|n| (8..=19).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

pub(in crate::workspace) fn recognize(question: &str) -> Option<Review> {
    let lower = question.trim_end_matches(['?', '.']).to_lowercase();
    let (number, language) = if let Some(n) = lower.strip_prefix("check supplier confirmation for ")
    {
        (n, Language::English)
    } else {
        (
            lower.strip_prefix("prüfe die auftragsbestätigung für ")?,
            Language::German,
        )
    };
    let number = number.to_ascii_uppercase();
    po(&number).then_some(Review { number, language })
}

#[derive(Deserialize)]
struct Order {
    purchase_order_id: Uuid,
    purchase_order_number: String,
    revision: i32,
    state: String,
    supplier: Supplier,
    expected_date: String,
    lines: Vec<Line>,
}
#[derive(Deserialize)]
struct Supplier {
    code: String,
    name: String,
}
#[derive(Deserialize)]
struct Line {
    line_id: Uuid,
    supplier_article_number: Option<String>,
    quantity: Quantity,
    unit_price: UnitPrice,
}
#[derive(Serialize)]
struct Terms {
    delivery_date: String,
    quantity: Quantity,
    unit_price: UnitPrice,
}
#[derive(Serialize)]
struct Comparison {
    line_id: Uuid,
    supplier_article_number: String,
    ordered: Terms,
    confirmed: Terms,
}

fn date(s: &str) -> Option<String> {
    let mut parts = s.split('-');
    let day = Date::from_calendar_date(
        parts.next()?.parse().ok()?,
        parts.next()?.parse::<u8>().ok()?.try_into().ok()?,
        parts.next()?.parse().ok()?,
    )
    .ok()?;
    (day.to_string() == s).then(|| s.to_owned())
}

// Supplier item | date | count and unit | amount and currency per count and unit.
fn parse_line(text: &str) -> Option<(&str, Terms)> {
    let fields = text.split(['|', ';']).map(str::trim).collect::<Vec<_>>();
    let [item, due, quantity, price] = fields.as_slice() else {
        return None;
    };
    let quantity = quantity.split_whitespace().collect::<Vec<_>>();
    let [count, unit] = quantity.as_slice() else {
        return None;
    };
    let quantity = Quantity::parse(count, unit).ok()?;
    let price = price.split_whitespace().collect::<Vec<_>>();
    let [amount, currency, "per" | "pro" | "/", basis, per_unit] = price.as_slice() else {
        return None;
    };
    let amount = if let Some((_, fraction)) = amount.split_once('.') {
        if fraction.is_empty()
            || fraction.len() > 6
            || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        amount.trim_end_matches('0').trim_end_matches('.')
    } else {
        amount
    };
    let unit_price = UnitPrice::new(
        amount.parse().ok()?,
        currency.parse().ok()?,
        Quantity::parse(basis, per_unit).ok()?,
    )
    .ok()?;
    if item.is_empty()
        || !quantity.value.is_positive()
        || quantity.value.scale() != 0
        || unit_price.amount.is_negative()
        || unit_price.per.unit != quantity.unit
    {
        return None;
    }
    Some((
        item,
        Terms {
            delivery_date: date(due)?,
            quantity,
            unit_price,
        },
    ))
}

fn numbers(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|s| po(s))
}

fn compare(order: &Order, text: &str) -> Option<Vec<Comparison>> {
    if !matches!(order.state.as_str(), "issued" | "partly_received")
        || order.purchase_order_id.is_nil()
        || order.revision < 2
        || order.lines.is_empty()
        || order.lines.len() > 50
        || text.len() >= 16 * 1024
        || numbers(text).any(|s| s != order.purchase_order_number)
    {
        return None;
    }
    let mut supplier = None;
    let mut lines = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_start_matches(['>', ' ']).trim();
        if let Some((key, value)) = line.split_once(':') {
            match key.to_lowercase().as_str() {
                "supplier" | "lieferant" => {
                    if supplier.replace(value.trim()).is_some() {
                        return None;
                    }
                    continue;
                }
                "article" | "artikel" | "line" | "position" => {
                    lines.push(parse_line(value)?);
                    continue;
                }
                _ => {}
            }
        }
        if line.contains(['|', ';']) {
            lines.push(parse_line(line)?);
        }
    }
    let supplier = supplier?;
    if supplier.is_empty()
        || (supplier != order.supplier.code && supplier != order.supplier.name)
        || lines.len() != order.lines.len()
    {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    lines
        .into_iter()
        .map(|(item, confirmed)| {
            let mut matches = order
                .lines
                .iter()
                .filter(|l| l.supplier_article_number.as_deref() == Some(item));
            let line = matches.next()?;
            if matches.next().is_some()
                || line.line_id.is_nil()
                || !seen.insert(line.line_id)
                || line.quantity.unit != confirmed.quantity.unit
                || line.unit_price.currency != confirmed.unit_price.currency
                || line.unit_price.per != confirmed.unit_price.per
            {
                return None;
            }
            Some(Comparison {
                line_id: line.line_id,
                supplier_article_number: item.into(),
                ordered: Terms {
                    delivery_date: date(&order.expected_date)?,
                    quantity: line.quantity.clone(),
                    unit_price: line.unit_price.clone(),
                },
                confirmed,
            })
        })
        .collect()
}

fn describe(t: &Terms) -> String {
    format!(
        "{}, {} {}, {} {} / {} {}",
        t.delivery_date,
        t.quantity.value,
        t.quantity.unit,
        t.unit_price.amount,
        t.unit_price.currency,
        t.unit_price.per.value,
        t.unit_price.per.unit
    )
}

async fn get(
    run: &mut Run<'_>,
    owner: Owner,
    path: String,
    tool: &str,
) -> Result<Value, StatusCode> {
    let result = run.owners.get(owner, &path, run.scope, run.bearer).await?;
    run.steps.push(Step {
        step: run.steps.len() as u8 + 1,
        tool: tool.into(),
        arguments: json!({}),
        evidence: path,
        outcome: if result.is_some() {
            Outcome::Found
        } else {
            Outcome::NoMatch
        },
        data: Value::Null,
        data_truncated: false,
        sources: vec![],
    });
    Ok(result.unwrap_or_default())
}

async fn lookup(
    run: &mut Run<'_>,
    number: &str,
) -> Result<Option<(Order, Vec<Comparison>)>, StatusCode> {
    let inbox = get(
        run,
        Owner::Documents,
        "/v1/documents/mail?direction=inbound&limit=50".into(),
        "read_inbox",
    )
    .await?;
    let mut matches = inbox["items"].as_array().into_iter().flatten().filter(|m| {
        m["direction"] == "inbound"
            && m["state"] == "received"
            && m["subject"]
                .as_str()
                .is_some_and(|s| numbers(s).any(|n| n == number))
    });
    let Some(id) = matches
        .next()
        .and_then(|m| m["id"].as_str())
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|id| !id.is_nil())
    else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Ok(None);
    }
    let mail = get(
        run,
        Owner::Documents,
        format!("/v1/documents/mail/{id}"),
        "read_confirmation",
    )
    .await?;
    let Some(subject) = mail["subject"].as_str() else {
        return Ok(None);
    };
    if mail["id"] != id.to_string()
        || mail["direction"] != "inbound"
        || mail["state"] != "received"
        || !numbers(subject).any(|n| n == number)
        || numbers(subject).any(|n| n != number)
    {
        return Ok(None);
    }
    let list = get(
        run,
        Owner::Procurement,
        format!("/v1/procurement/order-purchase-orders?purchase_order_number={number}&limit=2"),
        "read_purchase_order",
    )
    .await?;
    let Some([item]) = list["items"].as_array().map(Vec::as_slice) else {
        return Ok(None);
    };
    let order: Order = serde_json::from_value(item.clone()).map_err(|_| StatusCode::BAD_GATEWAY)?;
    if order.purchase_order_number != number || !list["next_cursor"].is_null() {
        return Ok(None);
    }
    Ok(mail["text"]
        .as_str()
        .and_then(|text| compare(&order, text))
        .map(|lines| (order, lines)))
}

pub(in crate::workspace) async fn review(
    review: Review,
    owners: &Owners,
    grants: &Grants,
    bearer: &HeaderValue,
) -> Result<Answer, StatusCode> {
    let mut run = Run::new(
        owners,
        &grants.catalog,
        &grants.denied,
        grants.scope,
        bearer,
        review.language,
    );
    let Some((order, lines)) = lookup(&mut run, &review.number).await? else {
        run.say(format!("I could not match one of the last 50 incoming messages to {}. Which confirmation is correct? Please check the subject, supplier and each item’s date, quantity and unit price.",review.number),
        format!("Ich konnte keine eindeutige der letzten 50 E-Mails zuordnen. Welche Bestätigung gehört zu {}? Bitte prüfe Betreff, Lieferant und je Artikel Termin, Menge und Einzelpreis.",review.number));
        return Ok(run.finish());
    };
    run.sentences.push(format!(
        "{} · {}.",
        order.purchase_order_number, order.supplier.name
    ));
    for line in &lines {
        let item = &line.supplier_article_number;
        let (before, after) = (describe(&line.ordered), describe(&line.confirmed));
        run.say(
            format!("{item}: ordered {before}; confirmed {after}."),
            format!("{item}: bestellt {before}; bestätigt {after}."),
        );
        if line.ordered.quantity != line.confirmed.quantity {
            run.say("Quantity differs.".into(), "Die Menge weicht ab.".into());
        }
        if line.ordered.unit_price != line.confirmed.unit_price {
            run.say("Price differs.".into(), "Der Preis weicht ab.".into());
        }
    }
    Ok(run.finish())
}
