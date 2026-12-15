//! Consumer types for the Master Data [partner catalog HTTP v1].
//!
//! [partner catalog HTTP v1]: https://github.com/erp4us-org/erp4us/blob/8b5351a7900d542a41fc4c6503615ba8a8aa1f6e/services/master-data/partner-catalog.md

mod browse;
mod client;
mod partner;

pub use browse::*;
pub use client::*;
pub use partner::*;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const BROWSE_PATH: &str = "/v1/partners";
pub const REGISTER_PATH: &str = "/v1/partners:register";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Customer,
    Supplier,
}

/// Local checks cover request shape, while Master Data decides business outcomes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ValidationError {
    Code,
    Name,
    Roles,
    ProfileDetails,
    Address,
    Query,
    Limit,
    Revision,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Code => "invalid partner code",
            Self::Name => "invalid partner name",
            Self::Roles => "choose one or both partner roles without duplicates",
            Self::ProfileDetails => "invalid contact, payment days, currency or language",
            Self::Address => "invalid partner address",
            Self::Query => "invalid partner browse query",
            Self::Limit => "partner page size must be between 1 and 50",
            Self::Revision => "the partner revision cannot be used for an edit",
        })
    }
}

impl std::error::Error for ValidationError {}

fn valid_code(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= 120 && !value.chars().any(char::is_control)
}
