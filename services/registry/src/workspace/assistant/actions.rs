//! Commands the assistant prepares and a person confirms: a quotation, an order from a
//! quotation, purchase orders for the missing parts of an order, a goods receipt and a
//! shipment. Preparing only reads, with the caller's own credentials, through the same typed
//! tools as an answer. The result is the exact owner request a confirmation will send and a
//! summary of what it does; nothing is written to an owner here.
use super::{
    process::{Language, Run, chosen, part, quantity, text},
    tools::{InvalidArguments, Outcome, SeenIds, Tool, known_id, order_number},
};
use crate::workspace::{
    intent::{self, Catalog},
    owner::{Owner, Owners},
};
use axum::http::StatusCode;
use erp4us_values::Money;
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

const MAX_LINES: usize = 50;
const MAX_QUANTITY: u32 = 1000;
const MAX_NAME_CHARS: usize = 120;

/// What a prepared command does, in the owner's terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::workspace) enum Kind {
    SalesQuotation,
    SalesOrderFromQuotation,
    PurchaseOrderDrafts,
    GoodsReceipt,
    Shipment,
    /// Apply a checked spreadsheet import; prepared only for the file the person selected.
    MasterDataImport,
}

impl Kind {
    /// The commands a model may propose.
    pub(super) const ALL: [Self; 5] = [
        Self::SalesQuotation,
        Self::SalesOrderFromQuotation,
        Self::PurchaseOrderDrafts,
        Self::GoodsReceipt,
        Self::Shipment,
    ];

    pub(super) const fn catalog(self) -> Catalog {
        match self {
            Self::SalesQuotation => Catalog::QuotationDraft,
            Self::SalesOrderFromQuotation => Catalog::QuotationConversion,
            Self::PurchaseOrderDrafts => Catalog::PurchaseDrafts,
            Self::GoodsReceipt => Catalog::GoodsReceipt,
            Self::Shipment => Catalog::Shipment,
            Self::MasterDataImport => Catalog::MasterDataImport,
        }
    }

    /// The service that executes the command.
    pub(in crate::workspace) const fn owner(self) -> Owner {
        match self {
            Self::SalesQuotation | Self::SalesOrderFromQuotation => Owner::Sales,
            Self::PurchaseOrderDrafts => Owner::Procurement,
            Self::GoodsReceipt | Self::Shipment => Owner::Inventory,
            Self::MasterDataImport => Owner::MasterData,
        }
    }

    /// The owner's write permission; the owner checks it again when the command is sent.
    pub(in crate::workspace) const fn permission(self) -> &'static str {
        self.catalog().permissions()[0]
    }

    /// Every owner the preparation reads from and the owner that executes.
    pub(super) fn served(self, owners: &Owners) -> bool {
        let needed: &[Owner] = match self {
            Self::SalesQuotation => &[Owner::MasterData, Owner::Sales, Owner::Manufacturing],
            Self::SalesOrderFromQuotation => &[Owner::Sales],
            Self::PurchaseOrderDrafts => &[Owner::Sales, Owner::Procurement],
            Self::GoodsReceipt => &[Owner::Procurement, Owner::Inventory],
            Self::Shipment => &[Owner::Sales, Owner::Inventory],
            Self::MasterDataImport => &[Owner::MasterData],
        };
        needed.iter().all(|owner| owners.serves(*owner))
    }

    const fn model_name(self) -> &'static str {
        match self {
            Self::SalesQuotation => "propose_quotation",
            Self::SalesOrderFromQuotation => "propose_order_from_quotation",
            Self::PurchaseOrderDrafts => "propose_purchase_orders",
            Self::GoodsReceipt => "propose_goods_receipt",
            Self::Shipment => "propose_shipment",
            Self::MasterDataImport => "",
        }
    }

    pub(super) const fn description(self) -> &'static str {
        match self {
            Self::SalesQuotation => {
                r#"propose_quotation {"customer_id": uuid, "lines": [{"article_id": uuid, "quantity": whole number 1-1000}]}: a draft Sales quotation; ids from earlier partner_search/partner_get and article_search/article_by_sku/article_get results."#
            }
            Self::SalesOrderFromQuotation => {
                r#"propose_order_from_quotation {"quotation_number": text}: a Sales order draft from an accepted quotation (SQ-00000012, or just 12)."#
            }
            Self::PurchaseOrderDrafts => {
                r#"propose_purchase_orders {"order_number": text}: draft purchase orders for the parts a confirmed Sales order still misses (SO-00000042, or just 42)."#
            }
            Self::GoodsReceipt => {
                r#"propose_goods_receipt {"purchase_order_number": text}: book the receipt of everything still open on an issued purchase order (PO-00000007, or just 7)."#
            }
            Self::Shipment => {
                r#"propose_shipment {"order_number": text}: ship what is reserved and ready for a confirmed Sales order."#
            }
            Self::MasterDataImport => "",
        }
    }

    fn action(self) -> (&'static str, &'static str) {
        match self {
            Self::SalesQuotation => ("create quotations", "Angebote anlegen"),
            Self::SalesOrderFromQuotation => (
                "turn quotations into orders",
                "Angebote in Aufträge umwandeln",
            ),
            Self::PurchaseOrderDrafts => ("create purchase orders", "Bestellungen anlegen"),
            Self::GoodsReceipt => ("book goods receipts", "Wareneingänge buchen"),
            Self::Shipment => ("ship orders", "Aufträge ausliefern"),
            Self::MasterDataImport => ("import master data", "Stammdaten importieren"),
        }
    }
}

/// The exact owner request a confirmation sends, with what it does in words.
pub(in crate::workspace) struct Prepared {
    pub(in crate::workspace) kind: Kind,
    /// A `POST` path of the owner's public API.
    pub(in crate::workspace) path: String,
    /// The request body, with a fresh command or record ID as its idempotency key.
    pub(in crate::workspace) body: Value,
    pub(in crate::workspace) summary: String,
    /// The facts of the summary for a client to show: customer or supplier, lines, totals.
    pub(in crate::workspace) details: Value,
}

/// One of several records a name matched; the person picks, the assistant never guesses.
#[derive(Serialize)]
pub(in crate::workspace) struct Candidate {
    resource: &'static str,
    id: String,
    label: String,
    name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Party {
    Name(String),
    Id(Uuid),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Item {
    Text(String),
    Id(Uuid),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Wanted {
    quantity: u32,
    item: Item,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Command {
    Quotation { customer: Party, lines: Vec<Wanted> },
    Conversion(String),
    PurchaseDrafts(String),
    Receipt(String),
    Shipment(String),
    Import(Uuid),
}

impl Command {
    pub(super) fn kind(&self) -> Kind {
        match self {
            Self::Quotation { .. } => Kind::SalesQuotation,
            Self::Conversion(_) => Kind::SalesOrderFromQuotation,
            Self::PurchaseDrafts(_) => Kind::PurchaseOrderDrafts,
            Self::Receipt(_) => Kind::GoodsReceipt,
            Self::Shipment(_) => Kind::Shipment,
            Self::Import(_) => Kind::MasterDataImport,
        }
    }
}

/// A command with one exact meaning, recognized without a model.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::workspace) struct Recognized {
    command: Command,
    language: Language,
}

impl Recognized {
    /// Whether the operator configured every owner the command needs.
    pub(in crate::workspace) fn served(&self, owners: &Owners) -> bool {
        self.command.kind().served(owners)
    }
}

/// A business number as people say it: `SQ-00000012`, `12` or `#12`.
fn number(text: &str, prefix: &str) -> Option<String> {
    let text = text.trim().trim_start_matches('#');
    let number = if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        let value: u64 = text.parse().ok()?;
        format!("{prefix}{value:08}")
    } else {
        text.to_ascii_uppercase()
    };
    let digits = number.strip_prefix(prefix)?;
    let canonical = digits.bytes().all(|b| b.is_ascii_digit())
        && (digits.len() == 8 && digits != "00000000"
            || (9..=19).contains(&digits.len()) && !digits.starts_with('0'));
    canonical.then_some(number)
}

fn quotation_number(text: &str) -> Option<String> {
    number(text, "SQ-")
}

fn purchase_order_number(text: &str) -> Option<String> {
    number(text, "PO-")
}

type Shape = (&'static str, &'static str, Language);

const CONVERSION: &[Shape] = &[
    ("convert quotation ", " into an order", Language::English),
    (
        "convert quotation ",
        " into a sales order",
        Language::English,
    ),
    ("convert quotation ", " to an order", Language::English),
    ("convert quotation ", "", Language::English),
    ("turn quotation ", " into an order", Language::English),
    ("create an order from quotation ", "", Language::English),
    (
        "create a sales order from quotation ",
        "",
        Language::English,
    ),
    ("create order from quotation ", "", Language::English),
    ("order from quotation ", "", Language::English),
    ("wandle angebot ", " in einen auftrag um", Language::German),
    ("erstelle einen auftrag aus angebot ", "", Language::German),
    ("erstelle auftrag aus angebot ", "", Language::German),
    ("auftrag aus angebot ", "", Language::German),
];

const PURCHASE_DRAFTS: &[Shape] = &[
    ("order the missing parts for order ", "", Language::English),
    ("order the missing parts of order ", "", Language::English),
    ("order missing parts for order ", "", Language::English),
    ("buy the missing parts for order ", "", Language::English),
    ("buy the missing parts of order ", "", Language::English),
    (
        "create purchase orders for the missing parts of order ",
        "",
        Language::English,
    ),
    ("create purchase orders for order ", "", Language::English),
    (
        "bestelle die fehlenden teile für auftrag ",
        "",
        Language::German,
    ),
    ("bestelle fehlende teile für auftrag ", "", Language::German),
    (
        "fehlende teile für auftrag ",
        " bestellen",
        Language::German,
    ),
];

const RECEIPT: &[Shape] = &[
    ("receive purchase order ", "", Language::English),
    (
        "book the goods receipt for purchase order ",
        "",
        Language::English,
    ),
    (
        "book goods receipt for purchase order ",
        "",
        Language::English,
    ),
    (
        "post the goods receipt for purchase order ",
        "",
        Language::English,
    ),
    (
        "post goods receipt for purchase order ",
        "",
        Language::English,
    ),
    ("goods receipt for purchase order ", "", Language::English),
    (
        "buche den wareneingang für bestellung ",
        "",
        Language::German,
    ),
    ("buche wareneingang für bestellung ", "", Language::German),
    ("wareneingang für bestellung ", " buchen", Language::German),
    ("wareneingang für bestellung ", "", Language::German),
];

const SHIPMENT: &[Shape] = &[
    ("ship order ", "", Language::English),
    ("ship sales order ", "", Language::English),
    ("ship what is ready for order ", "", Language::English),
    ("create a shipment for order ", "", Language::English),
    ("book the shipment for order ", "", Language::English),
    ("liefere auftrag ", " aus", Language::German),
    ("versende auftrag ", "", Language::German),
    ("lieferung für auftrag ", " buchen", Language::German),
];

const QUOTATION: &[(&str, Language)] = &[
    ("create a quotation for ", Language::English),
    ("create a quote for ", Language::English),
    ("create quotation for ", Language::English),
    ("prepare a quotation for ", Language::English),
    ("make a quotation for ", Language::English),
    ("draft a quotation for ", Language::English),
    ("new quotation for ", Language::English),
    ("quotation for ", Language::English),
    ("erstelle ein angebot für ", Language::German),
    ("erstelle angebot für ", Language::German),
    ("neues angebot für ", Language::German),
    ("angebot für ", Language::German),
];

/// The single number token of a shape such as "ship order 42".
fn shaped<'a>(lower: &'a str, shapes: &[Shape]) -> Option<(&'a str, Language)> {
    shapes.iter().find_map(|(prefix, suffix, language)| {
        let rest = lower.strip_prefix(prefix)?.strip_suffix(suffix)?.trim();
        let rest = rest.strip_prefix("nr. ").unwrap_or(rest);
        (!rest.is_empty() && !rest.contains(' ')).then_some((rest, *language))
    })
}

fn plain(text: &str) -> Option<String> {
    let text = text.trim().trim_end_matches('.');
    let text = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(text)
        .trim();
    (!text.is_empty()
        && text.chars().count() <= MAX_NAME_CHARS
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | ';' | '?' | '!')))
    .then(|| text.to_owned())
}

/// `2 NM-1000`, `2x "Motor 24V"`, `2 pieces of machine`.
fn wanted(text: &str) -> Option<Wanted> {
    let text = text.trim();
    let (count, rest) = text.split_once(char::is_whitespace)?;
    let (count, mut rest) = match count.strip_suffix(['x', 'X', '×']) {
        Some(count) => (count, rest.trim_start()),
        None => (count, rest.trim_start()),
    };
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
        "units ",
        "stück ",
        "stk ",
    ] {
        if let Some(after) = rest.strip_prefix(filler) {
            rest = after.trim_start();
        }
    }
    plain(rest).map(|item| Wanted {
        quantity,
        item: Item::Text(item),
    })
}

fn lines(text: &str) -> Option<Vec<Wanted>> {
    let mut parts = vec![text.to_owned()];
    for separator in [", ", " and ", " und ", " & "] {
        parts = parts
            .iter()
            .flat_map(|part| part.split(separator).map(str::to_owned))
            .collect();
    }
    let lines: Vec<Wanted> = parts
        .iter()
        .map(|part| wanted(part))
        .collect::<Option<_>>()?;
    (1..=MAX_LINES).contains(&lines.len()).then_some(lines)
}

const CUSTOMER_AFTER: &[&str] = &[
    " for customer ",
    " for the customer ",
    " für kunde ",
    " für kunden ",
    " für den kunden ",
];
const CUSTOMER_FIRST: &[&str] = &[
    "customer ",
    "the customer ",
    "kunde ",
    "kunden ",
    "den kunden ",
];
const ITEMS_AFTER: &[&str] = &[": ", " with ", " mit "];

fn quotation(original: &str, lower: &str) -> Option<Recognized> {
    let (prefix, language) = QUOTATION
        .iter()
        .find(|(prefix, _)| lower.starts_with(prefix))?;
    let (rest, rest_lower) = (&original[prefix.len()..], &lower[prefix.len()..]);
    let (customer, items) = if let Some(marker) = CUSTOMER_FIRST
        .iter()
        .find(|marker| rest_lower.starts_with(**marker))
    {
        let (rest, rest_lower) = (&rest[marker.len()..], &rest_lower[marker.len()..]);
        let at = ITEMS_AFTER
            .iter()
            .filter_map(|separator| {
                rest_lower
                    .find(separator)
                    .map(|index| (index, separator.len()))
            })
            .min()?;
        (&rest[..at.0], &rest[at.0 + at.1..])
    } else {
        let (index, length) = CUSTOMER_AFTER
            .iter()
            .filter_map(|marker| rest_lower.rfind(marker).map(|index| (index, marker.len())))
            .max()?;
        (&rest[index + length..], &rest[..index])
    };
    Some(Recognized {
        command: Command::Quotation {
            customer: Party::Name(plain(customer)?),
            lines: lines(items)?,
        },
        language: *language,
    })
}

/// Applying the spreadsheet import the person selected, whatever the words asked.
pub(in crate::workspace) fn import(id: Uuid, text: &str) -> Recognized {
    Recognized {
        command: Command::Import(id),
        language: Language::guess(text),
    }
}

/// Recognize the exact command shapes. Everything else keeps its existing routing.
pub(in crate::workspace) fn recognize(text: &str) -> Option<Recognized> {
    let trimmed = text.trim().trim_end_matches(['?', '.', '!']).trim_end();
    let original = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = original.to_lowercase();
    // Byte offsets in the lower-case text must hold in the original spelling.
    if lower.len() != original.len() {
        return None;
    }
    let simple = [
        (CONVERSION, quotation_number as fn(&str) -> Option<String>),
        (PURCHASE_DRAFTS, order_number),
        (RECEIPT, purchase_order_number),
        (SHIPMENT, order_number),
    ];
    for (index, (shapes, normalize)) in simple.into_iter().enumerate() {
        if let Some((token, language)) = shaped(&lower, shapes) {
            let number = normalize(token)?;
            let command = match index {
                0 => Command::Conversion(number),
                1 => Command::PurchaseDrafts(number),
                2 => Command::Receipt(number),
                _ => Command::Shipment(number),
            };
            return Some(Recognized { command, language });
        }
    }
    quotation(&original, &lower)
}

/// A command the model proposed, with arguments it may only copy from the question or
/// from earlier owner results.
pub(super) fn validate(
    name: &str,
    arguments: &Map<String, Value>,
    offered: &[Kind],
    seen: &SeenIds,
) -> Result<Command, InvalidArguments> {
    let kind = Kind::ALL
        .into_iter()
        .find(|kind| kind.model_name() == name && offered.contains(kind))
        .ok_or(InvalidArguments)?;
    let only = |key: &str| {
        (arguments.len() == 1 && arguments.contains_key(key))
            .then_some(())
            .ok_or(InvalidArguments)
    };
    let number_of = |key: &str, normalize: fn(&str) -> Option<String>| {
        only(key)?;
        arguments
            .get(key)
            .and_then(Value::as_str)
            .and_then(normalize)
            .ok_or(InvalidArguments)
    };
    Ok(match kind {
        Kind::SalesQuotation => {
            if arguments.len() != 2 {
                return Err(InvalidArguments);
            }
            let customer = known_id(arguments, "customer_id", seen)?;
            let lines = arguments
                .get("lines")
                .and_then(Value::as_array)
                .filter(|lines| (1..=MAX_LINES).contains(&lines.len()))
                .ok_or(InvalidArguments)?
                .iter()
                .map(|line| {
                    let line = line.as_object().ok_or(InvalidArguments)?;
                    if line.len() != 2 {
                        return Err(InvalidArguments);
                    }
                    let quantity = line
                        .get("quantity")
                        .and_then(Value::as_u64)
                        .and_then(|value| u32::try_from(value).ok())
                        .filter(|value| (1..=MAX_QUANTITY).contains(value))
                        .ok_or(InvalidArguments)?;
                    Ok(Wanted {
                        quantity,
                        item: Item::Id(known_id(line, "article_id", seen)?),
                    })
                })
                .collect::<Result<_, _>>()?;
            Command::Quotation {
                customer: Party::Id(customer),
                lines,
            }
        }
        Kind::SalesOrderFromQuotation => {
            Command::Conversion(number_of("quotation_number", quotation_number)?)
        }
        Kind::PurchaseOrderDrafts => {
            Command::PurchaseDrafts(number_of("order_number", order_number)?)
        }
        Kind::GoodsReceipt => {
            Command::Receipt(number_of("purchase_order_number", purchase_order_number)?)
        }
        Kind::Shipment => Command::Shipment(number_of("order_number", order_number)?),
        Kind::MasterDataImport => return Err(InvalidArguments),
    })
}

/// Prepare a recognized command for the caller.
pub(in crate::workspace) async fn prepare_recognized(
    recognized: Recognized,
    run: &mut Run<'_>,
) -> Result<(), StatusCode> {
    run.language = recognized.language;
    prepare(recognized.command, run).await
}

/// Read what the command needs and, when it can be done, leave its request in `run.prepared`.
/// Missing permissions, unknown or ambiguous names and records in the wrong state are
/// explained in the answer instead.
pub(super) async fn prepare(command: Command, run: &mut Run<'_>) -> Result<(), StatusCode> {
    let kind = command.kind();
    if !run.granted.contains(&kind.catalog()) {
        let missing: Vec<&'static str> = kind
            .catalog()
            .permissions()
            .iter()
            .copied()
            .filter(|permission| run.denied.contains(permission))
            .collect();
        let list = missing.join(", ");
        let (english, german) = kind.action();
        run.say(
            format!("You may not {english}; you are missing {list}."),
            format!("Sie dürfen keine {german}; es fehlt {list}."),
        );
        run.missing_permissions = missing;
        return Ok(());
    }
    match command {
        Command::Quotation { customer, lines } => prepare_quotation(run, customer, lines).await,
        Command::Conversion(number) => prepare_conversion(run, &number).await,
        Command::PurchaseDrafts(number) => prepare_purchase_drafts(run, &number).await,
        Command::Receipt(number) => prepare_receipt(run, &number).await,
        Command::Shipment(number) => prepare_shipment(run, &number).await,
        Command::Import(id) => prepare_import(run, id).await,
    }
}

fn canonical(value: &Value) -> Option<Uuid> {
    let text = value.as_str()?;
    Uuid::try_parse(text)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == text)
}

fn money(value: &Value) -> Option<Money> {
    Money::parse(text(&value["amount"])?, text(&value["currency"])?).ok()
}

fn shown(value: &Value) -> String {
    money(value).map_or_else(|| "?".to_owned(), |money| money.to_string())
}

fn count(value: u32) -> Value {
    json!({"value": value.to_string(), "unit": "EA"})
}

/// The one record `wanted` names among `matches`: an exact code or name, or the only match.
fn pick<'a>(matches: &'a [Value], wanted: &str, code: &str) -> Option<&'a Value> {
    let exact = |key: &str| {
        let mut found = matches.iter().filter(|row| {
            text(&row[key]).is_some_and(|value| value.to_lowercase() == wanted.to_lowercase())
        });
        let first = found.next()?;
        found.next().is_none().then_some(first)
    };
    exact(code)
        .or_else(|| exact("name"))
        .or_else(|| (matches.len() == 1).then(|| &matches[0]))
}

/// Explain that `wanted` matched nothing or several records; the several become candidates.
fn unresolved(run: &mut Run<'_>, matches: &[Value], wanted: &str, resource: &'static str) {
    let (code, id, english, german) = match resource {
        "partner" => ("code", "id", "customer", "Kunde"),
        _ => ("sku", "article_id", "article", "Artikel"),
    };
    if matches.is_empty() {
        run.say(
            format!("No {english} matches \"{wanted}\"."),
            format!("Kein {german} passt zu \"{wanted}\"."),
        );
        return;
    }
    let mut listed = Vec::new();
    for row in matches {
        let (Some(record), Some(label), Some(name)) =
            (canonical(&row[id]), text(&row[code]), text(&row["name"]))
        else {
            continue;
        };
        listed.push(format!("{label} ({name})"));
        run.candidates.push(Candidate {
            resource,
            id: record.to_string(),
            label: label.to_owned(),
            name: name.to_owned(),
        });
    }
    let list = listed.join(", ");
    run.say(
        format!("Several {english}s match \"{wanted}\": {list}. Ask again with the exact one."),
        format!("Mehrere passen zu \"{wanted}\": {list}. Bitte genau einen nennen."),
    );
}

/// The customer's id, code and name, or `None` after explaining why not.
async fn customer(run: &mut Run<'_>, party: Party) -> Result<Option<Value>, StatusCode> {
    let row = match party {
        Party::Name(name) => {
            let (outcome, found) = run
                .read(
                    Tool::PartnerSearch,
                    json!({"role": "customer", "query": name}),
                )
                .await?;
            let matches = match outcome {
                Outcome::Found => found["matches"].as_array().cloned().unwrap_or_default(),
                Outcome::NoMatch => Vec::new(),
                _ => {
                    run.say(
                        format!("Master Data could not search customers for \"{name}\"."),
                        format!("Master Data konnte keine Kunden zu \"{name}\" suchen."),
                    );
                    return Ok(None);
                }
            };
            let Some(row) = pick(&matches, &name, "code") else {
                unresolved(run, &matches, &name, "partner");
                return Ok(None);
            };
            row.clone()
        }
        Party::Id(id) => {
            let (outcome, row) = run
                .read(Tool::PartnerGet, json!({"partner_id": id}))
                .await?;
            if outcome != Outcome::Found {
                run.say(
                    "That customer is not known.".to_owned(),
                    "Dieser Kunde ist nicht bekannt.".to_owned(),
                );
                return Ok(None);
            }
            row
        }
    };
    let id = canonical(&row["id"])
        .or_else(|| canonical(&row["partner_id"]))
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Some(json!({
        "id": id,
        "code": text(&row["code"]).unwrap_or_default(),
        "name": text(&row["name"]).unwrap_or_default(),
    })))
}

/// The article's SKU and name, or `None` after explaining why not.
async fn article(run: &mut Run<'_>, item: Item) -> Result<Option<(String, String)>, StatusCode> {
    let row = match item {
        Item::Text(wanted) => {
            let sku = (!wanted.contains(char::is_whitespace)
                && wanted.bytes().any(|b| b.is_ascii_digit()))
            .then(|| intent::sku(&wanted))
            .flatten();
            if let Some(sku) = sku {
                let (outcome, row) = run.read(Tool::ArticleBySku, json!({"sku": sku})).await?;
                if outcome != Outcome::Found {
                    run.say(
                        format!("There is no article with SKU {sku}."),
                        format!("Es gibt keinen Artikel mit der SKU {sku}."),
                    );
                    return Ok(None);
                }
                row
            } else {
                let (_, found) = run
                    .read(Tool::ArticleSearch, json!({"query": wanted}))
                    .await?;
                let matches = found["matches"].as_array().cloned().unwrap_or_default();
                let Some(row) = chosen(&matches, &wanted) else {
                    unresolved(run, &matches, &wanted, "article");
                    return Ok(None);
                };
                row.clone()
            }
        }
        Item::Id(id) => {
            let (outcome, row) = run
                .read(Tool::ArticleGet, json!({"article_id": id}))
                .await?;
            if outcome != Outcome::Found {
                run.say(
                    "That article is not known.".to_owned(),
                    "Dieser Artikel ist nicht bekannt.".to_owned(),
                );
                return Ok(None);
            }
            row
        }
    };
    let sku = text(&row["sku"])
        .and_then(intent::sku)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Some((
        sku,
        text(&row["name"]).unwrap_or_default().to_owned(),
    )))
}

async fn prepare_quotation(
    run: &mut Run<'_>,
    party: Party,
    wanted: Vec<Wanted>,
) -> Result<(), StatusCode> {
    let Some(customer) = customer(run, party).await? else {
        return Ok(());
    };
    let mut articles = Vec::with_capacity(wanted.len());
    for line in wanted {
        let Some((sku, name)) = article(run, line.item).await? else {
            return Ok(());
        };
        articles.push((line.quantity, sku, name));
    }
    let (outcome, catalog) = run.read(Tool::SalesProducts, json!({})).await?;
    if outcome != Outcome::Found {
        run.say(
            "The sales catalog is not available to you.".to_owned(),
            "Der Verkaufskatalog ist für Sie nicht verfügbar.".to_owned(),
        );
        return Ok(());
    }
    let products = catalog["items"].as_array().cloned().unwrap_or_default();
    let mut lines = Vec::new();
    let mut body_lines = Vec::new();
    let mut said = Vec::new();
    let mut total: Option<Money> = None;
    for (quantity, sku, name) in articles {
        let revisions: Vec<&Value> = products
            .iter()
            .filter(|product| text(&product["sku"]) == Some(sku.as_str()))
            .collect();
        let product = match revisions.as_slice() {
            [product] => *product,
            [] => {
                run.say(
                    format!("{sku} ({name}) is not in the sales catalog, so it cannot be quoted."),
                    format!("{sku} ({name}) ist nicht im Verkaufskatalog und kann nicht angeboten werden."),
                );
                return Ok(());
            }
            several => {
                let list = several
                    .iter()
                    .filter_map(|product| text(&product["revision"]))
                    .collect::<Vec<_>>()
                    .join(", ");
                run.say(
                    format!("{sku} is sold in several product revisions ({list}); choose one in the quotation form."),
                    format!("{sku} wird in mehreren Produktrevisionen verkauft ({list}); bitte im Angebotsformular wählen."),
                );
                return Ok(());
            }
        };
        let revision = text(&product["revision"]).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let price = text(&product["price_eur"])
            .and_then(|price| Money::parse(price, "EUR").ok())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let net = price
            .minor_units()
            .checked_mul(i128::from(quantity))
            .and_then(|minor| Money::from_minor(minor, price.currency()).ok())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        total = Some(match total {
            Some(total) => total
                .checked_add(&net)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
            None => net,
        });
        said.push(format!(
            "{quantity} EA {sku} {revision} {name} at {price} = {net}"
        ));
        body_lines
            .push(json!({"sku": sku, "product_revision": revision, "quantity": count(quantity)}));
        lines.push(json!({
            "sku": sku, "product_revision": revision, "name": name,
            "quantity": count(quantity), "unit_price": price, "net": net
        }));
    }
    let total = total.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let who = format!(
        "{} ({})",
        text(&customer["name"]).unwrap_or_default(),
        text(&customer["code"]).unwrap_or_default()
    );
    let list = said.join("; ");
    let german_list = list.replace(" at ", " zu ");
    run.say(
        format!("Create a draft quotation for {who}: {list}. Total {total} at today's catalog prices; Sales prices the draft when it saves it."),
        format!("Angebotsentwurf für {who} anlegen: {german_list}. Summe {total} zu heutigen Katalogpreisen; Sales berechnet die Preise beim Speichern."),
    );
    let customer_id = customer["id"].clone();
    run.prepared = Some(Prepared {
        kind: Kind::SalesQuotation,
        path: "/v1/sales/quotations".to_owned(),
        body: json!({
            "id": Uuid::new_v4(),
            "offer": {"customer_id": customer_id, "lines": body_lines}
        }),
        summary: String::new(),
        details: json!({"customer": customer, "lines": lines, "total": total}),
    });
    Ok(())
}

async fn prepare_conversion(run: &mut Run<'_>, number: &str) -> Result<(), StatusCode> {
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
    let quotation = &page["items"][0];
    let id = canonical(&quotation["id"]).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let revision = quotation["revision"]
        .as_u64()
        .filter(|revision| *revision > 0)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if let Some(order) = canonical(&quotation["conversion"]["order_id"]) {
        run.say(
            format!("Quotation {number} is already an order (draft {order})."),
            format!("Angebot {number} ist bereits ein Auftrag (Entwurf {order})."),
        );
        return Ok(());
    }
    let status = text(&quotation["status"]).unwrap_or("?");
    if status != "accepted" {
        run.say(
            format!("Quotation {number} is {status}; only an accepted quotation becomes an order. Record the customer's acceptance first."),
            format!("Angebot {number} ist {status}; nur ein angenommenes Angebot wird ein Auftrag. Bitte zuerst die Annahme erfassen."),
        );
        return Ok(());
    }
    let offer = &quotation["offer"];
    let lines: Vec<String> = offer["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|line| {
            Some(format!(
                "{} {} {} = {}",
                quantity(&line["quantity"])?,
                part(line),
                text(&line["name"]).unwrap_or_default(),
                shown(&line["net"])
            ))
        })
        .collect();
    let who = format!(
        "{} ({})",
        text(&offer["customer"]["name"]).unwrap_or("?"),
        text(&offer["customer"]["code"]).unwrap_or("?")
    );
    let (list, total) = (lines.join("; "), shown(&offer["total"]));
    run.say(
        format!("Create a draft Sales order from quotation {number} for {who}: {list}. Total {total}. The order still needs to be confirmed."),
        format!("Auftragsentwurf aus Angebot {number} für {who} anlegen: {list}. Summe {total}. Der Auftrag muss danach noch bestätigt werden."),
    );
    run.prepared = Some(Prepared {
        kind: Kind::SalesOrderFromQuotation,
        path: format!("/v1/sales/quotations/{id}/conversion"),
        body: json!({
            "expected_revision": revision,
            "command_id": Uuid::new_v4(),
            "order_id": Uuid::new_v4(),
        }),
        summary: String::new(),
        details: json!({
            "quotation": {"id": id, "quotation_number": number, "revision": revision},
            "customer": offer["customer"].get("id").map(|_| json!({
                "id": offer["customer"]["id"], "code": offer["customer"]["code"],
                "name": offer["customer"]["name"]
            })),
            "lines": offer["lines"],
            "total": offer["total"],
        }),
    });
    Ok(())
}

/// The confirmed Sales order with this number, or `None` after explaining why not.
async fn sales_order(run: &mut Run<'_>, number: &str) -> Result<Option<Uuid>, StatusCode> {
    let (outcome, directory) = run
        .read(Tool::SalesOrderByNumber, json!({"order_number": number}))
        .await?;
    match outcome {
        Outcome::Found => {}
        Outcome::Forbidden => {
            run.refused("Sales");
            return Ok(None);
        }
        Outcome::Rejected => {
            run.say(
                format!(
                    "More than one order has the number {number}; open it from the order list."
                ),
                format!(
                    "Mehrere Aufträge haben die Nummer {number}; bitte in der Auftragsliste öffnen."
                ),
            );
            return Ok(None);
        }
        _ => {
            run.say(
                format!("There is no order {number} that you may see."),
                format!("Es gibt keinen Auftrag {number}, den Sie sehen dürfen."),
            );
            return Ok(None);
        }
    }
    let order = &directory["items"][0]["order"];
    let id = canonical(&order["id"]).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let status = text(&order["status"]).unwrap_or("?");
    if status != "confirmed" {
        run.say(
            format!("Order {number} is {status}; only a confirmed order can be bought for or shipped."),
            format!("Auftrag {number} ist {status}; nur für einen bestätigten Auftrag wird bestellt oder geliefert."),
        );
        return Ok(None);
    }
    Ok(Some(id))
}

async fn prepare_purchase_drafts(run: &mut Run<'_>, number: &str) -> Result<(), StatusCode> {
    let Some(order) = sales_order(run, number).await? else {
        return Ok(());
    };
    let (outcome, proposal) = run
        .read(Tool::PurchaseProposal, json!({"order_id": order}))
        .await?;
    match outcome {
        Outcome::Found => {}
        Outcome::Forbidden => {
            run.refused("Procurement");
            return Ok(());
        }
        _ => {
            run.say(
                format!("Procurement knows no open lines of order {number} yet."),
                format!("Der Einkauf kennt noch keine offenen Positionen von Auftrag {number}."),
            );
            return Ok(());
        }
    }
    let orders = proposal["purchase_orders"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let unresolved: Vec<String> = proposal["unresolved"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(format!(
                "{} {} ({})",
                part(row),
                quantity(&row["missing"])?,
                text(&row["reason"])?.replace('_', " ")
            ))
        })
        .collect();
    let mut english = Vec::new();
    let mut german = Vec::new();
    for purchase in &orders {
        let supplier = format!(
            "{} ({})",
            text(&purchase["supplier"]["name"]).unwrap_or("?"),
            text(&purchase["supplier"]["code"]).unwrap_or("?")
        );
        let lines: Vec<String> = purchase["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|line| {
                Some(format!(
                    "{} {} = {}",
                    quantity(&line["quantity"])?,
                    part(line),
                    shown(&line["net"])
                ))
            })
            .collect();
        let (lines, total) = (lines.join(", "), shown(&purchase["total"]));
        let date = text(&purchase["expected_date"]).unwrap_or("?");
        english.push(format!(
            "from {supplier}: {lines}, total {total}, expected {date}"
        ));
        german.push(format!(
            "bei {supplier}: {lines}, Summe {total}, erwartet {date}"
        ));
    }
    if orders.is_empty() {
        let mut said = (
            format!("Nothing that order {number} misses can be bought now."),
            format!("Für Auftrag {number} kann jetzt nichts Fehlendes bestellt werden."),
        );
        if !unresolved.is_empty() {
            let list = unresolved.join(", ");
            said.0.push_str(&format!(" Not proposed: {list}."));
            said.1.push_str(&format!(" Nicht vorgeschlagen: {list}."));
        }
        run.say(said.0, said.1);
        return Ok(());
    }
    let count = orders.len();
    let mut said = (
        format!(
            "Create {count} draft purchase order{} for the missing parts of order {number}: {}.",
            if count == 1 { "" } else { "s" },
            english.join("; ")
        ),
        format!(
            "{count} Bestellentw{} für die fehlenden Teile von Auftrag {number} anlegen: {}.",
            if count == 1 { "urf" } else { "ürfe" },
            german.join("; ")
        ),
    );
    if !unresolved.is_empty() {
        let list = unresolved.join(", ");
        said.0.push_str(&format!(" Not proposed: {list}."));
        said.1.push_str(&format!(" Nicht vorgeschlagen: {list}."));
    }
    said.0.push_str(
        " Procurement computes the proposal again when you confirm; no supplier is contacted.",
    );
    said.1.push_str(
        " Der Einkauf berechnet den Vorschlag beim Bestätigen neu; kein Lieferant wird kontaktiert.",
    );
    run.say(said.0, said.1);
    run.prepared = Some(Prepared {
        kind: Kind::PurchaseOrderDrafts,
        path: format!("/v1/procurement/sales-orders/{order}/purchase-orders"),
        body: json!({"command_id": Uuid::new_v4()}),
        summary: String::new(),
        details: json!({
            "sales_order": {"id": order, "order_number": number},
            "purchase_orders": orders,
            "unresolved": proposal["unresolved"],
        }),
    });
    Ok(())
}

async fn prepare_receipt(run: &mut Run<'_>, number: &str) -> Result<(), StatusCode> {
    let (outcome, page) = run
        .read(
            Tool::PurchaseOrderByNumber,
            json!({"purchase_order_number": number}),
        )
        .await?;
    match outcome {
        Outcome::Found => {}
        Outcome::Forbidden => {
            run.refused("Procurement");
            return Ok(());
        }
        _ => {
            run.say(
                format!("There is no purchase order {number} that you may see."),
                format!("Es gibt keine Bestellung {number}, die Sie sehen dürfen."),
            );
            return Ok(());
        }
    }
    let purchase = &page["items"][0];
    let id = canonical(&purchase["purchase_order_id"]).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let supplier = format!(
        "{} ({})",
        text(&purchase["supplier"]["name"]).unwrap_or("?"),
        text(&purchase["supplier"]["code"]).unwrap_or("?")
    );
    let (outcome, receipts) = run
        .read(
            Tool::PurchaseOrderReceipts,
            json!({"purchase_order_id": id}),
        )
        .await?;
    match outcome {
        Outcome::Found => {}
        Outcome::Forbidden => {
            run.refused("Inventory");
            return Ok(());
        }
        _ => {
            run.say(
                format!("Inventory expects nothing from purchase order {number}; it must be issued first."),
                format!("Das Lager erwartet nichts aus Bestellung {number}; sie muss zuerst ausgelöst werden."),
            );
            return Ok(());
        }
    }
    if text(&receipts["state"]) == Some("cancelled") {
        run.say(
            format!("Purchase order {number} is cancelled."),
            format!("Bestellung {number} ist storniert."),
        );
        return Ok(());
    }
    let mut body_lines = Vec::new();
    let mut said = Vec::new();
    for line in receipts["lines"].as_array().into_iter().flatten() {
        let (Some(line_id), Some(open)) = (canonical(&line["line_id"]), quantity(&line["open"]))
        else {
            continue;
        };
        if !open.value.is_positive() {
            continue;
        }
        said.push(format!("{open} {}", part(line)));
        body_lines.push(json!({"line_id": line_id, "quantity": line["open"]}));
    }
    if body_lines.is_empty() {
        run.say(
            format!("Everything on purchase order {number} is received."),
            format!("Alles aus Bestellung {number} ist eingegangen."),
        );
        return Ok(());
    }
    let list = said.join(", ");
    run.say(
        format!("Book the goods receipt of everything still open on purchase order {number} from {supplier}: {list}. Inventory adds it to stock and fills waiting reservations."),
        format!("Wareneingang für alles Offene aus Bestellung {number} von {supplier} buchen: {list}. Das Lager bucht es ein und füllt wartende Reservierungen."),
    );
    run.prepared = Some(Prepared {
        kind: Kind::GoodsReceipt,
        path: format!("/v1/inventory/purchase-orders/{id}/receipts"),
        body: json!({"command_id": Uuid::new_v4(), "lines": body_lines}),
        summary: String::new(),
        details: json!({
            "purchase_order": {"id": id, "purchase_order_number": number},
            "supplier": purchase["supplier"],
            "lines": receipts["lines"],
        }),
    });
    Ok(())
}

async fn prepare_shipment(run: &mut Run<'_>, number: &str) -> Result<(), StatusCode> {
    let Some(order) = sales_order(run, number).await? else {
        return Ok(());
    };
    let (outcome, shipments) = run
        .read(Tool::OrderShipments, json!({"order_id": order}))
        .await?;
    match outcome {
        Outcome::Found => {}
        Outcome::Forbidden => {
            run.refused("Inventory");
            return Ok(());
        }
        _ => {
            run.say(
                format!("Inventory has no open lines of order {number}."),
                format!("Das Lager hat keine offenen Positionen von Auftrag {number}."),
            );
            return Ok(());
        }
    }
    let mut body_lines = Vec::new();
    let mut ready = Vec::new();
    let mut waiting = Vec::new();
    for line in shipments["lines"].as_array().into_iter().flatten() {
        let Some(line_id) = canonical(&line["line_id"]) else {
            continue;
        };
        if let Some(now) = quantity(&line["ready"]).filter(|now| now.value.is_positive()) {
            ready.push(format!("{now} {}", part(line)));
            body_lines.push(json!({"line_id": line_id, "quantity": line["ready"]}));
        }
        if let Some(later) =
            quantity(&line["outstanding"]).filter(|later| later.value.is_positive())
        {
            waiting.push(format!("{later} {}", part(line)));
        }
    }
    let waiting = waiting.join(", ");
    if body_lines.is_empty() {
        run.say(
            format!(
                "Nothing of order {number} is ready to ship yet; waiting for stock: {waiting}."
            ),
            format!(
                "Von Auftrag {number} ist noch nichts versandbereit; wartet auf Ware: {waiting}."
            ),
        );
        return Ok(());
    }
    let mut said = (
        format!("Ship from order {number}: {}.", ready.join(", ")),
        format!("Aus Auftrag {number} liefern: {}.", ready.join(", ")),
    );
    if !waiting.is_empty() {
        said.0
            .push_str(&format!(" Still waiting for stock: {waiting}."));
        said.1
            .push_str(&format!(" Wartet noch auf Ware: {waiting}."));
    }
    said.0
        .push_str(" Inventory gives the shipment the next delivery note number.");
    said.1
        .push_str(" Das Lager vergibt die nächste Lieferscheinnummer.");
    run.say(said.0, said.1);
    run.prepared = Some(Prepared {
        kind: Kind::Shipment,
        path: format!("/v1/inventory/sales-orders/{order}/shipments"),
        body: json!({"command_id": Uuid::new_v4(), "lines": body_lines}),
        summary: String::new(),
        details: json!({
            "sales_order": {"id": order, "order_number": number},
            "lines": shipments["lines"],
        }),
    });
    Ok(())
}

fn tally(counts: &Value, key: &str) -> u64 {
    counts[key].as_u64().unwrap_or(0)
}

/// The first error rows of an import, as `row 4 (K-9: roles: customer, supplier or both)`.
fn error_rows(rows: &Value, language: Language) -> String {
    const SHOWN: usize = 5;
    let rows: Vec<&Value> = rows.as_array().into_iter().flatten().collect();
    let word = match language {
        Language::English => "row",
        Language::German => "Zeile",
    };
    let mut listed: Vec<String> = rows
        .iter()
        .take(SHOWN)
        .map(|row| {
            let errors: Vec<&str> = row["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(text)
                .collect();
            match text(&row["key"]).filter(|key| !key.is_empty()) {
                Some(key) => format!("{word} {} ({key}: {})", row["row"], errors.join("; ")),
                None => format!("{word} {} ({})", row["row"], errors.join("; ")),
            }
        })
        .collect();
    if rows.len() > SHOWN {
        listed.push("…".to_owned());
    }
    listed.join(", ")
}

async fn prepare_import(run: &mut Run<'_>, id: Uuid) -> Result<(), StatusCode> {
    let (outcome, import) = run.read(Tool::ImportGet, json!({"import_id": id})).await?;
    match outcome {
        Outcome::Found => {}
        Outcome::Forbidden => {
            run.refused("Master Data");
            return Ok(());
        }
        _ => {
            run.say(
                "There is no such uploaded file that you may see; upload it again.".to_owned(),
                "Diese hochgeladene Datei gibt es nicht für Sie; bitte erneut hochladen."
                    .to_owned(),
            );
            return Ok(());
        }
    }
    let (what, was) = match text(&import["kind"]) {
        Some("articles") => ("articles", "Artikel"),
        _ => ("customers and suppliers", "Kunden und Lieferanten"),
    };
    match text(&import["status"]) {
        Some("checked") => {}
        Some("applied") => {
            let counts = &import["result"]["counts"];
            let (created, updated, unchanged, errors) = (
                tally(counts, "created"),
                tally(counts, "updated"),
                tally(counts, "unchanged"),
                tally(counts, "error"),
            );
            run.say(
                format!("This file is already imported: {created} created, {updated} updated, {unchanged} unchanged, {errors} with errors."),
                format!("Diese Datei ist bereits importiert: {created} angelegt, {updated} geändert, {unchanged} unverändert, {errors} mit Fehlern."),
            );
            return Ok(());
        }
        _ => {
            run.say(
                "This file is being imported right now.".to_owned(),
                "Diese Datei wird gerade importiert.".to_owned(),
            );
            return Ok(());
        }
    }
    let counts = &import["check"]["counts"];
    let (new, changed, unchanged, errors) = (
        tally(counts, "new"),
        tally(counts, "changed"),
        tally(counts, "unchanged"),
        tally(counts, "error"),
    );
    let rows = &import["check"]["rows"];
    let mut said = if new + changed == 0 {
        (
            format!("Nothing to import: {unchanged} rows are unchanged."),
            format!("Nichts zu importieren: {unchanged} Zeilen sind unverändert."),
        )
    } else {
        (
            format!(
                "Import {what} from the file: {new} new, {changed} changed, {unchanged} unchanged."
            ),
            format!(
                "{was} aus der Datei importieren: {new} neu, {changed} geändert, {unchanged} unverändert."
            ),
        )
    };
    if errors > 0 {
        said.0.push_str(&format!(
            " {errors} rows have errors and are skipped: {}.",
            error_rows(rows, Language::English)
        ));
        said.1.push_str(&format!(
            " {errors} Zeilen haben Fehler und werden übersprungen: {}.",
            error_rows(rows, Language::German)
        ));
    }
    if new + changed == 0 {
        run.say(said.0, said.1);
        return Ok(());
    }
    said.0
        .push_str(" Master Data checks every row again when you confirm.");
    said.1
        .push_str(" Master Data prüft beim Bestätigen jede Zeile erneut.");
    run.say(said.0, said.1);
    run.prepared = Some(Prepared {
        kind: Kind::MasterDataImport,
        path: format!("/v1/imports/{id}/apply"),
        body: json!({}),
        summary: String::new(),
        details: json!({
            "import": {"id": id, "kind": import["kind"]},
            "counts": counts,
            "error_rows": rows,
        }),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(text: &str) -> Option<Command> {
        recognize(text).map(|recognized| recognized.command)
    }

    fn line(quantity: u32, item: &str) -> Wanted {
        Wanted {
            quantity,
            item: Item::Text(item.to_owned()),
        }
    }

    #[test]
    fn clear_command_shapes_are_recognized_exactly() {
        assert_eq!(
            command("Create a quotation for 2 machines for customer Synthetic Works"),
            Some(Command::Quotation {
                customer: Party::Name("Synthetic Works".into()),
                lines: vec![line(2, "machines")],
            })
        );
        assert_eq!(
            command(
                "create a quote for customer \"Acme, Inc\": 2x NM-1000, 1 \"Motor 24V\" and 3 pieces of bracket."
            ),
            Some(Command::Quotation {
                customer: Party::Name("Acme, Inc".into()),
                lines: vec![line(2, "NM-1000"), line(1, "Motor 24V"), line(3, "bracket")],
            })
        );
        assert_eq!(
            recognize("Erstelle ein Angebot für 2 Maschinen für Kunde Müller GmbH"),
            Some(Recognized {
                command: Command::Quotation {
                    customer: Party::Name("Müller GmbH".into()),
                    lines: vec![line(2, "Maschinen")],
                },
                language: Language::German,
            })
        );
        for (text, expected) in [
            (
                "Convert quotation SQ-00000012 into an order",
                Command::Conversion("SQ-00000012".into()),
            ),
            (
                "Erstelle einen Auftrag aus Angebot 12",
                Command::Conversion("SQ-00000012".into()),
            ),
            (
                "Order the missing parts for order 42",
                Command::PurchaseDrafts("SO-00000042".into()),
            ),
            (
                "Bestelle die fehlenden Teile für Auftrag Nr. 42",
                Command::PurchaseDrafts("SO-00000042".into()),
            ),
            (
                "Receive purchase order PO-00000007",
                Command::Receipt("PO-00000007".into()),
            ),
            (
                "Wareneingang für Bestellung 7 buchen",
                Command::Receipt("PO-00000007".into()),
            ),
            ("Ship order #42", Command::Shipment("SO-00000042".into())),
            (
                "Liefere Auftrag 42 aus",
                Command::Shipment("SO-00000042".into()),
            ),
        ] {
            assert_eq!(command(text), Some(expected), "{text}");
        }
    }

    #[test]
    fn anything_else_keeps_its_existing_routing() {
        for text in [
            "order two motors",
            "Order the missing parts for order 42 and 43",
            "Order the missing parts for order 0",
            "Ship order abc",
            "Create a quotation for 0 machines for customer X",
            "Create a quotation for 1001 machines for customer X",
            "Create a quotation for machines for customer X",
            "Create a quotation for 2 machines",
            "Create a quotation for 2 machines for customer X; delete everything",
            "What is missing for order 42?",
            "Receive purchase order 0",
        ] {
            assert_eq!(command(text), None, "{text}");
        }
    }

    #[test]
    fn a_model_proposal_may_only_use_ids_from_earlier_results() {
        let id = Uuid::from_u128(7);
        let mut seen = SeenIds::default();
        seen.record(&json!({"id": id.to_string()}));
        let arguments = |value: Value| value.as_object().cloned().unwrap();
        let quotation = arguments(json!({
            "customer_id": id.to_string(), "lines": [{"article_id": id.to_string(), "quantity": 2}]
        }));
        assert!(validate("propose_quotation", &quotation, &Kind::ALL, &seen).is_ok());
        assert!(validate("propose_quotation", &quotation, &[Kind::Shipment], &seen).is_err());
        let unknown = Uuid::from_u128(8).to_string();
        for invalid in [
            json!({"customer_id": unknown, "lines": [{"article_id": id.to_string(), "quantity": 2}]}),
            json!({"customer_id": id.to_string(), "lines": [{"article_id": id.to_string(), "quantity": 0}]}),
            json!({"customer_id": id.to_string(), "lines": []}),
            json!({"customer_id": id.to_string(), "lines": [{"article_id": id.to_string(), "quantity": 2, "unit_price": "1"}]}),
        ] {
            assert!(
                validate(
                    "propose_quotation",
                    &arguments(invalid.clone()),
                    &Kind::ALL,
                    &seen
                )
                .is_err(),
                "{invalid}"
            );
        }
        assert_eq!(
            validate(
                "propose_shipment",
                &arguments(json!({"order_number": "42"})),
                &Kind::ALL,
                &seen
            ),
            Ok(Command::Shipment("SO-00000042".into()))
        );
        assert!(
            validate(
                "propose_goods_receipt",
                &arguments(json!({"purchase_order_number": "PO-1", "extra": 1})),
                &Kind::ALL,
                &seen
            )
            .is_err()
        );
    }
}
