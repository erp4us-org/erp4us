//! Typed read tools Registry answers itself, for administrators: who uses the workspace (the
//! access directory) and what the AI has cost this month (the budget ledger). They are offered
//! next to the owners' tools and run with the caller's own Registry permission.
use super::typed::{Offered, Source};
use crate::{
    access::{self, Access},
    workspace::{model::Configuration, usage::Ledger},
};
use axum::http::{HeaderMap, StatusCode};
use erp4us_assistant_tools::{Column, ColumnType, Param, ParamType, Spec, Table, money};
use erp4us_identity::{Auth, Scope};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Read the workspace's AI model settings and spend.
const MODEL_ADMIN: &str = "registry.workspace-model.admin";

fn active_users() -> Spec {
    Spec {
        name: "active_users".into(),
        description: "How many people use the workspace and who they are: name, user name, \
                      roles and last sign-in. Disabled users only when asked for."
            .into(),
        permission: access::MANAGE.into(),
        kind: "user".into(),
        parameters: vec![
            Param::new(
                "include_disabled",
                ParamType::Boolean,
                "Also list users who may not sign in",
            ),
            Param::new(
                "limit",
                ParamType::Integer,
                "At most this many rows (default 50)",
            )
            .maximum(100),
        ],
        columns: vec![
            Column::new("name", "Name", ColumnType::Text),
            Column::new("username", "User name", ColumnType::Text),
            Column::new("roles", "Roles", ColumnType::Text),
            Column::new("last_sign_in", "Last sign-in", ColumnType::Date),
            Column::new("status", "Status", ColumnType::Text),
        ],
    }
}

fn ai_spend() -> Spec {
    Spec {
        name: "ai_spend".into(),
        description: "What the AI has cost this calendar month (UTC): spent, still reserved for \
                      running calls, the monthly limit and what is left. Earlier months are not \
                      kept."
            .into(),
        permission: MODEL_ADMIN.into(),
        kind: "ai_spend".into(),
        parameters: Vec::new(),
        columns: vec![
            Column::new("month", "Month", ColumnType::Text),
            Column::new("spent", "Spent", ColumnType::Money),
            Column::new("reserved", "Reserved", ColumnType::Money),
            Column::new("limit", "Monthly limit", ColumnType::Money),
            Column::new("available", "Available", ColumnType::Money),
        ],
    }
}

/// What Registry's own tools read.
pub(in crate::workspace) struct Local {
    auth: Auth,
    access: Option<Arc<Access>>,
    model: Option<Arc<Configuration>>,
}

/// One of Registry's own tools with what it reads.
#[derive(Clone)]
pub(in crate::workspace) enum Tool {
    ActiveUsers(Arc<Access>),
    AiSpend(Arc<Ledger>, Option<u64>),
}

impl Local {
    pub(in crate::workspace) fn new(
        auth: Auth,
        access: Option<Arc<Access>>,
        model: Option<Arc<Configuration>>,
    ) -> Self {
        Self {
            auth,
            access,
            model,
        }
    }

    /// The tools the caller may run: each needs its data source and the caller's permission.
    pub(in crate::workspace) fn offer(&self, headers: &HeaderMap) -> Vec<Offered> {
        let mut offered = Vec::new();
        if let Some(access) = &self.access {
            offered.push((active_users(), Tool::ActiveUsers(Arc::clone(access))));
        }
        if let Some((ledger, limit)) = self.model.as_ref().and_then(|model| model.spend_ledger()) {
            offered.push((ai_spend(), Tool::AiSpend(ledger, limit)));
        }
        offered
            .into_iter()
            .filter(|(spec, _)| self.auth.authorize(headers, &spec.permission).is_ok())
            .map(|(spec, tool)| Offered {
                source: Source::Registry(tool),
                spec,
            })
            .collect()
    }
}

/// A row without its empty cells.
fn row(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(cells) => cells.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => Map::new(),
    }
}

fn eur(micro_eur: u64) -> Value {
    money(
        &format!("{}.{:06}", micro_eur / 1_000_000, micro_eur % 1_000_000),
        "EUR",
    )
}

impl Tool {
    pub(super) async fn run(
        &self,
        spec: &Spec,
        arguments: Map<String, Value>,
        scope: Scope,
    ) -> Result<Table, StatusCode> {
        match self {
            Self::ActiveUsers(access) => {
                let users = access
                    .users(scope)
                    .await
                    .map_err(|refusal| refusal.status)?;
                let disabled = arguments.get("include_disabled") == Some(&Value::Bool(true));
                let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let users: Vec<_> = users
                    .into_iter()
                    .filter(|user| disabled || user.enabled)
                    .collect();
                let total = users.len() as u64;
                let rows = users
                    .into_iter()
                    .take(limit)
                    .map(|user| {
                        let name = [user.first_name, user.last_name]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" ");
                        row(json!({
                            "name": (!name.is_empty()).then_some(name),
                            "username": user.username,
                            "roles": user.roles.into_iter().collect::<Vec<_>>().join(", "),
                            "last_sign_in": user.last_sign_in.and_then(|at| at.get(..10).map(str::to_owned)),
                            "status": if user.enabled { "active" } else { "disabled" },
                        }))
                    })
                    .collect();
                Ok(Table::new(spec, arguments, rows, total))
            }
            Self::AiSpend(ledger, limit) => {
                let balance = ledger
                    .monthly_balance()
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                let rows = vec![row(json!({
                    "month": balance.month,
                    "spent": eur(balance.spent),
                    "reserved": eur(balance.reserved),
                    "limit": limit.map(eur),
                    "available": eur(balance.available),
                }))];
                Ok(Table::new(spec, arguments, rows, 1))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_is_valid() {
        assert!(active_users().valid());
        assert!(ai_spend().valid());
    }

    #[test]
    fn spend_is_exact_euro() {
        assert_eq!(
            eur(1_234_567),
            json!({"amount": "1.234567", "currency": "EUR"})
        );
    }
}
