//! Allowlisted operator views; provider credentials and file locations stay in bootstrap.
use super::{
    AllowedScope, BudgetConfig, Capability, CapabilityReason, CapabilityStatus, Config,
    ConfigError, Configuration, Egress, Ledger, PUBLIC_DEMO_CEILING_MICRO_EUR, Role,
};
use crate::workspace::usage::{BalanceUnknown, MonthlyBalance};
use serde::Serialize;
use std::sync::Arc;

const ROLES: [Role; 4] = [
    Role::Fast,
    Role::Assistant,
    Role::Reasoning,
    Role::Embedding,
];

pub(in crate::workspace) struct OperatorModel {
    pub(in crate::workspace) scope: AllowedScope,
    endpoint_policy: Egress,
    profiles: [ProfileSelection; ROLES.len()],
    budget: Option<OperatorBudget>,
}

impl OperatorModel {
    pub(super) fn new(config: &Config, ledger: Result<Arc<Ledger>, ConfigError>) -> Self {
        Self {
            scope: config.scope,
            endpoint_policy: config.egress,
            profiles: ROLES.map(|role| ProfileSelection::new(config, role)),
            budget: config
                .budget
                .as_ref()
                .map(|config| OperatorBudget::new(config, ledger)),
        }
    }
}

impl Configuration {
    pub(in crate::workspace) fn operator_status(&self) -> impl Serialize + '_ {
        let profiles = self.operator.profiles.each_ref().map(|selection| {
            let role = selection.role;
            let reason = match role {
                Role::Fast => self.chat_status().reason,
                Role::Assistant | Role::Reasoning => self.assistant_status().reason,
                Role::Embedding => self.embedding.reason,
            };
            SelectedProfile {
                selection,
                status: CapabilityStatus::new(selection.profile_id.is_some(), reason),
            }
        });
        EffectiveModel {
            endpoint_policy: self.operator.endpoint_policy,
            profiles,
            budget: BudgetStatus::new(self.operator.budget.as_ref()),
        }
    }
}

#[derive(Serialize)]
struct EffectiveModel<'a> {
    endpoint_policy: Egress,
    profiles: [SelectedProfile<'a>; ROLES.len()],
    budget: BudgetStatus,
}

#[derive(Serialize)]
struct SelectedProfile<'a> {
    #[serde(flatten)]
    selection: &'a ProfileSelection,
    #[serde(flatten)]
    status: CapabilityStatus,
}

#[derive(Serialize)]
struct ProfileSelection {
    role: Role,
    profile_id: Option<String>,
    capability: Option<Capability>,
    provider: Option<ProviderProfile>,
    embedding_dimensions: Option<u32>,
}

impl ProfileSelection {
    fn new(config: &Config, role: Role) -> Self {
        let profile_id = config.routes.get(&role);
        let profile = profile_id.and_then(|id| config.profiles.get(id));
        Self {
            role,
            profile_id: profile_id.cloned(),
            capability: profile.map(|profile| profile.capability),
            provider: profile.and_then(|profile| {
                let openai = profile.openai.as_ref()?;
                Some(ProviderProfile {
                    protocol: "openai_compatible",
                    model: openai.model.clone(),
                    max_input_tokens: openai.max_input_tokens.get(),
                    json_mode: matches!(role, Role::Assistant | Role::Reasoning)
                        && profile.json_mode,
                    secret_reference: openai.secret_file.as_ref().map(|_| "operator_file"),
                })
            }),
            embedding_dimensions: profile
                .and_then(|profile| profile.embedding.as_ref())
                .map(|settings| settings.dimensions),
        }
    }
}

#[derive(Serialize)]
struct ProviderProfile {
    protocol: &'static str,
    model: String,
    max_input_tokens: u32,
    json_mode: bool,
    secret_reference: Option<&'static str>,
}

struct OperatorBudget {
    limit: Option<u64>,
    demo_ceiling: Option<u64>,
    ledger: Result<Arc<Ledger>, Unknown>,
}

impl OperatorBudget {
    fn new(config: &BudgetConfig, ledger: Result<Arc<Ledger>, ConfigError>) -> Self {
        let valid = config.valid();
        Self {
            limit: valid.then_some(config.monthly_limit_micro_eur),
            demo_ceiling: config.public_demo.then_some(PUBLIC_DEMO_CEILING_MICRO_EUR),
            ledger: ledger.map_err(|error| match error {
                ConfigError::MissingLedger => Unknown::LedgerMissing,
                ConfigError::LedgerLocked => Unknown::LedgerLocked,
                ConfigError::LedgerUnsettled => Unknown::LedgerUnsettled,
                _ if !valid => Unknown::InvalidBudget,
                _ => Unknown::LedgerUnavailable,
            }),
        }
    }
}

#[derive(Serialize)]
struct BudgetStatus {
    currency: &'static str,
    limit: Option<String>,
    demo_ceiling: Option<String>,
    #[serde(flatten)]
    accounting: Accounting,
}

impl BudgetStatus {
    fn new(budget: Option<&OperatorBudget>) -> Self {
        let accounting = match budget {
            None => Accounting::NotConfigured,
            Some(budget) => match &budget.ledger {
                Ok(ledger) => match ledger.monthly_balance() {
                    Ok(balance) => Accounting::from(balance),
                    Err(reason) => Accounting::Unknown {
                        reason: Unknown::Balance(reason),
                    },
                },
                Err(reason) => Accounting::Unknown { reason: *reason },
            },
        };
        Self {
            currency: "EUR",
            limit: budget.and_then(|budget| budget.limit).map(eur),
            demo_ceiling: budget.and_then(|budget| budget.demo_ceiling).map(eur),
            accounting,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Accounting {
    NotConfigured,
    Known {
        month: String,
        spent: String,
        reserved: String,
        available: String,
        warning: bool,
    },
    Unknown {
        reason: Unknown,
    },
}

impl From<MonthlyBalance> for Accounting {
    fn from(balance: MonthlyBalance) -> Self {
        Self::Known {
            month: balance.month,
            spent: eur(balance.spent),
            reserved: eur(balance.reserved),
            available: eur(balance.available),
            warning: balance.warning,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Unknown {
    InvalidBudget,
    LedgerMissing,
    LedgerLocked,
    LedgerUnavailable,
    LedgerUnsettled,
    #[serde(untagged)]
    Balance(BalanceUnknown),
}

fn eur(micro_eur: u64) -> String {
    format!("{}.{:06}", micro_eur / 1_000_000, micro_eur % 1_000_000)
}
