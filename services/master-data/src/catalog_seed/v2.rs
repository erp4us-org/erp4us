use super::{Article, RegisterArticle, Scope, Store, insert_article};
use crate::{article_unit_roles, partners, units};
use serde::Deserialize;
use std::io;
use time::OffsetDateTime;
use uuid::Uuid;

const DEFAULT_ARTICLES: usize = 120;
const MAX_ARTICLES: usize = 10_000;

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
}

fn profile() -> io::Result<Profile> {
    serde_json::from_str(include_str!("../novamotion-companies-v2.json"))
        .map_err(|_| io::Error::other("Invalid NovaMotion v2 company fixture"))
}

fn article_count(value: Option<&str>) -> io::Result<usize> {
    match value {
        None => Ok(DEFAULT_ARTICLES),
        Some(value) => value
            .parse::<usize>()
            .ok()
            .filter(|count| (6..=MAX_ARTICLES).contains(count))
            .ok_or_else(|| io::Error::other("ERP4US_NOVAMOTION_ARTICLES must be from 6 to 10000")),
    }
}

pub(crate) fn configured_count() -> io::Result<usize> {
    match std::env::var("ERP4US_NOVAMOTION_ARTICLES") {
        Ok(value) => article_count(Some(&value)),
        Err(std::env::VarError::NotPresent) => article_count(None),
        Err(error) => Err(io::Error::other(error)),
    }
}

fn company_count(total: usize, companies: usize, index: usize) -> usize {
    total / companies + usize::from(index < total % companies)
}

pub(crate) async fn seed(store: &Store, total: usize) -> io::Result<()> {
    let profile = profile()?;
    for (index, company) in profile.companies.iter().enumerate() {
        let scope = Scope {
            tenant: profile.tenant,
            organization: company.organization,
            actor: profile.actor,
        };
        let count = company_count(total, profile.companies.len(), index);
        let articles = company.articles(scope, count, profile.created_at)?;
        units::seed_preview(store, scope, company.id(2, 1), &company.unit).await?;
        partners::seed_company(
            store,
            scope,
            &company.prefix,
            (company.id(3, 1), &company.customer),
            (company.id(3, 2), &company.supplier),
        )
        .await?;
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
            customers = 1,
            suppliers = 1,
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
    fn validates_article_totals() {
        assert_eq!(article_count(None).unwrap(), 120);
        assert_eq!(article_count(Some("6")).unwrap(), 6);
        assert_eq!(article_count(Some("10000")).unwrap(), 10_000);
        for invalid in ["", "5", "10001", "-1", "six", "100000000000000000000"] {
            assert!(article_count(Some(invalid)).is_err(), "{invalid}");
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
