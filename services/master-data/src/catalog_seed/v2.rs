use super::{Article, RegisterArticle, Scope, Store, insert_article};
use crate::{
    article_unit_roles,
    partners::{self, Address, Profile as PartnerProfile, RegisterPartner, Role},
    units,
};
use serde::Deserialize;
use std::io;
use time::OffsetDateTime;
use uuid::Uuid;

const DEFAULT_ARTICLES: usize = 120;
const MAX_ARTICLES: usize = 10_000;
const DEFAULT_CUSTOMERS: usize = 24;
const DEFAULT_SUPPLIERS: usize = 24;
const MAX_CUSTOMERS: usize = 500;
const MAX_SUPPLIERS: usize = 250;

const NAME_PREFIXES: [&str; 11] = [
    "Alder", "Amber", "Blue", "Cedar", "Copper", "Fern", "Juniper", "Linden", "Silver", "Willow",
    "Wren",
];
const NAME_PLACES: [&str; 8] = [
    "Bridge", "Cove", "Field", "Gate", "Glen", "Harbor", "Ridge", "Vale",
];

#[derive(Deserialize)]
struct Profile {
    tenant: Uuid,
    actor: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    companies: [Company; 6],
}

#[derive(Deserialize)]
struct Company {
    name: String,
    organization: Uuid,
    slot: u8,
    prefix: String,
    unit: String,
    catalog: Catalog,
    families: [String; 4],
    customer: String,
    supplier: String,
    customer_trade: String,
    supplier_trade: String,
    market: Market,
}

#[derive(Deserialize)]
struct Market {
    country: String,
    currency: String,
    language: String,
    city: String,
    postal_code: String,
    company_suffix: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Catalog {
    Goods,
    Service,
}

impl Company {
    // Fixture UUIDv8 namespace: stable company slot, record type and ordinal.
    fn id(&self, kind: u8, ordinal: u32) -> Uuid {
        Uuid::from_u128(
            0x7d57_b066_f12b_8200_9000_0000_0000_0000
                | (u128::from(self.slot) << 40)
                | (u128::from(kind) << 32)
                | u128::from(ordinal),
        )
    }

    fn articles(
        &self,
        scope: Scope,
        count: usize,
        created_at: OffsetDateTime,
    ) -> io::Result<Vec<Article>> {
        self.families
            .iter()
            .cycle()
            .take(count)
            .enumerate()
            .map(|(index, family)| {
                let ordinal = index + 1;
                let sku = format!("{}-{ordinal:05}", self.prefix);
                let series = index / self.families.len() + 1;
                let name = format!("{family} — Series {series:03}");
                Ok(Article {
                    id: self.id(1, u32::try_from(ordinal).map_err(io::Error::other)?),
                    created_at,
                    ..Article::register(scope, RegisterArticle { sku, name })
                        .map_err(io::Error::other)?
                })
            })
            .collect()
    }

    fn partner(&self, role: Role, ordinal: usize) -> io::Result<(Uuid, RegisterPartner)> {
        // Keep the original kind and ordinal for the two v2 anchor partners.
        let (kind, anchor, trade) = match role {
            Role::Customer => (4, &self.customer, &self.customer_trade),
            Role::Supplier => (5, &self.supplier, &self.supplier_trade),
        };
        let code = format!("{}-{}", self.prefix, role.as_str().to_ascii_uppercase());
        let (id, code, name, profile) = if ordinal == 1 {
            let original = if role == Role::Customer { 1 } else { 2 };
            (self.id(3, original), code, anchor.clone(), None)
        } else {
            let index = ordinal - 2;
            let prefix = NAME_PREFIXES
                .get(index / NAME_PLACES.len())
                .ok_or_else(|| io::Error::other("NovaMotion partner name capacity exceeded"))?;
            let place = NAME_PLACES[index % NAME_PLACES.len()];
            let market = &self.market;
            let address = Address {
                street: format!("{ordinal} {prefix} {place} Business Park"),
                city: market.city.clone(),
                postal_code: market.postal_code.clone(),
                country: market.country.clone(),
            };
            (
                self.id(kind, u32::try_from(ordinal).map_err(io::Error::other)?),
                format!("{code}-{ordinal:03}"),
                format!("{prefix} {place} {trade} {}", market.company_suffix),
                Some(PartnerProfile {
                    contact: match role {
                        Role::Customer => "Purchasing Desk",
                        Role::Supplier => "Sales Desk",
                    }
                    .into(),
                    address: address.clone(),
                    delivery_address: address,
                    payment_days: [15, 30, 45][index % 3],
                    currency: market.currency.clone(),
                    language: market.language.clone(),
                }),
            )
        };
        Ok((
            id,
            RegisterPartner {
                code,
                name,
                roles: vec![role],
                profile,
            },
        ))
    }
}

fn profile() -> io::Result<Profile> {
    serde_json::from_str(include_str!("../novamotion-companies-v2.json"))
        .map_err(|_| io::Error::other("Invalid NovaMotion v2 company fixture"))
}

pub(super) struct Totals {
    articles: usize,
    customers: usize,
    suppliers: usize,
}

impl Totals {
    pub(super) fn configured() -> io::Result<Self> {
        Ok(Self {
            articles: configured_count(
                "ERP4US_NOVAMOTION_ARTICLES",
                DEFAULT_ARTICLES,
                MAX_ARTICLES,
            )?,
            customers: configured_count(
                "ERP4US_NOVAMOTION_CUSTOMERS",
                DEFAULT_CUSTOMERS,
                MAX_CUSTOMERS,
            )?,
            suppliers: configured_count(
                "ERP4US_NOVAMOTION_SUPPLIERS",
                DEFAULT_SUPPLIERS,
                MAX_SUPPLIERS,
            )?,
        })
    }
}

fn configured_count(key: &str, default: usize, max: usize) -> io::Result<usize> {
    match std::env::var(key) {
        Ok(value) => parse_count(key, &value, max),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(error) => Err(io::Error::other(error)),
    }
}

fn parse_count(key: &str, value: &str, max: usize) -> io::Result<usize> {
    value
        .parse::<usize>()
        .ok()
        .filter(|count| (6..=max).contains(count))
        .ok_or_else(|| io::Error::other(format!("{key} must be from 6 to {max}")))
}

fn company_count(total: usize, companies: usize, index: usize) -> usize {
    total / companies + usize::from(index < total % companies)
}

pub(super) async fn seed(store: &Store, totals: Totals) -> io::Result<()> {
    let profile = profile()?;
    for (index, company) in profile.companies.iter().enumerate() {
        let scope = Scope {
            tenant: profile.tenant,
            organization: company.organization,
            actor: profile.actor,
        };
        let count = company_count(totals.articles, profile.companies.len(), index);
        let customers = company_count(totals.customers, profile.companies.len(), index);
        let suppliers = company_count(totals.suppliers, profile.companies.len(), index);
        let articles = company.articles(scope, count, profile.created_at)?;
        units::seed_preview(store, scope, company.id(2, 1), &company.unit).await?;
        for (role, total) in [(Role::Customer, customers), (Role::Supplier, suppliers)] {
            for ordinal in 1..=total {
                let (id, command) = company.partner(role, ordinal)?;
                partners::seed_company(store, scope, id, command).await?;
            }
        }
        for article in &articles {
            insert_article(store, scope, article).await?;
            if matches!(company.catalog, Catalog::Goods) {
                article_unit_roles::seed_initial_stock(
                    store,
                    scope,
                    article.id,
                    &company.unit,
                    profile.created_at,
                )
                .await?;
            }
        }
        tracing::info!(
            company = %company.name,
            organization = %company.organization,
            articles = count,
            customers,
            suppliers,
            units = 1,
            "NovaMotion v2 company seed applied"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn validates_totals() {
        for max in [MAX_ARTICLES, MAX_CUSTOMERS, MAX_SUPPLIERS] {
            assert_eq!(parse_count("test", "6", max).unwrap(), 6);
            assert_eq!(parse_count("test", &max.to_string(), max).unwrap(), max);
            assert!(parse_count("test", &(max + 1).to_string(), max).is_err());
            for invalid in ["", "5", "-1", "six", "100000000000000000000"] {
                assert!(parse_count("test", invalid, max).is_err(), "{invalid}");
            }
        }
    }

    #[test]
    fn generates_target_partners_with_unique_names_codes_and_stable_anchor_ids() {
        let profile = profile().unwrap();
        let mut ids = HashSet::new();
        let mut codes = HashSet::new();
        let mut names = HashSet::new();
        for (role, target, original_id) in [
            (Role::Customer, MAX_CUSTOMERS, 1),
            (Role::Supplier, MAX_SUPPLIERS, 2),
        ] {
            let mut observed = 0;
            for (index, company) in profile.companies.iter().enumerate() {
                let count = company_count(target, profile.companies.len(), index);
                for ordinal in 1..=count {
                    let (id, row) = company.partner(role, ordinal).unwrap();
                    assert!(ids.insert(id));
                    assert!(codes.insert(row.code));
                    assert!(names.insert(row.name));
                    assert!(row.roles == [role]);
                    if ordinal == 1 {
                        assert_eq!(id, company.id(3, original_id));
                        assert!(row.profile.is_none());
                    } else {
                        let profile = row.profile.unwrap();
                        assert_eq!(profile.address.country, company.market.country);
                        assert_eq!(profile.currency, company.market.currency);
                    }
                    observed += 1;
                }
            }
            assert_eq!(observed, target);
        }
    }

    #[test]
    fn generates_ten_thousand_articles_with_scale_stable_identities() {
        let profile = profile().unwrap();
        let mut ids = HashSet::new();
        let mut skus = HashSet::new();
        let mut organizations = HashSet::new();
        let mut distribution = Vec::new();
        for (index, company) in profile.companies.iter().enumerate() {
            assert!(organizations.insert(company.organization));
            let scope = Scope {
                tenant: profile.tenant,
                organization: company.organization,
                actor: profile.actor,
            };
            let companies = profile.companies.len();
            let count = company_count(MAX_ARTICLES, companies, index);
            distribution.push(count);
            let full = company.articles(scope, count, profile.created_at).unwrap();
            let small = company
                .articles(
                    scope,
                    company_count(DEFAULT_ARTICLES, companies, index),
                    profile.created_at,
                )
                .unwrap();
            for article in &full {
                assert!(ids.insert(article.id));
                assert!(skus.insert(article.sku.clone()));
                assert_eq!(article.tenant_id, profile.tenant);
                assert_eq!(article.organization_id, company.organization);
            }
            for (small, full) in small.iter().zip(full.iter()) {
                assert_eq!(small.id, full.id);
                assert_eq!(small.sku, full.sku);
                assert_eq!(small.name, full.name);
            }
            for (kind, ordinal) in [(2, 1), (3, 1), (3, 2)] {
                assert!(ids.insert(company.id(kind, ordinal)));
            }
        }
        assert_eq!(distribution, [1667, 1667, 1667, 1667, 1666, 1666]);
        assert_eq!(skus.len(), MAX_ARTICLES);
    }
}
