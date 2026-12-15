//! When goods can be delivered (#685): "When can we deliver 2x NM-1000?", "When can we
//! deliver quotation 12?" and "When can we deliver order 42?". Procurement proposes the date
//! from stock, open purchase orders and lead times; the answer names every source. For an
//! order the assistant also prepares setting the order's existing delivery date to that day,
//! which a person confirms. Asking reserves and orders nothing.
use super::{
    actions::{Kind, Prepared, Shape, order_entry, quotation_number},
    process::{Article, Language, Run, chosen, part, quantity, text},
    tools::{Outcome, Tool},
};
use crate::workspace::intent;
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

const MAX_QUANTITY: u32 = 1000;

/// Questions about pieces of an article or a quotation: the prefix, the suffix and the language.
const QUESTION: &[Shape] = &[
    ("when can we deliver ", "", Language::English),
    ("when could we deliver ", "", Language::English),
    ("by when can we deliver ", "", Language::English),
    ("when can we ship ", "", Language::English),
    ("what delivery date can we give for ", "", Language::English),
    (
        "what delivery date can we promise for ",
        "",
        Language::English,
    ),
    ("bis wann können wir ", " liefern", Language::German),
    ("wann können wir ", " liefern", Language::German),
    ("wann könnten wir ", " liefern", Language::German),
    (
        "welchen liefertermin können wir für ",
        " nennen",
        Language::German,
    ),
];

/// The same question about a Sales order, which prepares setting its delivery date.
pub(super) const ORDER: &[Shape] = &[
    ("when can we deliver order ", "", Language::English),
    ("when could we deliver order ", "", Language::English),
    ("by when can we deliver order ", "", Language::English),
    ("when can we ship order ", "", Language::English),
    ("propose a delivery date for order ", "", Language::English),
    ("suggest a delivery date for order ", "", Language::English),
    ("bis wann können wir auftrag ", " liefern", Language::German),
    ("wann können wir auftrag ", " liefern", Language::German),
    ("wann könnten wir auftrag ", " liefern", Language::German),
    (
        "schlage einen liefertermin für auftrag ",
        " vor",
        Language::German,
    ),
    (
        "liefertermin für auftrag ",
        " vorschlagen",
        Language::German,
    ),
];

pub(super) enum Asked<'a> {
    /// A count and the article as the person wrote it.
    Article(u32, &'a str),
    Quotation(String),
}

/// `2x NM-1000`, `2 × "Motor 24V"`, `2 pieces of NM-1000`, or `quotation 12`. A question about
/// an order is left to the command recognizer.
pub(super) fn question<'a>(original: &'a str, lower: &str) -> Option<(Asked<'a>, Language)> {
    if lower.len() != original.len() {
        return None;
    }
    let (start, end, language) = QUESTION.iter().find_map(|(prefix, suffix, language)| {
        let rest = lower.strip_prefix(prefix)?.strip_suffix(suffix)?;
        (!rest.trim().is_empty()).then(|| (prefix.len(), lower.len() - suffix.len(), *language))
    })?;
    let rest = original.get(start..end)?.trim();
    let lower_rest = rest.to_lowercase();
    for order in ["order ", "sales order ", "auftrag ", "kundenauftrag "] {
        if lower_rest.starts_with(order) {
            return None;
        }
    }
    for quotation in ["quotation ", "quote ", "angebot "] {
        if let Some(number) = lower_rest.strip_prefix(quotation) {
            let number = number.trim();
            let number = number.strip_prefix("nr. ").unwrap_or(number);
            return Some((Asked::Quotation(quotation_number(number)?), language));
        }
    }
    let (count, mut item) = rest.split_once(char::is_whitespace)?;
    let count = count.strip_suffix(['x', 'X', '×']).unwrap_or(count);
    let quantity: u32 = count.parse().ok()?;
    if !(1..=MAX_QUANTITY).contains(&quantity) || quantity.to_string() != count {
        return None;
    }
    for filler in [
        "x ",
        "× ",
        "pcs ",
        "pieces of ",
        "pieces ",
        "piece ",
        "ea ",
        "stück ",
        "stk ",
    ] {
        let lower_item = item.to_lowercase();
        if lower_item.starts_with(filler) && lower_item.len() == item.len() {
            item = item[filler.len()..].trim_start();
        }
    }
    (!item.is_empty()).then_some((Asked::Article(quantity, item), language))
}

/// The goods lines a date needs, from Sales lines: services (in hours) need no material.
fn goods(lines: &Value) -> Vec<Value> {
    lines
        .as_array()
        .into_iter()
        .flatten()
        .filter(|line| line["quantity"]["unit"] == "EA")
        .filter_map(|line| {
            Some(json!({
                "sku": text(&line["sku"])?,
                "product_revision": line["product_revision"].as_str(),
                "quantity": line["quantity"],
            }))
        })
        .collect()
}

/// Asks Procurement; `None` after explaining why there is no answer.
async fn dates(run: &mut Run<'_>, lines: Vec<Value>) -> Result<Option<Value>, StatusCode> {
    let (outcome, proposal) = run
        .read(Tool::DeliveryDate, json!({"lines": lines}))
        .await?;
    match outcome {
        Outcome::Found => Ok(Some(proposal)),
        Outcome::Forbidden => {
            run.refused("Procurement");
            Ok(None)
        }
        _ => {
            run.say(
                "Procurement could not date these lines.".to_owned(),
                "Der Einkauf konnte diese Positionen nicht terminieren.".to_owned(),
            );
            Ok(None)
        }
    }
}

/// One source of a line, as `1 EA from stock` or `2 EA on PO-00000007 (confirmed 2027-01-05)`.
fn source(row: &Value) -> Option<(String, String)> {
    let amount = quantity(&row["quantity"])?;
    let date = text(&row["date"])?;
    Some(match text(&row["source"])? {
        "reserved" => (format!("{amount} reserved"), format!("{amount} reserviert")),
        "stock" => (
            format!("{amount} from stock"),
            format!("{amount} aus dem Lager"),
        ),
        "purchase_order" => {
            let number = text(&row["purchase_order_number"]).unwrap_or("an issued purchase order");
            let (english, german) = if row["date_basis"] == "confirmed" {
                ("confirmed", "bestätigt")
            } else {
                ("expected", "erwartet")
            };
            (
                format!("{amount} on {number} ({english} {date})"),
                format!("{amount} aus {number} ({german} {date})"),
            )
        }
        "new_purchase" => {
            let supplier = text(&row["supplier"]["name"]).unwrap_or("?");
            let days = row["lead_time_days"].as_u64()?;
            (
                format!("{amount} bought new from {supplier} ({days} days lead time, {date})"),
                format!("{amount} neu bestellt bei {supplier} ({days} Tage Lieferzeit, {date})"),
            )
        }
        _ => return None,
    })
}

fn reason(code: Option<&str>) -> (&'static str, &'static str) {
    match code {
        Some("no_lead_time") => (
            "the article has no preferred supplier with a lead time",
            "der Artikel hat keinen Vorzugslieferanten mit Lieferzeit",
        ),
        Some("supplier_unavailable") => (
            "its preferred supplier is no longer a supplier",
            "sein Vorzugslieferant ist kein Lieferant mehr",
        ),
        Some("unknown_article") => ("there is no such article", "es gibt keinen solchen Artikel"),
        _ => ("it cannot be known yet", "das ist noch nicht bekannt"),
    }
}

/// The date and its sources, line by line. Returns the proposed date, if there is one.
fn say_dates(run: &mut Run<'_>, proposal: &Value) -> Option<String> {
    let mut english = Vec::new();
    let mut german = Vec::new();
    for line in proposal["lines"].as_array().into_iter().flatten() {
        let amount = quantity(&line["quantity"]).map_or_else(String::new, |q| format!("{q} "));
        let name = match text(&line["name"]) {
            Some(name) => format!("{amount}{} {name}", part(line)),
            None => format!("{amount}{}", part(line)),
        };
        match text(&line["delivery_date"]) {
            Some(date) => {
                let (en, de): (Vec<_>, Vec<_>) = line["sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(source)
                    .unzip();
                english.push(format!("{name}: {date} ({})", en.join(", ")));
                german.push(format!("{name}: {date} ({})", de.join(", ")));
            }
            None => {
                let (en, de) = reason(text(&line["unknown"]));
                english.push(format!("{name}: no date, {en}"));
                german.push(format!("{name}: kein Termin, {de}"));
            }
        }
    }
    if !english.is_empty() {
        run.say(
            format!("{}.", english.join("; ")),
            format!("{}.", german.join("; ")),
        );
    }
    let date = text(&proposal["delivery_date"]).map(str::to_owned);
    match &date {
        Some(date) => run.say(
            format!("Earliest delivery date: {date}. Asking reserved and ordered nothing."),
            format!(
                "Frühester Liefertermin: {date}. Die Frage hat nichts reserviert oder bestellt."
            ),
        ),
        None => run.say(
            "No delivery date can be given until every line has one; it is not guessed."
                .to_owned(),
            "Ein Liefertermin lässt sich erst nennen, wenn jede Position einen hat; er wird nicht geschätzt."
                .to_owned(),
        ),
    }
    date
}

/// "When can we deliver 2x NM-1000?"
pub(super) async fn for_article(
    run: &mut Run<'_>,
    count: u32,
    article: Article,
) -> Result<(), StatusCode> {
    if !run.granted.contains(&Tool::DeliveryDate.catalog()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let sku = match article {
        Article::Sku(sku) => sku,
        Article::Name(wanted) => {
            let (_, found) = run
                .read(Tool::ArticleSearch, json!({"query": wanted}))
                .await?;
            let matches = found["matches"].as_array().cloned().unwrap_or_default();
            let Some(row) = chosen(&matches, &wanted) else {
                if matches.is_empty() {
                    run.say(
                        format!("No article matches \"{wanted}\"."),
                        format!("Kein Artikel passt zu \"{wanted}\"."),
                    );
                } else {
                    let list = matches
                        .iter()
                        .filter_map(|row| {
                            Some(format!("{} ({})", text(&row["sku"])?, text(&row["name"])?))
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    run.say(
                        format!("Several articles match \"{wanted}\": {list}. Ask again with the SKU."),
                        format!("Mehrere Artikel passen zu \"{wanted}\": {list}. Bitte mit der SKU fragen."),
                    );
                }
                return Ok(());
            };
            text(&row["sku"])
                .and_then(intent::sku)
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
        }
    };
    let line = json!({"sku": sku, "quantity": {"value": count.to_string(), "unit": "EA"}});
    if let Some(proposal) = dates(run, vec![line]).await? {
        say_dates(run, &proposal);
    }
    Ok(())
}

/// "When can we deliver quotation 12?" The date is for the order the quotation becomes.
pub(super) async fn for_quotation(run: &mut Run<'_>, number: &str) -> Result<(), StatusCode> {
    if !run.granted.contains(&Tool::DeliveryDate.catalog()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let (outcome, page) = run
        .read(Tool::QuotationByNumber, json!({"quotation_number": number}))
        .await?;
    match outcome {
        Outcome::Found => {}
        Outcome::Forbidden => {
            run.refused("Sales");
            return Ok(());
        }
        _ => {
            run.say(
                format!("There is no quotation {number} that you may see."),
                format!("Es gibt kein Angebot {number}, das Sie sehen dürfen."),
            );
            return Ok(());
        }
    }
    let lines = goods(&page["items"][0]["offer"]["lines"]);
    if lines.is_empty() {
        run.say(
            format!("Quotation {number} has only services; they need no material."),
            format!("Angebot {number} enthält nur Dienstleistungen; sie brauchen kein Material."),
        );
        return Ok(());
    }
    if let Some(proposal) = dates(run, lines).await?
        && say_dates(run, &proposal).is_some()
    {
        run.say(
            "Use it as the delivery date when the quotation becomes an order.".to_owned(),
            "Er kann beim Umwandeln des Angebots in einen Auftrag als Liefertermin dienen."
                .to_owned(),
        );
    }
    Ok(())
}

/// "When can we deliver order 42?": the date, and with `propose` a prepared change of the
/// order's delivery date to it.
pub(super) async fn prepare_order(
    run: &mut Run<'_>,
    number: &str,
    propose: bool,
) -> Result<(), StatusCode> {
    let Some(order) = order_entry(run, number).await? else {
        return Ok(());
    };
    let id = order["id"]
        .as_str()
        .and_then(|id| Uuid::try_parse(id).ok())
        .filter(|id| !id.is_nil())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let revision = order["revision"]
        .as_u64()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let status = text(&order["status"]).unwrap_or("?");
    let proposal = match status {
        "confirmed" => {
            let (outcome, proposal) = run
                .read(Tool::OrderDeliveryDate, json!({"order_id": id}))
                .await?;
            match outcome {
                Outcome::Found => proposal,
                Outcome::Forbidden => {
                    run.refused("Procurement");
                    return Ok(());
                }
                _ => {
                    run.say(
                        format!("Inventory has no open lines of order {number}."),
                        format!("Das Lager kennt keine offenen Positionen von Auftrag {number}."),
                    );
                    return Ok(());
                }
            }
        }
        "draft" => {
            let lines = match order["lines"].as_array() {
                Some(_) => goods(&order["lines"]),
                None => goods(&json!([order["line"]])),
            };
            if lines.is_empty() {
                run.say(
                    format!("Order {number} has only services; they need no material."),
                    format!(
                        "Auftrag {number} enthält nur Dienstleistungen; sie brauchen kein Material."
                    ),
                );
                return Ok(());
            }
            let Some(proposal) = dates(run, lines).await? else {
                return Ok(());
            };
            proposal
        }
        _ => {
            run.say(
                format!("Order {number} is {status}; there is nothing to deliver."),
                format!("Auftrag {number} ist {status}; es ist nichts zu liefern."),
            );
            return Ok(());
        }
    };
    let Some(date) = say_dates(run, &proposal) else {
        return Ok(());
    };
    let current = text(&order["delivery_date"]);
    if current == Some(date.as_str()) {
        run.say(
            format!("Order {number} already has this delivery date."),
            format!("Auftrag {number} hat diesen Liefertermin bereits."),
        );
        return Ok(());
    }
    if text(&order["fulfillment"]["status"]).is_some_and(|status| status != "not_shipped") {
        run.say(
            format!("Something of order {number} has shipped; Sales keeps its delivery date."),
            format!(
                "Von Auftrag {number} ist schon etwas geliefert; Sales behält den Liefertermin."
            ),
        );
        return Ok(());
    }
    if !propose {
        let list = Kind::OrderDeliveryDate
            .catalog()
            .permissions()
            .iter()
            .copied()
            .filter(|permission| run.denied.contains(permission))
            .collect::<Vec<_>>();
        run.say(
            format!(
                "You may not change the delivery date of orders; you are missing {}.",
                list.join(", ")
            ),
            format!(
                "Sie dürfen keine Liefertermine von Aufträgen ändern; es fehlt {}.",
                list.join(", ")
            ),
        );
        run.missing_permissions = list;
        return Ok(());
    }
    let was = current.unwrap_or("none");
    let was_de = current.unwrap_or("keiner");
    run.say(
        format!(
            "Set the delivery date of order {number} to {date} (now: {was}). Sales applies it only if the order is still at revision {revision} when you confirm."
        ),
        format!(
            "Liefertermin von Auftrag {number} auf {date} setzen (bisher: {was_de}). Sales übernimmt das nur, wenn der Auftrag beim Bestätigen noch auf Revision {revision} steht."
        ),
    );
    run.prepared = Some(Prepared {
        kind: Kind::OrderDeliveryDate,
        path: format!("/v1/sales/orders/{id}/change"),
        body: json!({
            "command_id": Uuid::new_v4(), "expected_revision": revision, "delivery_date": date,
        }),
        summary: String::new(),
        details: json!({
            "sales_order": {"id": id, "order_number": number, "revision": revision},
            "delivery_date": date,
            "previous_delivery_date": current,
            "lines": proposal["lines"],
        }),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(text: &str) -> Option<(String, Language)> {
        let lower = text.to_lowercase();
        question(text, &lower).map(|(asked, language)| {
            let asked = match asked {
                Asked::Article(count, item) => format!("{count} {item}"),
                Asked::Quotation(number) => number,
            };
            (asked, language)
        })
    }

    #[test]
    fn questions_name_a_count_and_an_article_or_a_quotation() {
        let english = Language::English;
        let german = Language::German;
        assert_eq!(
            asked("When can we deliver 2x NM-1000"),
            Some(("2 NM-1000".into(), english))
        );
        assert_eq!(
            asked("When can we deliver 2 × machine M"),
            Some(("2 machine M".into(), english))
        );
        assert_eq!(
            asked("when can we deliver 3 pieces of NM-2000"),
            Some(("3 NM-2000".into(), english))
        );
        assert_eq!(
            asked("Wann können wir 2 Stück NM-1000 liefern"),
            Some(("2 NM-1000".into(), german))
        );
        assert_eq!(
            asked("When can we deliver quotation 12"),
            Some(("SQ-00000012".into(), english))
        );
        assert_eq!(
            asked("Wann können wir Angebot SQ-00000012 liefern"),
            Some(("SQ-00000012".into(), german))
        );
        // Orders are commands; no count, a zero or too many pieces are not this question.
        for other in [
            "When can we deliver order 42",
            "Wann können wir Auftrag 42 liefern",
            "When can we deliver NM-1000",
            "When can we deliver 0 NM-1000",
            "When can we deliver 1001 NM-1000",
            "When can we deliver quotation x",
        ] {
            assert_eq!(asked(other), None, "{other}");
        }
    }

    #[test]
    fn only_goods_lines_need_a_date() {
        let lines = json!([
            {"sku": "NM-1000", "product_revision": "A", "quantity": {"value": "2", "unit": "EA"}},
            {"sku": "SRV-5002", "product_revision": null, "quantity": {"value": "2.5", "unit": "H"}},
        ]);
        assert_eq!(
            goods(&lines),
            [json!({"sku": "NM-1000", "product_revision": "A",
                    "quantity": {"value": "2", "unit": "EA"}})]
        );
    }
}
