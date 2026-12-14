//! Typed, read-only tools the assistant may select. The model supplies only
//! arguments; paths, owners, scope and credentials are built here.
use super::super::{
    intent::{self, Catalog, Intent, PartnerRole},
    owner::{ArticleRanking, Missing, Observation, Owner, Owners},
};
use axum::http::{HeaderValue, StatusCode};
use erp4us_identity::Scope;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use uuid::Uuid;

const MAX_QUERY_CHARS: usize = 120;
const MAX_THRESHOLD: u32 = 1_000_000;
const MAX_RESULT_BYTES: usize = 6000;
const MAX_TEXT_CHARS: usize = 200;
const MAX_DEPTH: usize = 8;
/// Owner fields that identify scope or people; the model and the caller's result never need them.
const HIDDEN_KEYS: [&str; 5] = [
    "tenant_id",
    "organization_id",
    "created_by",
    "updated_by",
    "actor_id",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tool {
    ArticleSearch,
    ArticleBySku,
    ArticleGet,
    PartnerSearch,
    PartnerGet,
    StockBelow,
    MaterialShortages,
}

/// User-selected canonical identifiers the model can neither read nor choose.
#[derive(Clone, Copy)]
pub(super) struct Context {
    pub(super) warehouse: Option<Uuid>,
    pub(super) shortage: Option<ShortageSelection>,
}

#[derive(Clone, Copy)]
pub(in crate::workspace) struct ShortageSelection {
    pub(in crate::workspace) order_id: Uuid,
    pub(in crate::workspace) line_id: Uuid,
    pub(in crate::workspace) plan_id: Uuid,
}

impl Tool {
    pub(super) const ALL: [Self; 7] = [
        Self::ArticleSearch,
        Self::ArticleBySku,
        Self::ArticleGet,
        Self::PartnerSearch,
        Self::PartnerGet,
        Self::StockBelow,
        Self::MaterialShortages,
    ];

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::ArticleSearch => "article_search",
            Self::ArticleBySku => "article_by_sku",
            Self::ArticleGet => "article_get",
            Self::PartnerSearch => "partner_search",
            Self::PartnerGet => "partner_get",
            Self::StockBelow => "stock_below",
            Self::MaterialShortages => "material_shortages",
        }
    }

    pub(super) const fn catalog(self) -> Catalog {
        match self {
            Self::ArticleSearch | Self::ArticleBySku | Self::ArticleGet => Catalog::Article,
            Self::PartnerSearch | Self::PartnerGet => Catalog::Partner,
            Self::StockBelow => Catalog::Stock,
            Self::MaterialShortages => Catalog::Shortage,
        }
    }

    pub(super) const fn description(self) -> &'static str {
        match self {
            Self::ArticleSearch => {
                r#"article_search {"query": text}: ranked Articles whose SKU or name matches the text."#
            }
            Self::ArticleBySku => {
                r#"article_by_sku {"sku": text}: the Article with exactly this SKU, with its commercial facts when set."#
            }
            Self::ArticleGet => {
                r#"article_get {"article_id": uuid}: one Article by an id returned by an earlier tool result. When set, commercial holds its kind (machine, spare_part or bought_in_part), sales and purchase price, and preferred supplier partner_id with lead time in days."#
            }
            Self::PartnerSearch => {
                r#"partner_search {"role": "customer"|"supplier", "query": text}: ranked business partners by code or name."#
            }
            Self::PartnerGet => {
                r#"partner_get {"partner_id": uuid}: one business partner by an id returned by an earlier tool result, with its addresses, contact and payment days when set."#
            }
            Self::StockBelow => {
                r#"stock_below {"threshold": whole number}: items in the selected warehouse with available stock strictly below the threshold in pieces."#
            }
            Self::MaterialShortages => {
                r#"material_shortages {}: uncovered materials of the selected sales order line at the time its material plan was calculated. Historical evidence; not a build readiness decision."#
            }
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// Tools that need a user-selected context are offered only with it.
    pub(super) fn available(self, context: &Context) -> bool {
        match self {
            Self::StockBelow => context.warehouse.is_some(),
            Self::MaterialShortages => context.shortage.is_some(),
            _ => true,
        }
    }
}

/// A call whose arguments passed validation.
pub(super) struct Invocation {
    pub(super) tool: Tool,
    pub(super) arguments: Value,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct InvalidArguments;

/// Identifiers returned by earlier owner results. A model may only repeat them.
#[derive(Default)]
pub(super) struct SeenIds(HashSet<Uuid>);

impl SeenIds {
    pub(super) fn record(&mut self, value: &Value) {
        match value {
            Value::String(text) => {
                if let Ok(id) = Uuid::try_parse(text) {
                    self.0.insert(id);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| self.record(item)),
            Value::Object(map) => map.values().for_each(|item| self.record(item)),
            _ => {}
        }
    }
}

fn only(arguments: &Map<String, Value>, keys: &[&str]) -> Result<(), InvalidArguments> {
    (arguments.len() == keys.len() && keys.iter().all(|key| arguments.contains_key(*key)))
        .then_some(())
        .ok_or(InvalidArguments)
}

fn text(arguments: &Map<String, Value>, key: &str) -> Result<String, InvalidArguments> {
    let value = arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or(InvalidArguments)?;
    (!value.is_empty()
        && value.chars().count() <= MAX_QUERY_CHARS
        && !value.chars().any(char::is_control))
    .then(|| value.to_owned())
    .ok_or(InvalidArguments)
}

fn known_id(
    arguments: &Map<String, Value>,
    key: &str,
    seen: &SeenIds,
) -> Result<Uuid, InvalidArguments> {
    let value = arguments
        .get(key)
        .and_then(Value::as_str)
        .ok_or(InvalidArguments)?;
    Uuid::try_parse(value)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == value && seen.0.contains(id))
        .ok_or(InvalidArguments)
}

pub(super) fn validate(
    name: &str,
    arguments: &Map<String, Value>,
    offered: &[Tool],
    seen: &SeenIds,
) -> Result<Invocation, InvalidArguments> {
    let tool = Tool::from_name(name)
        .filter(|tool| offered.contains(tool))
        .ok_or(InvalidArguments)?;
    let arguments = match tool {
        Tool::ArticleSearch => {
            only(arguments, &["query"])?;
            json!({"query": text(arguments, "query")?})
        }
        Tool::ArticleBySku => {
            only(arguments, &["sku"])?;
            let sku = intent::sku(&text(arguments, "sku")?).ok_or(InvalidArguments)?;
            json!({"sku": sku})
        }
        Tool::ArticleGet => {
            only(arguments, &["article_id"])?;
            json!({"article_id": known_id(arguments, "article_id", seen)?})
        }
        Tool::PartnerSearch => {
            only(arguments, &["role", "query"])?;
            let role = match arguments.get("role").and_then(Value::as_str) {
                Some("customer") => PartnerRole::Customer,
                Some("supplier") => PartnerRole::Supplier,
                _ => return Err(InvalidArguments),
            };
            json!({"role": role, "query": text(arguments, "query")?})
        }
        Tool::PartnerGet => {
            only(arguments, &["partner_id"])?;
            json!({"partner_id": known_id(arguments, "partner_id", seen)?})
        }
        Tool::StockBelow => {
            only(arguments, &["threshold"])?;
            let threshold = arguments
                .get("threshold")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| (1..=MAX_THRESHOLD).contains(value))
                .ok_or(InvalidArguments)?;
            json!({"threshold": threshold})
        }
        Tool::MaterialShortages => {
            only(arguments, &[])?;
            json!({})
        }
    };
    Ok(Invocation { tool, arguments })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Found,
    /// The owner searched the verified scope and found no record.
    NoMatch,
    /// The owner has no stock observation to base an answer on.
    NoEvidence,
    /// The owner rejected the selector or argument.
    Rejected,
}

pub(super) struct Executed {
    pub(super) evidence: String,
    pub(super) outcome: Outcome,
    pub(super) data: Value,
}

/// Every call carries the caller's own bearer and verified scope; the owner decides.
pub(super) async fn execute(
    invocation: &Invocation,
    context: &Context,
    owners: &Owners,
    scope: Scope,
    bearer: &HeaderValue,
) -> Result<Executed, StatusCode> {
    fn rejected(path: String) -> Executed {
        Executed {
            evidence: path,
            outcome: Outcome::Rejected,
            data: Value::Null,
        }
    }
    let argument = |key: &str| invocation.arguments[key].as_str().unwrap_or_default();
    let (evidence, observed) = match invocation.tool {
        Tool::ArticleSearch => {
            let result = owners
                .search_articles(argument("query"), ArticleRanking::Literal, scope, bearer)
                .await;
            return searched(result);
        }
        Tool::PartnerSearch => {
            let role = if argument("role") == "supplier" {
                PartnerRole::Supplier
            } else {
                PartnerRole::Customer
            };
            let result = owners
                .search_partners(role, argument("query"), scope, bearer)
                .await;
            return searched(result);
        }
        Tool::ArticleBySku | Tool::StockBelow => {
            let intent = if invocation.tool == Tool::StockBelow {
                let threshold = invocation.arguments["threshold"].as_u64();
                Intent::Stock(threshold.and_then(|v| u32::try_from(v).ok()).unwrap_or(0))
            } else {
                Intent::Sku(argument("sku").to_owned())
            };
            let read = owners
                .read(intent, context.warehouse)
                .ok_or(StatusCode::BAD_REQUEST)?;
            let observation = match read.observe(scope, bearer).await {
                Ok(observation) => observation,
                Err(StatusCode::UNPROCESSABLE_ENTITY) => return Ok(rejected(read.evidence)),
                Err(status) => return Err(status),
            };
            let outcome = match observation {
                Observation::Answer(data) => (Outcome::Found, data),
                Observation::Missing(Missing::Article) => (Outcome::NoMatch, Value::Null),
                Observation::Missing(Missing::StockEvidence) => (Outcome::NoEvidence, Value::Null),
            };
            return Ok(Executed {
                evidence: read.evidence,
                outcome: outcome.0,
                data: outcome.1,
            });
        }
        Tool::ArticleGet => (
            format!("/v1/articles/{}", argument("article_id")),
            Owner::MasterData,
        ),
        Tool::PartnerGet => (
            format!("/v1/partners/{}", argument("partner_id")),
            Owner::MasterData,
        ),
        Tool::MaterialShortages => {
            let selection = context.shortage.ok_or(StatusCode::BAD_REQUEST)?;
            (
                format!(
                    "/v1/inventory/reservations/{}/{}/material-plan/{}/shortages",
                    selection.order_id, selection.line_id, selection.plan_id
                ),
                Owner::Inventory,
            )
        }
    };
    match owners.get(observed, &evidence, scope, bearer).await {
        Ok(Some(data)) => Ok(Executed {
            evidence,
            outcome: Outcome::Found,
            data,
        }),
        Ok(None) => Ok(Executed {
            evidence,
            outcome: Outcome::NoMatch,
            data: Value::Null,
        }),
        Err(StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY) => Ok(rejected(evidence)),
        Err(status) => Err(status),
    }
}

fn searched(result: Result<(String, Value, bool), StatusCode>) -> Result<Executed, StatusCode> {
    match result {
        Ok((evidence, data, empty)) => Ok(Executed {
            evidence,
            outcome: if empty {
                Outcome::NoMatch
            } else {
                Outcome::Found
            },
            data: if empty { Value::Null } else { data },
        }),
        Err(StatusCode::UNPROCESSABLE_ENTITY) => Ok(Executed {
            evidence: String::new(),
            outcome: Outcome::Rejected,
            data: Value::Null,
        }),
        Err(status) => Err(status),
    }
}

/// Bound untrusted owner data before it enters a prompt or a response:
/// drop scope and actor identifiers, limit depth, list length and string length. Returns whether anything was cut.
pub(super) fn compact(value: &Value) -> (Value, bool) {
    for items in [12, 6, 3, 1] {
        let mut cut = false;
        let compacted = shrink(value, items, 0, &mut cut);
        if serde_json::to_vec(&compacted).is_ok_and(|bytes| bytes.len() <= MAX_RESULT_BYTES) {
            return (compacted, cut);
        }
    }
    (Value::Null, true)
}

fn shrink(value: &Value, items: usize, depth: usize, cut: &mut bool) -> Value {
    match value {
        Value::String(text) if text.chars().count() > MAX_TEXT_CHARS => {
            *cut = true;
            Value::String(text.chars().take(MAX_TEXT_CHARS).collect())
        }
        Value::Array(list) => {
            if depth >= MAX_DEPTH {
                *cut = true;
                return Value::Null;
            }
            *cut |= list.len() > items;
            Value::Array(
                list.iter()
                    .take(items)
                    .map(|item| shrink(item, items, depth + 1, cut))
                    .collect(),
            )
        }
        Value::Object(map) => {
            if depth >= MAX_DEPTH {
                *cut = true;
                return Value::Null;
            }
            Value::Object(
                map.iter()
                    .filter(|(key, _)| !HIDDEN_KEYS.contains(&key.as_str()))
                    .map(|(key, item)| (key.clone(), shrink(item, items, depth + 1, cut)))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}
