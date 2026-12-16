//! Exact questions answered with the owners' typed tools, without a model: where an article is
//! used, what an assembly consists of, what an article costs at which supplier, and two
//! follow-ups on the conversation's last result: the cheapest, and only those in stock.
use super::{
    Answer, Grounding, Step, Usage,
    process::Language,
    tools::{Outcome, compact},
    typed::{self, Offered},
};
use crate::workspace::{intent::Clarification, owner::Owners};
use axum::http::{HeaderValue, StatusCode};
use erp4us_assistant_tools::{Column, ColumnType, Table};
use erp4us_identity::Scope;
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum Question {
    WhereUsed(String),
    Components(String),
    Prices(String),
    Cheapest,
    InStock,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) struct Lookup {
    question: Question,
    language: Language,
}

impl Lookup {
    /// Whether it narrows the conversation's last result.
    pub(in crate::workspace) fn follows_up(&self) -> bool {
        matches!(self.question, Question::Cheapest | Question::InStock)
    }

    /// Whether the answer becomes the result the next follow-up refers to. Picking the
    /// cheapest one names a single row; "only those in stock" still means the whole list.
    pub(in crate::workspace) fn kept(&self) -> bool {
        !matches!(self.question, Question::Cheapest)
    }
}

type Shape = (&'static str, &'static str, fn(String) -> Question, Language);

const SHAPES: &[Shape] = &[
    (
        "welche artikel enthalten ",
        "",
        Question::WhereUsed,
        Language::German,
    ),
    (
        "welche baugruppen enthalten ",
        "",
        Question::WhereUsed,
        Language::German,
    ),
    (
        "welche maschinen enthalten ",
        "",
        Question::WhereUsed,
        Language::German,
    ),
    (
        "welche produkte enthalten ",
        "",
        Question::WhereUsed,
        Language::German,
    ),
    (
        "wo wird ",
        " verwendet",
        Question::WhereUsed,
        Language::German,
    ),
    (
        "wo wird ",
        " verbaut",
        Question::WhereUsed,
        Language::German,
    ),
    (
        "worin ist ",
        " enthalten",
        Question::WhereUsed,
        Language::German,
    ),
    (
        "which articles contain ",
        "",
        Question::WhereUsed,
        Language::English,
    ),
    (
        "which assemblies contain ",
        "",
        Question::WhereUsed,
        Language::English,
    ),
    (
        "which machines contain ",
        "",
        Question::WhereUsed,
        Language::English,
    ),
    (
        "which products contain ",
        "",
        Question::WhereUsed,
        Language::English,
    ),
    ("where is ", " used", Question::WhereUsed, Language::English),
    (
        "woraus besteht ",
        "",
        Question::Components,
        Language::German,
    ),
    ("was enthält ", "", Question::Components, Language::German),
    (
        "stückliste von ",
        "",
        Question::Components,
        Language::German,
    ),
    (
        "stückliste für ",
        "",
        Question::Components,
        Language::German,
    ),
    (
        "what is ",
        " made of",
        Question::Components,
        Language::English,
    ),
    (
        "what does ",
        " consist of",
        Question::Components,
        Language::English,
    ),
    (
        "bill of materials of ",
        "",
        Question::Components,
        Language::English,
    ),
    (
        "was kostet ",
        " bei welchem lieferanten",
        Question::Prices,
        Language::German,
    ),
    ("was kostet ", "", Question::Prices, Language::German),
    ("wie viel kostet ", "", Question::Prices, Language::German),
    ("preis von ", "", Question::Prices, Language::German),
    (
        "what does ",
        " cost at which supplier",
        Question::Prices,
        Language::English,
    ),
    ("what does ", " cost", Question::Prices, Language::English),
    ("how much is ", "", Question::Prices, Language::English),
    ("price of ", "", Question::Prices, Language::English),
];

const CHEAPEST_DE: &[&str] = &[
    "welcher ist der billigste",
    "welches ist das billigste",
    "welcher ist der günstigste",
    "welches ist das günstigste",
    "welcher ist am günstigsten",
    "welcher davon ist der billigste",
    "welcher davon ist am günstigsten",
    "der billigste",
    "das billigste",
    "der günstigste",
    "das günstigste",
    "billigste",
    "günstigste",
];
const CHEAPEST_EN: &[&str] = &[
    "which is the cheapest",
    "which one is the cheapest",
    "which one is cheapest",
    "which of them is the cheapest",
    "the cheapest",
    "cheapest",
];
const IN_STOCK_DE: &[&str] = &[
    "nur die mit bestand",
    "nur mit bestand",
    "nur die auf lager",
    "welche davon sind auf lager",
    "welche davon haben bestand",
];
const IN_STOCK_EN: &[&str] = &[
    "only those in stock",
    "only the ones in stock",
    "only in stock",
    "only those with stock",
    "which of them are in stock",
];

/// Example questions for the person, for each tool the caller may run.
pub(in crate::workspace) fn examples(offered: &[Offered]) -> Vec<&'static str> {
    let has = |name: &str| typed::find(offered, name).is_some();
    let mut examples = Vec::new();
    if has("bom_where_used") {
        examples.extend([
            "Welche Artikel enthalten NM-1000?",
            "Which articles contain NM-1000?",
        ]);
    }
    if has("article_search") {
        examples.extend(["Welcher ist der billigste?", "Which is the cheapest?"]);
    }
    if has("article_stock") {
        examples.extend(["Nur die mit Bestand", "Only those in stock"]);
    }
    if has("article_prices") {
        examples.extend([
            "Was kostet NM-1000 bei welchem Lieferanten?",
            "What does NM-1000 cost at which supplier?",
        ]);
    }
    if has("bom_components") {
        examples.extend(["Woraus besteht NM-1000?", "What is NM-1000 made of?"]);
    }
    examples
}

fn sku(text: &str) -> Option<String> {
    let text = text.trim();
    ((1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
    .then(|| text.to_ascii_uppercase())
}

pub(in crate::workspace) fn recognize(question: &str) -> Option<Lookup> {
    let lower = question
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let text = lower.trim_end_matches(['?', '!', '.', ' ']);
    let exact = |list: &[&str]| list.contains(&text);
    let found = |question, language| Some(Lookup { question, language });
    if exact(CHEAPEST_DE) {
        return found(Question::Cheapest, Language::German);
    }
    if exact(CHEAPEST_EN) {
        return found(Question::Cheapest, Language::English);
    }
    if exact(IN_STOCK_DE) {
        return found(Question::InStock, Language::German);
    }
    if exact(IN_STOCK_EN) {
        return found(Question::InStock, Language::English);
    }
    SHAPES
        .iter()
        .find_map(|(prefix, suffix, question, language)| {
            let middle = text.strip_prefix(prefix)?.strip_suffix(suffix)?;
            Some(Lookup {
                question: question(sku(middle)?),
                language: *language,
            })
        })
}

/// Answer one exact lookup with the caller's tools. Returns the answer and the result to keep
/// for the conversation.
pub(in crate::workspace) async fn answer(
    lookup: Lookup,
    previous: Option<&Table>,
    offered: &[Offered],
    owners: &Owners,
    scope: Scope,
    bearer: &HeaderValue,
) -> Result<Result<Answer, Clarification>, StatusCode> {
    let mut run = Run {
        offered,
        owners,
        scope,
        bearer,
        steps: Vec::new(),
    };
    let english = lookup.language == Language::English;
    let (text, table) = match lookup.question {
        Question::WhereUsed(sku) => {
            let Some(table) = run.call("bom_where_used", json!({"sku": sku})).await? else {
                return Ok(Err(Clarification::Unsupported));
            };
            let text = if table.rows.is_empty() {
                pick(
                    english,
                    format!("No released bill of materials contains {sku}."),
                    format!("Keine freigegebene Stückliste enthält {sku}."),
                )
            } else {
                pick(
                    english,
                    format!(
                        "{} articles contain {sku}: {}.",
                        table.rows.len(),
                        list(&table, english)
                    ),
                    format!(
                        "{} Artikel enthalten {sku}: {}.",
                        table.rows.len(),
                        list(&table, english)
                    ),
                )
            };
            (text, table)
        }
        Question::Components(sku) => {
            let Some(table) = run.call("bom_components", json!({"sku": sku})).await? else {
                return Ok(Err(Clarification::Unsupported));
            };
            let text = pick(
                english,
                format!("{sku} consists of {}.", list(&table, english)),
                format!("{sku} besteht aus {}.", list(&table, english)),
            );
            (text, table)
        }
        Question::Prices(sku) => {
            let Some(table) = run.call("article_prices", json!({"sku": sku})).await? else {
                return Ok(Err(Clarification::Unsupported));
            };
            let text = match table.rows.first() {
                Some(row) => prices(row, english),
                None => pick(
                    english,
                    format!("There is no article {sku}."),
                    format!("Es gibt keinen Artikel {sku}."),
                ),
            };
            (text, table)
        }
        Question::Cheapest => {
            let Some(previous) = previous.filter(|table| !table.texts("sku").is_empty()) else {
                return Ok(Err(Clarification::FollowUp));
            };
            let skus: Vec<String> = previous.texts("sku").into_iter().take(100).collect();
            let sort = if previous.query.tool == "article_prices" {
                "purchase_price"
            } else {
                "sales_price"
            };
            let arguments = json!({"skus": skus, "sort": sort, "limit": 1});
            let Some(table) = run.call("article_search", arguments).await? else {
                return Ok(Err(Clarification::Unsupported));
            };
            let cheapest = table.rows.first().filter(|row| row.contains_key(sort));
            let text = match cheapest {
                Some(row) => pick(
                    english,
                    format!("The cheapest is {} at {}.", label(row), money(&row[sort])),
                    format!(
                        "Am günstigsten ist {} mit {}.",
                        label(row),
                        money(&row[sort])
                    ),
                ),
                None if sort == "sales_price" => pick(
                    english,
                    "None of them has a sales price.".to_owned(),
                    "Keiner davon hat einen Verkaufspreis.".to_owned(),
                ),
                None => pick(
                    english,
                    "None of them has a purchase price.".to_owned(),
                    "Keiner davon hat einen Einkaufspreis.".to_owned(),
                ),
            };
            (text, table)
        }
        Question::InStock => {
            let Some(previous) = previous.filter(|table| !table.texts("sku").is_empty()) else {
                return Ok(Err(Clarification::FollowUp));
            };
            let skus: Vec<String> = previous.texts("sku").into_iter().take(50).collect();
            let arguments = json!({"skus": skus, "in_stock": true});
            let Some(stock) = run.call("article_stock", arguments).await? else {
                return Ok(Err(Clarification::Unsupported));
            };
            let table = in_stock(previous, stock);
            let text = if table.rows.is_empty() {
                pick(
                    english,
                    "None of them is in stock.".to_owned(),
                    "Keiner davon hat Bestand.".to_owned(),
                )
            } else {
                let items: Vec<String> = table
                    .rows
                    .iter()
                    .map(|row| format!("{} ({})", label(row), quantity(&row["on_hand"])))
                    .collect();
                pick(
                    english,
                    format!(
                        "{} of them are in stock: {}.",
                        table.rows.len(),
                        items.join(", ")
                    ),
                    format!(
                        "{} davon haben Bestand: {}.",
                        table.rows.len(),
                        items.join(", ")
                    ),
                )
            };
            (text, table)
        }
    };
    Ok(Ok(Answer {
        answer: Some(text),
        grounding: Grounding::Verified,
        sources: Vec::new(),
        steps: run.steps,
        missing_permissions: Vec::new(),
        candidates: Vec::new(),
        proposal: None,
        prepared: None,
        result: Some(table),
        usage: Usage::default(),
    }))
}

struct Run<'a> {
    offered: &'a [Offered],
    owners: &'a Owners,
    scope: Scope,
    bearer: &'a HeaderValue,
    steps: Vec<Step>,
}

impl Run<'_> {
    /// Run a tool the caller may use; `None` when no owner offers it to the caller.
    async fn call(&mut self, name: &str, arguments: Value) -> Result<Option<Table>, StatusCode> {
        let Some(tool) = typed::find(self.offered, name) else {
            return Ok(None);
        };
        let table = typed::run(self.owners, tool, &arguments, self.scope, self.bearer).await?;
        self.steps.push(step(self.steps.len() + 1, tool, &table));
        Ok(Some(table))
    }
}

pub(super) fn step(number: usize, tool: &Offered, table: &Table) -> Step {
    let data = serde_json::to_value(table).unwrap_or_default();
    let (data, data_truncated) = compact(&data);
    Step {
        step: u8::try_from(number).unwrap_or(u8::MAX),
        tool: tool.spec.name.clone(),
        arguments: Value::Object(table.query.arguments.clone()),
        evidence: format!("{} {}", tool.source.service(), tool.spec.name),
        outcome: if table.rows.is_empty() {
            Outcome::NoMatch
        } else {
            Outcome::Found
        },
        data,
        data_truncated,
        sources: Vec::new(),
    }
}

fn pick(english: bool, en: String, de: String) -> String {
    if english { en } else { de }
}

fn label(row: &Map<String, Value>) -> String {
    let sku = row.get("sku").and_then(Value::as_str).unwrap_or("?");
    match row.get("name").and_then(Value::as_str) {
        Some(name) => format!("{sku} {name}"),
        None => sku.to_owned(),
    }
}

/// The first rows by label, and how many more there are.
fn list(table: &Table, english: bool) -> String {
    const SHOWN: usize = 10;
    let mut items: Vec<String> = table.rows.iter().take(SHOWN).map(label).collect();
    let more = table.rows.len().saturating_sub(SHOWN);
    if more > 0 {
        items.push(pick(
            english,
            format!("{more} more"),
            format!("{more} weitere"),
        ));
    }
    if items.is_empty() {
        return pick(english, "nothing".into(), "nichts".into());
    }
    items.join(", ")
}

fn money(value: &Value) -> String {
    let amount = value["amount"].as_str().unwrap_or("?");
    let currency = value["currency"].as_str().unwrap_or("");
    match (
        value["per"]["value"].as_str(),
        value["per"]["unit"].as_str(),
    ) {
        (Some("1"), Some(unit)) => format!("{amount} {currency}/{unit}"),
        (Some(per), Some(unit)) => format!("{amount} {currency} per {per} {unit}"),
        _ => format!("{amount} {currency}"),
    }
}

fn quantity(value: &Value) -> String {
    format!(
        "{} {}",
        value["value"].as_str().unwrap_or("0"),
        value["unit"].as_str().unwrap_or("")
    )
}

fn prices(row: &Map<String, Value>, english: bool) -> String {
    let article = label(row);
    let supplier = row.get("supplier").and_then(Value::as_str);
    let mut text = match (row.get("purchase_price"), supplier) {
        (Some(price), Some(supplier)) => pick(
            english,
            format!("{article} costs {} at {supplier}", money(price)),
            format!("{article} kostet bei {supplier} {}", money(price)),
        ),
        (Some(price), None) => pick(
            english,
            format!("{article} costs {} at its preferred supplier", money(price)),
            format!(
                "{article} kostet beim bevorzugten Lieferanten {}",
                money(price)
            ),
        ),
        (None, _) => pick(
            english,
            format!("{article} has no purchase price"),
            format!("Für {article} ist kein Einkaufspreis hinterlegt"),
        ),
    };
    let number = row.get("supplier_article_number").and_then(Value::as_str);
    let days = row.get("lead_time_days").and_then(Value::as_u64);
    match (number, days) {
        (Some(number), Some(days)) => text.push_str(&pick(
            english,
            format!(" (supplier article number {number}, lead time {days} days)"),
            format!(" (Lieferantenartikelnummer {number}, Lieferzeit {days} Tage)"),
        )),
        (None, Some(days)) => text.push_str(&pick(
            english,
            format!(" (lead time {days} days)"),
            format!(" (Lieferzeit {days} Tage)"),
        )),
        _ => {}
    }
    if let Some(price) = row.get("sales_price") {
        text.push_str(&pick(
            english,
            format!("; it sells for {}.", money(price)),
            format!("; Verkaufspreis {}.", money(price)),
        ));
    } else {
        text.push('.');
    }
    text
}

/// The previous rows that have stock, with their stock added.
fn in_stock(previous: &Table, stock: Table) -> Table {
    let mut columns = previous.columns.clone();
    for key in ["on_hand", "available"] {
        if !columns.iter().any(|column| column.key == key) {
            let label = if key == "on_hand" {
                "On hand"
            } else {
                "Available"
            };
            columns.push(Column::new(key, label, ColumnType::Quantity));
        }
    }
    let rows: Vec<Map<String, Value>> = previous
        .rows
        .iter()
        .filter_map(|row| {
            let sku = row.get("sku")?.as_str()?;
            let found = stock
                .rows
                .iter()
                .find(|cells| cells.get("sku").and_then(Value::as_str) == Some(sku))?;
            let mut row = row.clone();
            for key in ["on_hand", "available"] {
                if let Some(value) = found.get(key) {
                    row.insert(key.to_owned(), value.clone());
                }
            }
            Some(row)
        })
        .collect();
    Table {
        kind: previous.kind.clone(),
        columns,
        total: rows.len() as u64,
        rows,
        query: stock.query,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(question: &str) -> Option<(Question, Language)> {
        recognize(question).map(|lookup| (lookup.question, lookup.language))
    }

    #[test]
    fn the_exact_questions_are_recognized() {
        use Language::{English, German};
        assert_eq!(
            asked("Welche Artikel enthalten NM2-AUT-00003?"),
            Some((Question::WhereUsed("NM2-AUT-00003".into()), German))
        );
        assert_eq!(
            asked("welcher ist der billigste?"),
            Some((Question::Cheapest, German))
        );
        assert_eq!(
            asked("nur die mit Bestand"),
            Some((Question::InStock, German))
        );
        assert_eq!(
            asked("Was kostet NM-MOTOR-48 bei welchem Lieferanten?"),
            Some((Question::Prices("NM-MOTOR-48".into()), German))
        );
        assert_eq!(
            asked("What does nm-motor-48 cost?"),
            Some((Question::Prices("NM-MOTOR-48".into()), English))
        );
        assert_eq!(
            asked("What is NM-1000 made of?"),
            Some((Question::Components("NM-1000".into()), English))
        );
        assert_eq!(
            asked("Which one is the cheapest"),
            Some((Question::Cheapest, English))
        );
        // Anything that is not one SKU stays with the other paths.
        assert_eq!(asked("Was kostet der Motor bei welchem Lieferanten?"), None);
        assert_eq!(asked("Where is order 42 used?"), None);
        assert_eq!(asked("Wo stehen wir mit Auftrag 42?"), None);
    }

    #[test]
    fn only_previous_rows_with_stock_remain() {
        let columns = vec![Column::new("sku", "SKU", ColumnType::Text)];
        let row = |sku: &str| json!({"sku": sku}).as_object().cloned().unwrap_or_default();
        let previous = Table {
            kind: "article".into(),
            columns,
            rows: vec![row("A"), row("B")],
            total: 2,
            query: erp4us_assistant_tools::Query {
                service: None,
                tool: "bom_where_used".into(),
                arguments: Map::new(),
            },
        };
        let mut stocked = row("B");
        stocked.insert("on_hand".into(), json!({"value": "3", "unit": "EA"}));
        let stock = Table {
            rows: vec![stocked],
            total: 1,
            query: erp4us_assistant_tools::Query {
                service: Some("inventory".into()),
                tool: "article_stock".into(),
                arguments: Map::new(),
            },
            ..previous.clone()
        };
        let table = in_stock(&previous, stock);
        assert_eq!(table.rows.len(), 1);
        assert_eq!(
            table.rows[0]["on_hand"],
            json!({"value": "3", "unit": "EA"})
        );
        assert_eq!(table.columns.len(), 3);
        assert_eq!(table.query.tool, "article_stock");
    }
}
