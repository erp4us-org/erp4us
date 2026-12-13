//! Read-only Article evidence pilot. Providers return references; only Master
//! Data can make one visible. The fixtures have no transport or model access.
use super::owner::{Owner, Owners};
use axum::http::{HeaderValue, StatusCode};
use erp4us_identity::Scope;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, env, io, path::Path};
use time::OffsetDateTime;
use uuid::Uuid;

const LIMIT: usize = 5;
const MAX_FIXTURE_ROWS: usize = 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fixtures {
    tenant: Uuid,
    organization: Uuid,
    actor: Uuid,
    catalog: Option<Fixture>,
    service_parts: Option<Fixture>,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Fixture {
    Ready { rows: Vec<Row> },
    Unavailable,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    query: String,
    reader: Option<Uuid>,
    candidate: Candidate,
}

// No provider-supplied scope, path, text or owner can enter the read.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    article_id: Uuid,
    revision: u32,
}

struct AuthorizedLookup<'a> {
    reader: Uuid,
    query: &'a str,
}

enum Lookup {
    Found(Vec<Candidate>),
    Unavailable,
}

trait RetrievalProvider {
    fn lookup(&self, lookup: &AuthorizedLookup<'_>) -> Lookup;
}

impl RetrievalProvider for Fixture {
    fn lookup(&self, lookup: &AuthorizedLookup<'_>) -> Lookup {
        let Self::Ready { rows } = self else {
            return Lookup::Unavailable;
        };
        // Missing ACLs and other actors are filtered before ordering or capping.
        let mut candidates: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.reader == Some(lookup.reader) && row.query.eq_ignore_ascii_case(lookup.query)
            })
            .map(|row| row.candidate)
            .collect();
        candidates.sort_unstable_by_key(|candidate| (candidate.article_id, candidate.revision));
        candidates.dedup();
        candidates.truncate(LIMIT);
        Lookup::Found(candidates)
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Profile {
    Catalog,
    ServiceParts,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Coverage {
    Disabled,
    Unavailable,
    Incomplete,
    Complete,
}

#[derive(Serialize)]
pub(super) struct EvidenceResult {
    coverage: Coverage,
    items: Vec<Evidence>,
}

#[derive(Serialize)]
struct Evidence {
    profile: Profile,
    article_id: Uuid,
    revision: u32,
    source: String,
    observed_at_unix_seconds: i64,
}

#[derive(Deserialize)]
struct OwnerArticle {
    id: Uuid,
    tenant_id: Uuid,
    organization_id: Uuid,
    revision: u32,
}

enum Reauthorization {
    Observed(Evidence),
    Hidden,
    Unverified,
}

impl Fixtures {
    pub(super) fn parse(bytes: &[u8]) -> io::Result<Self> {
        let invalid = || io::Error::other("Invalid synthetic Article retrieval configuration");
        let fixture: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if fixture.valid() {
            Ok(fixture)
        } else {
            Err(invalid())
        }
    }

    fn profiles(&self) -> impl Iterator<Item = (Profile, &Fixture)> {
        [
            (Profile::Catalog, self.catalog.as_ref()),
            (Profile::ServiceParts, self.service_parts.as_ref()),
        ]
        .into_iter()
        .filter_map(|(profile, fixture)| fixture.map(|fixture| (profile, fixture)))
    }

    fn valid(&self) -> bool {
        ![self.tenant, self.organization, self.actor]
            .iter()
            .any(Uuid::is_nil)
            && self.profiles().all(|(_, fixture)| match fixture {
                Fixture::Ready { rows } => {
                    rows.len() <= MAX_FIXTURE_ROWS
                        && rows.iter().all(|row| {
                            !row.candidate.article_id.is_nil()
                                && row.candidate.revision > 0
                                && valid_query(&row.query)
                                && row.reader.is_none_or(|reader| !reader.is_nil())
                        })
                }
                Fixture::Unavailable => true,
            })
    }

    // Called after Registry approved Article read and the owner's literal search succeeded.
    fn authorize(&self, scope: Scope) -> bool {
        (self.tenant, self.organization, self.actor)
            == (scope.tenant, scope.organization, scope.actor)
    }
}

pub(super) fn load() -> io::Result<Option<Fixtures>> {
    env::var_os("ERP4US_ARTICLE_RETRIEVAL_FIXTURE")
        .map(|path| {
            super::admin::read_config(Path::new(&path)).and_then(|bytes| Fixtures::parse(&bytes))
        })
        .transpose()
}

pub(super) fn valid_query(query: &str) -> bool {
    !query.trim().is_empty() && query.chars().count() <= 120 && !query.chars().any(char::is_control)
}

pub(super) async fn observe(
    fixtures: Option<&Fixtures>,
    owners: &Owners,
    scope: Scope,
    bearer: &HeaderValue,
    query: &str,
) -> EvidenceResult {
    let mut result = EvidenceResult {
        coverage: Coverage::Disabled,
        items: Vec::new(),
    };
    let Some(fixtures) = fixtures.filter(|fixtures| fixtures.authorize(scope)) else {
        return result;
    };
    let lookup = AuthorizedLookup {
        reader: scope.actor,
        query: query.trim(),
    };
    let mut seen = HashSet::new();
    let mut reads = Vec::new();
    let mut providers = 0;
    let mut healthy = 0;
    let mut incomplete = false;
    for (profile, provider) in fixtures.profiles() {
        providers += 1;
        if let Lookup::Found(candidates) = provider.lookup(&lookup)
            && candidates.len() <= LIMIT
        {
            healthy += 1;
            for candidate in candidates.into_iter().filter(|value| seen.insert(*value)) {
                reads.push(reauthorize(owners, scope, bearer, profile, candidate));
            }
        }
    }
    if providers == 0 {
        return result;
    }
    if healthy == 0 {
        result.coverage = Coverage::Unavailable;
        return result;
    }
    // At most ten owner reads, in parallel within the existing per-read deadline.
    // join_all preserves profile and provider order regardless of completion order.
    for observation in futures_util::future::join_all(reads).await {
        match observation {
            Reauthorization::Observed(evidence) if result.items.len() < LIMIT => {
                result.items.push(evidence);
            }
            Reauthorization::Hidden => {}
            Reauthorization::Observed(_) | Reauthorization::Unverified => incomplete = true,
        }
    }
    result.coverage = if incomplete || healthy != providers {
        Coverage::Incomplete
    } else {
        Coverage::Complete
    };
    result
}

async fn reauthorize(
    owners: &Owners,
    scope: Scope,
    bearer: &HeaderValue,
    profile: Profile,
    candidate: Candidate,
) -> Reauthorization {
    let source = format!("/v1/articles/{}", candidate.article_id);
    let value = match owners.get(Owner::MasterData, &source, scope, bearer).await {
        Ok(Some(value)) => value,
        Ok(None) | Err(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
            return Reauthorization::Hidden;
        }
        Err(_) => return Reauthorization::Unverified,
    };
    let Ok(article) = serde_json::from_value::<OwnerArticle>(value) else {
        return Reauthorization::Unverified;
    };
    if (
        article.id,
        article.tenant_id,
        article.organization_id,
        article.revision,
    ) != (
        candidate.article_id,
        scope.tenant,
        scope.organization,
        candidate.revision,
    ) {
        return Reauthorization::Unverified;
    }
    Reauthorization::Observed(Evidence {
        profile,
        article_id: article.id,
        revision: article.revision,
        source,
        observed_at_unix_seconds: OffsetDateTime::now_utc().unix_timestamp(),
    })
}
